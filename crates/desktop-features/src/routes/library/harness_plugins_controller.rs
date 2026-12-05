//! Reading what Kitling did with the harnesses' plugins, a Project's team plugins in the
//! picker, and the queue that brings each chosen plugin over.
//!
//! The queue works in three steps: it reads every chosen plugin (its marketplace, then its
//! files), asks once about all of them in one sheet, then installs each with its answers. A
//! plugin that could not be read, or whose install fails (the Library changed under an answer
//! since the read, say), ends in the queue's one summary; nothing is asked twice. Setup's
//! chosen plugins of a marketplace go through the same queue.

use super::LibrarySessionController;
use super::one_click::{InstallEnd, ReadInstall, Replaced, UndoReplace, UnreadPlugin};
use super::open_sheet_dialog;
use super::setup_sources::SetupInstallDone;
use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer, team_offers};
use crate::routes::library::git_sheet_preview::PluginRef;
use crate::routes::library::harness_plugins::{
    ADD_PLUGINS_TITLE, HarnessPlugins, PluginPicker, PluginPickerFooter, PluginPickerView,
    QueueAdded, QueueFailure, QueueSummary, QueueSummaryFooter, QueueSummaryView, reading_progress,
};
use crate::routes::library::install_questions_presenters::plugins_title;
use crate::routes::library::install_questions_view::{
    CancelAction, ReviewSheet, ReviewSheetFooter,
};
use desktop_app::library_queries::{HarnessPluginsRead, LibraryQueryKey};
use desktop_app::query_state::QueryLoadState;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::GitService;
use domain::harness::HarnessId;
use engine::one_click::InstallChoices;
use gpui::{AppContext as _, Context, Entity, Focusable as _, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// One plugin a queue brings over.
#[derive(Clone)]
pub(crate) enum QueuePlugin {
    /// A team's plugin: its marketplace is read first.
    Offered(PluginOffer),
    /// One of a marketplace already read (Setup's sources step).
    Listed(PluginRef),
}

impl QueuePlugin {
    fn name(&self) -> String {
        match self {
            Self::Offered(offer) => offer.plugin.clone(),
            Self::Listed(plugin) => plugin.plugin.to_string(),
        }
    }

    const fn offer(&self) -> Option<&PluginOffer> {
        match self {
            Self::Offered(offer) => Some(offer),
            Self::Listed(_) => None,
        }
    }
}

/// The step the queue waits on (a read, the sheet, an install), named by its cancel flag: only
/// its answer moves the queue, and the queue sets the flag once it lets go of it.
#[derive(Clone)]
struct QueueTurn(Arc<AtomicBool>);

/// Where the queue is.
enum QueueStep {
    /// Nothing runs: the next plugin is read, or (all read) reviewed, or installed, next.
    Waiting,
    /// A plugin's marketplace or files are being read.
    Reading(QueueTurn),
    /// The one sheet asks about every plugin read.
    Reviewing(QueueTurn),
    /// A plugin installs with its answers.
    Installing(QueueTurn),
}

/// Who hears how the queue went, once it ends.
enum QueueReport {
    /// The queue's one summary: a notification, or one sheet when some couldn't come over.
    Summary,
    /// Setup's source row, which says how each plugin ended in place.
    Setup(SetupInstallDone),
}

/// The plugins chosen in the picker (or Setup's chosen plugins of a marketplace), each read,
/// all reviewed in one sheet, then each installed, and how each ended, said once when the
/// queue ends.
pub(crate) struct PluginQueue {
    waiting: VecDeque<QueuePlugin>,
    step: QueueStep,
    /// How many plugins were chosen.
    total: usize,
    report: QueueReport,
    /// The plugins read, waiting for the one review, in order.
    read: Vec<(QueuePlugin, ReadInstall)>,
    /// The plugins reviewed, each with its answers, waiting to install, in order.
    answered: VecDeque<(QueuePlugin, ReadInstall, InstallChoices)>,
    /// How many plugins the review sent to install.
    installing: usize,
    /// How each plugin's read and install ended.
    ends: Vec<(QueuePlugin, InstallEnd)>,
    /// The plugin the queue is reading or installing.
    current: Option<QueuePlugin>,
    /// What an earlier queue's Replace replaced and was not undone, when this is its Try
    /// again: still offered for Undo replace when this one ends.
    carried: Vec<Replaced>,
    /// When this is a Try again, how the earlier queue's other plugins ended (what came over
    /// and what the person kept), so its summary still counts them against the first total.
    earlier: QueueSummary,
    /// Each marketplace read so far, by repository (`None`: it couldn't be read), so plugins of
    /// one marketplace read its catalog once, not once each.
    marketplaces: HashMap<String, Option<Arc<runtime::sources::Marketplace>>>,
    /// Whether the review sheet opens as the queue starts, saying how the reading goes, rather
    /// than once every plugin is read (the picker's queue does).
    opens_sheet: bool,
    /// That sheet, while the plugins are read.
    sheet: Option<Entity<ReviewSheet>>,
}

impl PluginQueue {
    fn new(chosen: Vec<PluginOffer>, carried: Vec<Replaced>) -> Self {
        Self::of(
            chosen.into_iter().map(QueuePlugin::Offered).collect(),
            QueueReport::Summary,
            carried,
        )
    }

    /// Setup's chosen `plugins` of a marketplace it read; `done` hears how each ended.
    pub(crate) fn setup(plugins: Vec<PluginRef>, done: SetupInstallDone) -> Self {
        Self::of(
            plugins.into_iter().map(QueuePlugin::Listed).collect(),
            QueueReport::Setup(done),
            Vec::new(),
        )
    }

    fn of(plugins: VecDeque<QueuePlugin>, report: QueueReport, carried: Vec<Replaced>) -> Self {
        Self {
            total: plugins.len(),
            waiting: plugins,
            step: QueueStep::Waiting,
            report,
            read: Vec::new(),
            answered: VecDeque::new(),
            installing: 0,
            ends: Vec::new(),
            current: None,
            carried,
            earlier: QueueSummary::default(),
            marketplaces: HashMap::new(),
            opens_sheet: false,
            sheet: None,
        }
    }

    /// Try again on `summary`: only its failed plugins, counted with the plugins that came
    /// over or were kept before. `carried` is what it replaced and was not undone.
    fn retrying(summary: &QueueSummary, carried: Vec<Replaced>) -> Self {
        Self {
            total: summary.total,
            earlier: QueueSummary {
                failed: Vec::new(),
                replaced: Vec::new(),
                ..summary.clone()
            },
            ..Self::new(summary.failed_offers(), carried)
        }
    }

    /// Takes the next plugin to read, with its turn; `None` while a step runs or none waits.
    fn begin_read(&mut self) -> Option<(QueuePlugin, QueueTurn)> {
        if !matches!(self.step, QueueStep::Waiting) {
            return None;
        }
        let plugin = self.waiting.pop_front()?;
        self.current = Some(plugin.clone());
        let turn = QueueTurn(Arc::default());
        self.step = QueueStep::Reading(turn.clone());
        Some((plugin, turn))
    }

    /// Takes every plugin read for the one review, with its turn; `None` while a step runs,
    /// a plugin waits to be read, or none was read.
    fn begin_review(&mut self) -> Option<(Vec<QueuePlugin>, Vec<ReadInstall>, QueueTurn)> {
        if !matches!(self.step, QueueStep::Waiting)
            || !self.waiting.is_empty()
            || self.read.is_empty()
        {
            return None;
        }
        let turn = QueueTurn(Arc::default());
        self.step = QueueStep::Reviewing(turn.clone());
        let (plugins, installs) = std::mem::take(&mut self.read).into_iter().unzip();
        Some((plugins, installs, turn))
    }

    /// The one review ended: each plugin with its answers to install in turn, or (`None`,
    /// Cancel) every plugin ends cancelled.
    fn reviewed(
        &mut self,
        plugins: Vec<QueuePlugin>,
        answered: Option<Vec<(ReadInstall, InstallChoices)>>,
    ) {
        self.step = QueueStep::Waiting;
        match answered {
            Some(answered) => {
                self.answered = plugins
                    .into_iter()
                    .zip(answered)
                    .map(|(plugin, (install, choices))| (plugin, install, choices))
                    .collect();
                self.installing = self.answered.len();
            }
            None => self.ends.extend(
                plugins
                    .into_iter()
                    .map(|plugin| (plugin, InstallEnd::Cancelled)),
            ),
        }
    }

    /// Takes the next reviewed plugin to install, with its turn; `None` while a step runs or
    /// none waits.
    fn begin_install(&mut self) -> Option<(ReadInstall, InstallChoices, QueueTurn)> {
        if !matches!(self.step, QueueStep::Waiting) {
            return None;
        }
        let (plugin, install, choices) = self.answered.pop_front()?;
        self.current = Some(plugin);
        let turn = QueueTurn(Arc::default());
        self.step = QueueStep::Installing(turn.clone());
        Some((install, choices, turn))
    }

    /// Whether `turn` is the step the queue waits on.
    fn is_turn(&self, turn: &QueueTurn) -> bool {
        match &self.step {
            QueueStep::Reading(current)
            | QueueStep::Reviewing(current)
            | QueueStep::Installing(current) => Arc::ptr_eq(&current.0, &turn.0),
            QueueStep::Waiting => false,
        }
    }

    /// The current plugin was read: it waits for the one review.
    fn read_done(&mut self, install: ReadInstall) {
        self.step = QueueStep::Waiting;
        if let Some(current) = self.current.take() {
            self.read.push((current, install));
        }
    }

    /// The current plugin's install ended as `end`, for the summary; the queue waits for the
    /// next.
    pub(crate) fn ended(&mut self, end: InstallEnd) {
        self.step = QueueStep::Waiting;
        if let Some(current) = self.current.take() {
            self.ends.push((current, end));
        }
    }

    /// The current plugin could not be read, for the reason `line`.
    fn read_failed(&mut self, line: &str) {
        self.ended(InstallEnd::Failed(line.to_owned()));
    }

    /// What the review sheet says while the plugins are read: "Reading 7 of 19 plugins…".
    fn reading(&self) -> String {
        reading_progress((self.total - self.waiting.len()).max(1), self.total)
    }

    /// The review sheet's title before the plugins are read: "Add <name>" or "Add 19 plugins".
    fn title(&self) -> String {
        let first = self.current.iter().chain(&self.waiting).next();
        plugins_title(self.total, first.map(QueuePlugin::name).as_deref())
    }

    /// How the queue went: what installed of what was chosen (with a Try again's earlier
    /// ends), what the person kept, each failure with why, and every skill of the person's
    /// that Replace replaced, for Undo replace.
    fn summary(&self) -> QueueSummary {
        let offered = || {
            self.ends
                .iter()
                .filter_map(|(plugin, end)| plugin.offer().map(|offer| (offer, end)))
        };
        QueueSummary {
            total: self.total,
            added: self
                .earlier
                .added
                .iter()
                .cloned()
                .chain(offered().filter_map(|(offer, end)| {
                    end.installed().map(|whole| QueueAdded {
                        plugin: offer.plugin.clone(),
                        whole,
                    })
                }))
                .collect(),
            kept: self.earlier.kept
                + offered()
                    .filter(|(_, end)| matches!(end, InstallEnd::KeptYours))
                    .count(),
            failed: offered()
                .filter_map(|(offer, end)| match end {
                    InstallEnd::Failed(line) => Some(QueueFailure {
                        offer: offer.clone(),
                        line: line.clone(),
                    }),
                    _ => None,
                })
                .collect(),
            replaced: self
                .carried
                .iter()
                .cloned()
                .chain(self.ends.iter().flat_map(|(_, end)| match end {
                    InstallEnd::Installed { replaced, .. } => replaced.clone(),
                    _ => Vec::new(),
                }))
                .collect(),
        }
    }

    /// The queue ends: a read in flight is stopped, and nothing it waits on moves it.
    fn end(self) {
        match self.step {
            QueueStep::Reading(turn) | QueueStep::Reviewing(turn) | QueueStep::Installing(turn) => {
                turn.0.store(true, Ordering::Relaxed);
            }
            QueueStep::Waiting => {}
        }
    }
}

impl LibrarySessionController {
    pub(crate) const fn harness_plugins(&self) -> &Entity<HarnessPlugins> {
        &self.harness_plugins
    }

    /// Settings opened: reads what Kitling did with the plugins the harnesses load again, into
    /// the Library's query store, since what the harnesses load changes without a commit. Every
    /// window shows the answer ([`Self::show_harness_plugins`]).
    pub(crate) fn settings_opened(&self, cx: &mut Context<Self>) {
        let (Some(library), Some(supervisor)) =
            (self.library_id(), cx.try_global::<ApplicationSupervisor>())
        else {
            return;
        };
        supervisor.handle().read_harness_plugins_again(&library, cx);
        self.show_harness_plugins(cx);
    }

    /// Shows the harnesses' plugins the query store holds, and asks for them again when they
    /// went stale. A failed read keeps what was shown.
    pub(super) fn show_harness_plugins(&self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) =
            self.query_snapshot::<HarnessPluginsRead>(&LibraryQueryKey::HarnessPlugins)
        else {
            return;
        };
        if snapshot.state == QueryLoadState::Stale {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_harness_plugins(&library, cx);
        }
        if let Some(error) = &snapshot.error {
            tracing::warn!(%error, "could not read the harnesses' plugins");
        }
        if let Some(read) = snapshot.data {
            self.harness_plugins
                .update(cx, |plugins, cx| plugins.receive(read, cx));
        }
    }

    /// Offers the plugins the selected Project's committed Claude Code settings enable to the
    /// user's other agents. The settings are
    /// read in the background; each chosen plugin installs in one click, asking first only when
    /// it has permissions or a taken name to decide. Says so when the repository enables none.
    pub(crate) fn offer_team_plugins(&self, window: &Window, cx: &Context<Self>) {
        let Some(project) = self.selected_trusted_project(cx) else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let active = supervisor.active_harnesses(cx);
        let others = active
            .iter()
            .copied()
            .filter(|harness| *harness != HarnessId::ClaudeCode)
            .collect::<Vec<_>>();
        let read = cx.background_executor().spawn(async move {
            runtime::marketplace_follows::team_plugins(std::path::Path::new(&project))
        });
        cx.spawn_in(window, async move |this, cx| {
            let team = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let followed = this.sources.read(cx).statuses();
                let offers = team_offers(&team, &active, followed);
                if offers.is_empty() {
                    window.push_notification(Notification::info(NO_TEAM_PLUGINS), cx);
                    return;
                }
                if !this.sheet_open(cx) && !window.has_active_dialog(cx) {
                    this.show_plugin_picker(offers, others, window, cx);
                }
            });
        })
        .detach();
    }

    /// The selected Project's folder, while it is trusted.
    fn selected_trusted_project(&self, cx: &gpui::App) -> Option<String> {
        let route = self.library_route.read(cx).model();
        let summary = crate::shell::project_menu::selected_project_summary(
            &route.workspace_selection,
            route.library_status_read_model.as_deref(),
        )?;
        summary.trusted.then(|| summary.path.clone())
    }

    /// Opens the picker's dialog over `offers`, which go `to` the named harnesses.
    fn show_plugin_picker(
        &self,
        offers: Vec<PluginOffer>,
        to: Vec<HarnessId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let picker = cx.new(|_| PluginPicker::new(offers, to));
        let controller = cx.entity().downgrade();
        let body = cx.new(|cx| PluginPickerView::new(picker.clone(), cx));
        let footer = cx.new(|cx| PluginPickerFooter::new(picker.clone(), controller.clone(), cx));
        let focus = body.read(cx).focus_handle(cx);
        let titled = picker.clone();
        open_sheet_dialog(
            self.sheet_dialogs(),
            super::super::sheet_dialogs::Sheet::PluginPicker,
            window,
            cx,
            body,
            footer.into(),
            move |cx| titled.read(cx).title().into(),
            move |window, cx| {
                PluginPickerView::add(&picker, &controller, window, cx);
                false
            },
            |_, _| true,
        );
        focus.focus(window, cx);
    }

    /// Starts bringing `chosen` over: each plugin's marketplace is read and the plugin installed
    /// in one click; the next follows once it ends, installed or not. Once all have ended, the
    /// queue says how it went once.
    pub(crate) fn start_plugin_queue(
        &mut self,
        chosen: Vec<PluginOffer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue = PluginQueue {
            opens_sheet: true,
            ..PluginQueue::new(chosen, Vec::new())
        };
        self.begin_plugin_queue(queue, window, cx);
    }

    /// Try again on a queue's `summary`: brings over only the plugins that failed. What it
    /// replaced and was not undone (Undo replace at `undo`) stays offered for Undo replace when
    /// the new queue ends.
    pub(crate) fn retry_plugin_queue(
        &mut self,
        summary: &QueueSummary,
        undo: UndoReplace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let carried = if summary.undoable(undo) {
            summary.replaced.clone()
        } else {
            Vec::new()
        };
        let queue = PluginQueue::retrying(summary, carried);
        self.begin_plugin_queue(queue, window, cx);
    }

    /// Starts `queue`, or, while another runs, starts it once that one ends.
    pub(crate) fn begin_plugin_queue(
        &mut self,
        queue: PluginQueue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_queue.is_some() {
            self.later_plugin_queues.push_back(queue);
            return;
        }
        self.plugin_queue = Some(queue);
        self.open_review_sheet(window, cx);
        self.next_plugin(window, cx);
    }

    /// Opens the queue's review sheet as it starts, when it asks for one and no other sheet is
    /// open: "Reading 1 of 19 plugins…", Add busy, and Cancel, which stops the queue. Once
    /// every plugin is read the sheet asks its questions in place.
    fn open_review_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(queue) = self.plugin_queue.as_ref().filter(|queue| queue.opens_sheet) else {
            return;
        };
        if self.sheet_open(cx) || window.has_active_dialog(cx) {
            return;
        }
        let (title, reading) = (queue.title(), queue.reading());
        let controller = cx.entity().downgrade();
        let on_cancel: CancelAction = Rc::new(move |window, cx| {
            let _ = controller.update(cx, |this, cx| this.cancel_plugin_queue(window, cx));
        });
        let sheet = cx.new(|cx| ReviewSheet::new(title, reading, on_cancel, cx));
        let footer = cx.new(|cx| ReviewSheetFooter::new(sheet.clone(), cx));
        let (titled, add, cancel) = (sheet.clone(), sheet.clone(), sheet.clone());
        open_sheet_dialog(
            self.sheet_dialogs(),
            super::super::sheet_dialogs::Sheet::InstallQuestions,
            window,
            cx,
            sheet.clone(),
            footer.into(),
            move |cx| titled.read(cx).title(),
            // Return adds once the questions show; nothing while the plugins are read.
            move |window, cx| {
                ReviewSheet::add(&add, window, cx);
                false
            },
            move |window, cx| {
                ReviewSheet::cancel(&cancel, window, cx);
                false
            },
        );
        sheet.read(cx).focus_handle(cx).focus(window, cx);
        if let Some(queue) = self.plugin_queue.as_mut() {
            queue.sheet = Some(sheet);
        }
    }

    /// Cancel on the review sheet while the plugins are read: the queue stops, nothing is
    /// added, and nothing more is said. A queue waiting for it starts.
    fn cancel_plugin_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_sheet(
            super::super::sheet_dialogs::Sheet::InstallQuestions,
            window,
            cx,
        );
        if let Some(queue) = self.plugin_queue.take() {
            queue.end();
        }
        self.collect_git_cache(cx);
        if let Some(next) = self.later_plugin_queues.pop_front() {
            self.begin_plugin_queue(next, window, cx);
        }
    }

    /// Ends every queue, the one running and those waiting for it, without a word: the window
    /// switched Library.
    pub(crate) fn end_plugin_queue(&mut self) {
        if let Some(queue) = self.plugin_queue.take() {
            queue.end();
        }
        self.later_plugin_queues.clear();
    }

    /// Moves the queue on: reads the next chosen plugin; once all are read, asks once about
    /// all of them; then installs each in turn; then ends the queue
    /// ([`Self::finish_plugin_queue`]).
    fn next_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(queue) = self.plugin_queue.as_mut() else {
            return;
        };
        if let Some((plugin, turn)) = queue.begin_read() {
            self.show_queue_progress(cx);
            self.read_queue_plugin(plugin, turn, window, cx);
            return;
        }
        if let Some((plugins, installs, turn)) = queue.begin_review() {
            let reading = queue.sheet.take();
            self.show_queue_progress(cx);
            self.review_installs(
                installs,
                Box::new(move |this, answered, window, cx| {
                    if !this
                        .plugin_queue
                        .as_ref()
                        .is_some_and(|queue| queue.is_turn(&turn))
                    {
                        return;
                    }
                    if answered.is_none() {
                        this.collect_git_cache(cx);
                    }
                    if let Some(queue) = this.plugin_queue.as_mut() {
                        queue.reviewed(plugins, answered);
                    }
                    this.next_plugin(window, cx);
                }),
                reading,
                window,
                cx,
            );
            return;
        }
        if let Some((install, choices, turn)) = queue.begin_install() {
            self.show_queue_progress(cx);
            self.install_with_choices(
                install,
                &choices,
                None,
                queue_install_ended(turn),
                window,
                cx,
            );
            return;
        }
        if matches!(queue.step, QueueStep::Waiting) {
            self.finish_plugin_queue(window, cx);
        }
    }

    /// What the review sheet says while the plugins are read.
    fn show_queue_progress(&self, cx: &mut Context<Self>) {
        let Some((sheet, reading)) = self.plugin_queue.as_ref().and_then(|queue| {
            queue
                .sheet
                .as_ref()
                .map(|sheet| (sheet.clone(), queue.reading()))
        }) else {
            return;
        };
        sheet.update(cx, |sheet, cx| sheet.set_reading(reading, cx));
    }

    /// The queue ended: it says once how it went (in one notification or sheet, or on Setup's
    /// row). A queue waiting for it starts.
    fn finish_plugin_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut queue) = self.plugin_queue.take() else {
            return;
        };
        // No plugin could be read: the review sheet gives way to how the queue went.
        if queue.sheet.take().is_some() {
            self.close_sheet(
                super::super::sheet_dialogs::Sheet::InstallQuestions,
                window,
                cx,
            );
        }
        let summary = queue.summary();
        match queue.report {
            QueueReport::Summary => self.say_queue_ended(summary, window, cx),
            QueueReport::Setup(done) => {
                done(queue.ends.into_iter().map(|(_, end)| end).collect(), cx);
            }
        }
        if let Some(next) = self.later_plugin_queues.pop_front() {
            self.begin_plugin_queue(next, window, cx);
        }
    }

    /// Reads `plugin` for the queue (its marketplace first, for a team's); only an answer to
    /// `turn` moves the queue.
    fn read_queue_plugin(
        &mut self,
        plugin: QueuePlugin,
        turn: QueueTurn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offer = match plugin {
            QueuePlugin::Listed(plugin) => {
                self.read_plugin(plugin, queue_plugin_read(turn), window, cx);
                return;
            }
            QueuePlugin::Offered(offer) => offer,
        };
        let Ok(plugin) = domain::upstream::UpstreamName::parse(&offer.plugin) else {
            self.plugin_failed(PLUGIN_UNAVAILABLE, window, cx);
            return;
        };
        let repository = offer.repository;
        if let Some(read) = self
            .plugin_queue
            .as_ref()
            .and_then(|queue| queue.marketplaces.get(&repository))
            .cloned()
        {
            self.read_offered_plugin(read, plugin, turn, window, cx);
            return;
        }
        let url = format!("https://{repository}");
        let (Ok(source), Some(git)) = (
            domain::upstream::ProposedSource::parse(&url, None, None),
            GitService::get(cx),
        ) else {
            self.plugin_failed(PLUGIN_UNAVAILABLE, window, cx);
            return;
        };
        let started = self.session.begin_operation();
        let read = Self::read_marketplace(
            git,
            source,
            super::discover::DISCOVERED_FETCH,
            Arc::clone(&turn.0),
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Only the read the queue waits on answers: a switch ended its queue, and a
                // queue started since is another.
                if !this.session.same_library(started) {
                    return;
                }
                let Some(queue) = this
                    .plugin_queue
                    .as_mut()
                    .filter(|queue| queue.is_turn(&turn))
                else {
                    return;
                };
                let read = result
                    .inspect_err(|error| {
                        tracing::info!(%error, "could not read a plugin's marketplace");
                    })
                    .ok()
                    .map(Arc::new);
                queue.marketplaces.insert(repository, read.clone());
                this.read_offered_plugin(read, plugin, turn, window, cx);
            });
        })
        .detach();
    }

    /// Reads `plugin` from its marketplace `read` (`None`: it couldn't be read) for the queue.
    fn read_offered_plugin(
        &mut self,
        read: Option<Arc<runtime::sources::Marketplace>>,
        plugin: domain::upstream::UpstreamName,
        turn: QueueTurn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(marketplace) = read else {
            self.collect_git_cache(cx);
            self.plugin_failed(COULDNT_READ_MARKETPLACE, window, cx);
            return;
        };
        let Some(flags) = marketplace
            .catalog
            .plugin(&plugin)
            .map(|entry| entry.flags.clone())
        else {
            self.collect_git_cache(cx);
            self.plugin_failed(NO_LONGER_LISTED, window, cx);
            return;
        };
        self.read_plugin(
            PluginRef {
                marketplace,
                plugin,
                flags,
            },
            queue_plugin_read(turn),
            window,
            cx,
        );
    }

    /// A plugin could not be read, for the reason `line`: noted for the summary, and the queue
    /// moves on.
    fn plugin_failed(&mut self, line: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(queue) = self.plugin_queue.as_mut() {
            queue.read_failed(line);
        }
        tracing::info!("{line}");
        self.next_plugin(window, cx);
    }

    /// The queue ended as `summary` says, said once: in one sheet when some plugins couldn't
    /// come over, otherwise in one notification.
    fn say_queue_ended(&self, summary: QueueSummary, window: &mut Window, cx: &mut Context<Self>) {
        if !summary.failed.is_empty() {
            self.show_queue_summary(summary, window, cx);
        } else if summary.added() > 0 || !summary.replaced.is_empty() {
            let notification = Notification::success(summary.line());
            let notification = if summary.replaced.is_empty() {
                notification
            } else {
                Self::with_undo_replace(notification, summary.replaced, cx)
            };
            window.push_notification(notification, cx);
        }
    }

    /// The one summary sheet: what came over, and each plugin that couldn't with why.
    fn show_queue_summary(
        &self,
        summary: QueueSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let controller = cx.entity().downgrade();
        let body = cx.new(|cx| QueueSummaryView::new(summary.clone(), cx));
        let footer = cx.new(|_| QueueSummaryFooter::new(summary, controller.clone()));
        let focus = body.read(cx).focus_handle(cx);
        open_sheet_dialog(
            self.sheet_dialogs(),
            super::super::sheet_dialogs::Sheet::QueueSummary,
            window,
            cx,
            body,
            footer.into(),
            move |_| ADD_PLUGINS_TITLE.into(),
            move |window, cx| {
                let _ = controller.update(cx, |this, cx| {
                    this.close_sheet(super::super::sheet_dialogs::Sheet::QueueSummary, window, cx);
                });
                false
            },
            |_, _| true,
        );
        focus.focus(window, cx);
    }
}

/// Why a plugin's marketplace could not be read, in the queue's summary.
const COULDNT_READ_MARKETPLACE: &str = "Couldn't read its marketplace";
/// Why a plugin was not found in a marketplace that was read: the catalog dropped or renamed it.
const NO_LONGER_LISTED: &str = "Its marketplace no longer lists it";

/// What runs once the queue's install of a plugin ends: how it ended is recorded for the
/// queue's one summary (no notification of its own), and the next plugin follows. Only the
/// install the queue waits on moves it.
fn queue_install_ended(turn: QueueTurn) -> super::one_click::Ended {
    super::one_click::Ended::inline(move |this, end, window, cx| {
        let Some(queue) = this
            .plugin_queue
            .as_mut()
            .filter(|queue| queue.is_turn(&turn))
        else {
            return;
        };
        queue.ended(end.clone());
        this.next_plugin(window, cx);
    })
}

/// What runs once the queue's read of a plugin's files ends: the plugin waits for the one
/// review, or its failure is recorded for the summary; the next plugin follows. Only the read
/// the queue waits on moves it.
fn queue_plugin_read(turn: QueueTurn) -> super::one_click::PluginRead {
    Box::new(
        move |this, read: Result<ReadInstall, UnreadPlugin>, window, cx| {
            let Some(queue) = this
                .plugin_queue
                .as_mut()
                .filter(|queue| queue.is_turn(&turn))
            else {
                return;
            };
            match read {
                Ok(install) => queue.read_done(install),
                Err(unread) => {
                    tracing::info!("{}", unread.line);
                    queue.read_failed(&unread.line);
                }
            }
            this.next_plugin(window, cx);
        },
    )
}

/// What Your team's plugins says when the repository's settings enable none.
pub(crate) const NO_TEAM_PLUGINS: &str =
    "This repository's Claude Code settings enable no plugins from a marketplace it names.";

#[cfg(test)]
mod tests {
    use super::{InstallEnd, PluginQueue};
    use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer};
    use crate::routes::library::install_questions_view::ReviewSheet;

    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use domain::harness::HarnessId;

    fn offer(plugin: &str) -> PluginOffer {
        PluginOffer {
            plugin: plugin.into(),
            repository: "kitling.invalid/acme/plugins".into(),
            missing: vec![HarnessId::Codex],
        }
    }

    fn installed(whole: bool) -> InstallEnd {
        InstallEnd::Installed {
            whole,
            items: 1,
            replaced: Vec::new(),
        }
    }

    /// Every plugin's end is recorded for the one summary: a failed install and an unread
    /// marketplace each with its reason, a closed dialog as neither.
    #[test]
    fn every_end_is_recorded_for_the_summary() {
        let mut queue = PluginQueue::new(
            vec![
                offer("whole"),
                offer("with-hooks"),
                offer("skipped"),
                offer("changed"),
                offer("unread"),
            ],
            Vec::new(),
        );
        let next = |queue: &mut PluginQueue| {
            let (_, read) = queue
                .begin_read()
                .unwrap_or_else(|| panic!("a plugin waits"));
            assert!(queue.is_turn(&read));
        };
        next(&mut queue);
        queue.ended(installed(true));
        next(&mut queue);
        queue.ended(installed(false));
        next(&mut queue);
        queue.ended(InstallEnd::Cancelled);
        next(&mut queue);
        let changed = "A copy of review in Claude Code changed while adding. Nothing installed.";
        queue.ended(InstallEnd::Failed(changed.to_owned()));
        next(&mut queue);
        queue.read_failed(super::COULDNT_READ_MARKETPLACE);
        assert!(queue.begin_read().is_none(), "every plugin was read");
        let summary = queue.summary();
        assert_eq!(
            summary.line(),
            "Added 2 of 5 (1 in part) · 2 couldn't be added"
        );
        assert_eq!(
            summary.failure_lines(),
            [
                format!("changed: {changed}"),
                format!("unread: {}", super::COULDNT_READ_MARKETPLACE),
            ]
        );
    }

    /// Try again brings over only the failed plugins, but its summary keeps the earlier
    /// queue's ends: what came over and what the person kept count against the first total.
    #[test]
    fn a_retry_keeps_earlier_successes_in_its_summary() {
        let mut queue = PluginQueue::new(
            vec![offer("added"), offer("kept"), offer("failed")],
            Vec::new(),
        );
        for end in [
            installed(true),
            InstallEnd::KeptYours,
            InstallEnd::Failed("Couldn't find this plugin".to_owned()),
        ] {
            assert!(queue.begin_read().is_some());
            queue.ended(end);
        }
        let first = queue.summary();
        assert_eq!(
            first.line(),
            "Added 1 of 3 · 1 kept yours · 1 couldn't be added"
        );

        let mut retry = PluginQueue::retrying(&first, Vec::new());
        let (offer, _) = retry
            .begin_read()
            .unwrap_or_else(|| panic!("the failed plugin waits"));
        assert_eq!(offer.name(), "failed");
        retry.ended(installed(false));
        assert!(retry.begin_read().is_none(), "only the failed one is tried");
        let summary = retry.summary();
        assert_eq!(summary.line(), "Added 2 of 3 (1 in part) · 1 kept yours");
        assert_eq!(
            summary.added_lines(),
            ["added: Added", "failed: Added in part"]
        );
    }

    /// Plugins of a marketplace the queue already read go straight to their own files (here
    /// "Needs git", since the test has no git), without reading its catalog again; one it no
    /// longer lists says so, and a plugin of another marketplace still reads its own.
    #[gpui::test]
    fn a_marketplace_read_once_serves_each_of_its_plugins(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        let acme = |plugin: &str| PluginOffer {
            repository: "github.com/acme/plugins".into(),
            ..offer(plugin)
        };
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                let mut queue = PluginQueue::new(
                    vec![
                        acme("tool-0"),
                        acme("tool-1"),
                        acme("gone"),
                        offer("elsewhere"),
                    ],
                    Vec::new(),
                );
                queue.marketplaces.insert(
                    "github.com/acme/plugins".into(),
                    Some(crate::routes::discover::discover_picks::tests::marketplace(
                        2,
                    )),
                );
                library.begin_plugin_queue(queue, window, cx);
            });
        });
        settle_library(cx);
        // Nothing came over, so the one summary sheet names each and why.
        let failed = (0..4usize)
            .map(|index| label(cx, ("queue-summary-failure", index)))
            .collect::<Vec<_>>();
        let needs_git = crate::routes::library::install_sheet_presenters::NEEDS_GIT;
        assert_eq!(
            failed,
            [
                ("tool-0", needs_git),
                ("tool-1", needs_git),
                ("gone", super::NO_LONGER_LISTED),
                ("elsewhere", PLUGIN_UNAVAILABLE),
            ]
            .map(|(plugin, line)| Some(format!("{plugin}: {line}")))
        );
    }

    /// The picker's queue opens the review sheet at once, saying how the reading goes with Add
    /// busy; Cancel there stops the queue: the read in flight answers nothing, and nothing is
    /// added or said.
    #[gpui::test]
    fn cancel_while_reading_stops_the_queue(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::dialog_layers;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        cx.update(|_, cx| {
            desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
        });
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
            });
        });
        // Before the read answers: the sheet is open, reading the first plugin.
        assert_eq!(dialog_layers(cx), 1, "the review sheet opened at once");
        assert_eq!(
            label(cx, "review-sheet-reading").as_deref(),
            Some("Reading 1 of 2 plugins…")
        );
        let sheet = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .plugin_queue
                .as_ref()
                .and_then(|queue| queue.sheet.clone())
                .unwrap_or_else(|| panic!("the queue holds its sheet"))
        });
        cx.update(|window, cx| ReviewSheet::cancel(&sheet, window, cx));
        settle_library(cx);
        assert_eq!(dialog_layers(cx), 0, "Cancel closed the sheet");
        assert_eq!(notices(cx), 0, "a cancelled queue says nothing");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue stopped"
        );
    }

    /// Once every plugin is read, the sheet that said so asks the questions in place: one
    /// dialog throughout, titled for the batch, and Return adds.
    #[gpui::test]
    fn the_reading_sheet_asks_in_place(cx: &mut gpui::TestAppContext) {
        use super::super::one_click::tests::{plugin_with, preview_of};
        use crate::test_harness::dialog_layers;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("review", "# Mine\n")
            .unwrap_or_else(|error| panic!("{error}"));
        let previews = vec![preview_of(
            &library,
            plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
        )];
        let (view, cx) = open_library(cx, &library);
        queue_from(&view, previews, vec![offer("review-kit")], true, cx);
        assert_eq!(dialog_layers(cx), 1, "one sheet, reading then asking");
        assert!(asking(&view, cx), "the questions ask");
        let reading = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &"review-sheet-reading".into()).is_some()
        });
        assert!(!reading, "no longer reading");
        assert!(
            label(cx, "install-questions-add").is_some(),
            "the questions' own Add shows"
        );
        cx.simulate_keystrokes("enter");
        settle_library(cx);
        assert_eq!(dialog_layers(cx), 0, "Return added and closed the sheet");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
    }

    /// The queue chosen in the old Library is reading a plugin when the window switches
    /// Library; the queue ends rather than installing the next plugin into the new Library.
    #[gpui::test]
    fn a_switch_ends_the_plugin_queue(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        cx.update(|_, cx| {
            desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
        });
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.start_plugin_queue(vec![offer("one"), offer("two")], window, cx);
                assert!(library.plugin_queue.is_some(), "the queue did not start");
            });
        });
        settle_library(cx);
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });

        assert_eq!(
            view.read_with(cx, |view, cx| view
                .library
                .read(cx)
                .plugin_queue
                .as_ref()
                .map(|queue| (
                    matches!(queue.step, super::QueueStep::Reading(_)),
                    queue.waiting.len()
                ))),
            None,
            "the old Library's queue went on in the new one (reading, waiting)"
        );
        settle_library(cx);
    }

    /// The picker opened over the old Library's plugins ends at a switch, like the other Library
    /// sheets: its Add cannot start bringing them into the new Library.
    #[gpui::test]
    fn a_switch_ends_the_plugin_picker(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::dialog_layers;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        cx.update(|_, cx| {
            desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
        });
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.show_plugin_picker(vec![offer("one")], Vec::new(), window, cx);
            });
        });
        settle_library(cx);
        assert_eq!(dialog_layers(cx), 1, "the picker did not open");
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert_eq!(
            dialog_layers(cx),
            0,
            "the picker stayed open across the switch"
        );
        cx.update(|window, cx| {
            window.dispatch_action(
                Box::new(gpui_component::dialog::Confirm { secondary: false }),
                cx,
            );
        });
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the old Library's picker started bringing its plugins into the new Library"
        );
        settle_library(cx);
    }

    /// Starts a queue of `offers` whose first plugin, release-tools, reads as `library`'s own
    /// preview; the rest read as a queue does.
    fn queue_with_release_tools(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        library: &TempLibrary,
        offers: Vec<PluginOffer>,
        cx: &mut gpui::VisualTestContext,
    ) {
        let preview = super::super::one_click::tests::plugin_preview(library, "release-tools");
        queue_from(view, vec![preview], offers, false, cx);
    }

    /// Starts a queue of `offers` whose first plugins read as `previews`, in order (the sandbox
    /// has no git); the rest read as a queue does. Its review sheet opens as the queue starts
    /// when `opens_sheet`, as the picker's does.
    fn queue_from(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        previews: Vec<runtime::sources::GitPreview>,
        offers: Vec<PluginOffer>,
        opens_sheet: bool,
        cx: &mut gpui::VisualTestContext,
    ) {
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                let mut queue = PluginQueue {
                    opens_sheet,
                    ..PluginQueue::new(offers, Vec::new())
                };
                for git in previews {
                    let (plugin, _) = queue
                        .begin_read()
                        .unwrap_or_else(|| panic!("a plugin waits"));
                    let install = super::super::one_click::GitInstall {
                        git,
                        request: None,
                        plugin: Some(crate::routes::library::git_sheet_preview::PluginRef {
                            marketplace:
                                crate::routes::discover::discover_picks::tests::marketplace(1),
                            plugin: domain::upstream::UpstreamName::parse(&plugin.name())
                                .unwrap_or_else(|error| panic!("{error}")),
                            flags: Vec::new(),
                        }),
                    }
                    .read_install();
                    queue.read_done(install);
                }
                library.begin_plugin_queue(queue, window, cx);
            });
        });
        settle_library(cx);
    }

    /// How many notifications the window shows.
    fn notices(cx: &mut gpui::VisualTestContext) -> usize {
        cx.update(|window, cx| gpui_component::WindowExt::notifications(window, cx).len())
    }

    fn click(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) {
        let id = id.into();
        let bounds = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle_library(cx);
    }

    fn label(cx: &mut gpui::VisualTestContext, id: impl Into<gpui::ElementId>) -> Option<String> {
        let id = id.into();
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id)
                .label()
                .map(str::to_owned)
        })
    }

    /// A queue asks about a plugin's permission once, in the dialog adding opens, and waits
    /// for it; Return adds with Allow off, so the field is declined rather than left waiting on
    /// the skill. Once the queue ends it says so once, in one notification.
    #[gpui::test]
    fn the_queue_asks_once_then_says_how_it_went(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        queue_with_release_tools(&view, &library, vec![offer("release-tools")], cx);
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_some()),
            "the queue waits for the answer"
        );
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).sheet_open(cx)),
            "the plugin's permission asks"
        );
        cx.simulate_keystrokes("enter");
        settle_library(cx);
        assert!(
            view.read_with(cx, |view, cx| !view.library.read(cx).sheet_open(cx)),
            "Return adds and closes the dialog"
        );
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
        let waiting = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .requests()
                .read(cx)
                .has_waiting_files()
        });
        assert!(
            !waiting,
            "the plugin's permission field is declined, so nothing waits on it"
        );
        assert_eq!(notices(cx), 1, "the queue says how it went once");
        assert!(!cx.has_pending_prompt(), "nothing asks to uninstall");
    }

    /// A queue of two where one plugin can't come over says so once, in one summary sheet
    /// naming it and why, never in a notification per plugin; Try again brings over only that
    /// one.
    #[gpui::test]
    fn a_failed_plugin_is_said_once_in_the_summary_and_tried_again_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        // Without the app's git the second plugin's marketplace can't be read.
        queue_with_release_tools(
            &view,
            &library,
            vec![offer("release-tools"), offer("missing")],
            cx,
        );
        cx.simulate_keystrokes("enter");
        settle_library(cx);
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
        assert_eq!(notices(cx), 0, "no notification per plugin");
        assert!(
            view.read_with(cx, |view, cx| view
                .library
                .read(cx)
                .sheet_dialogs()
                .read(cx)
                .dialog(crate::routes::library::sheet_dialogs::Sheet::QueueSummary)
                .is_some()),
            "one summary sheet opens"
        );
        assert!(!cx.has_pending_prompt(), "nothing asks to uninstall");
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Added 1 of 2 · 1 couldn't be added")
        );
        assert_eq!(
            label(cx, ("queue-summary-failure", 0usize)).as_deref(),
            Some("missing: Couldn't find this plugin")
        );
        click(cx, "queue-summary-retry");
        // Only the failed plugin is tried again; it fails again at once, and the summary still
        // counts the one that came over before.
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Added 1 of 2 · 1 couldn't be added")
        );
        assert_eq!(
            label(cx, ("queue-summary-added-plugin", 0usize)).as_deref(),
            Some("release-tools: Added")
        );
        assert_eq!(notices(cx), 0);
        click(cx, "queue-summary-close");
        assert!(
            view.read_with(cx, |view, cx| !view.library.read(cx).sheet_open(cx)),
            "Close closes the summary"
        );
    }

    /// The skill `review` the plugin review-kit brings, with other files than the person's.
    const THEIRS: &str = "---\nname: review\ndescription: Theirs.\n---\n# Theirs\n";

    /// A Library with the person's own `review`, and a queue of review-kit (which brings
    /// another `review`, answered Replace) and a plugin whose marketplace can't be read.
    /// Returns the person's `review`.
    fn queue_replacing_mine<'a>(
        library: &TempLibrary,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        domain::identifiers::ResourceId,
        gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        &'a mut gpui::VisualTestContext,
    ) {
        use super::super::one_click::tests::{plugin_with, preview_of};
        let mine = library
            .create_skill("review", "# Mine\n")
            .unwrap_or_else(|error| panic!("{error}"));
        let preview = preview_of(
            library,
            plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
        );
        let (view, cx) = open_library(cx, library);
        queue_from(
            &view,
            vec![preview],
            vec![offer("review-kit"), offer("missing")],
            false,
            cx,
        );
        click(cx, ("install-questions-clash-option", 1usize));
        click(cx, "install-questions-add");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
        (mine, view, cx)
    }

    /// The content of the Library's Resource named `name`.
    fn content_of(library: &TempLibrary, name: &str) -> Option<String> {
        storage::library_store::LibraryStore::open(library.path())
            .and_then(|mut store| store.authoritative_snapshot())
            .unwrap_or_else(|error| panic!("{error}"))
            .resources
            .into_iter()
            .find(|resource| resource.name == name)
            .map(|resource| resource.entrypoint_content.clone())
    }

    /// A Library with the person's own `review` and `notes`, and a queue of review-kit and
    /// notes-kit, each bringing another of one of them.
    fn queue_of_two_clashing<'a>(
        library: &TempLibrary,
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        &'a mut gpui::VisualTestContext,
    ) {
        use super::super::one_click::tests::{plugin_with, preview_of};
        for name in ["review", "notes"] {
            library
                .create_skill(name, "# Mine\n")
                .unwrap_or_else(|error| panic!("{error}"));
        }
        let notes = "---\nname: notes\ndescription: Theirs.\n---\n# Theirs\n";
        let previews = vec![
            preview_of(
                library,
                plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
            ),
            preview_of(
                library,
                plugin_with("notes-kit", &[("skills/notes/SKILL.md", notes, false)]),
            ),
        ];
        let (view, cx) = open_library(cx, library);
        queue_from(
            &view,
            previews,
            vec![offer("review-kit"), offer("notes-kit")],
            false,
            cx,
        );
        (view, cx)
    }

    fn asking(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        cx: &gpui::VisualTestContext,
    ) -> bool {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .sheet_dialogs()
                .read(cx)
                .dialog(crate::routes::library::sheet_dialogs::Sheet::InstallQuestions)
                .is_some()
        })
    }

    /// Two plugins that each ask about a taken name ask in one sheet, a section each, before
    /// either installs; Add installs both with their answers, and the queue says so once.
    #[gpui::test]
    fn a_queue_asks_every_plugins_questions_in_one_sheet(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::dialog_layers;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = queue_of_two_clashing(&library, cx);
        assert!(asking(&view, cx), "the questions ask");
        assert_eq!(dialog_layers(cx), 1, "one sheet asks for both plugins");
        assert_eq!(
            label(cx, ("install-questions-plugin-heading", 0usize)).as_deref(),
            Some("review-kit")
        );
        assert_eq!(
            label(cx, ("install-questions-plugin-heading", 1usize)).as_deref(),
            Some("notes-kit")
        );
        assert!(content_of(&library, "review").is_some_and(|content| content.contains("Mine")));
        // Replace on review-kit's review and on notes-kit's notes.
        click(cx, ("install-questions-clash-option", 1usize));
        click(cx, ("install-questions-clash-option", 3usize));
        click(cx, "install-questions-add");
        assert!(!asking(&view, cx), "Add closes the sheet");
        assert_eq!(dialog_layers(cx), 0, "nothing else asks");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
        for name in ["review", "notes"] {
            let content = content_of(&library, name).unwrap_or_default();
            assert!(content.contains("Theirs"), "{name}: {content}");
        }
        assert_eq!(notices(cx), 1, "the queue says how it went once");
    }

    /// Two plugins of a batch that bring the same skill ask once which one adds it; the other
    /// leaves it out and still adds the rest of what it brings.
    #[gpui::test]
    fn a_clash_between_two_plugins_in_a_batch_is_asked_once(cx: &mut gpui::TestAppContext) {
        use super::super::one_click::tests::{plugin_with, preview_of};
        use crate::test_harness::dialog_layers;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let tools = "---\nname: review\ndescription: Tools'.\n---\n# Tools'\n";
        let lint = "---\nname: lint\ndescription: Lint.\n---\n# Lint\n";
        let previews = vec![
            preview_of(
                &library,
                plugin_with("review-kit", &[("skills/review/SKILL.md", THEIRS, false)]),
            ),
            preview_of(
                &library,
                plugin_with(
                    "review-tools",
                    &[
                        ("skills/review/SKILL.md", tools, false),
                        ("skills/lint/SKILL.md", lint, false),
                    ],
                ),
            ),
        ];
        let (view, cx) = open_library(cx, &library);
        queue_from(
            &view,
            previews,
            vec![offer("review-kit"), offer("review-tools")],
            false,
            cx,
        );
        assert_eq!(dialog_layers(cx), 1, "one sheet asks");
        assert_eq!(
            label(cx, ("install-questions-shared", 0usize)).as_deref(),
            Some("review"),
            "review is asked once"
        );
        assert_eq!(
            label(cx, ("install-questions-shared-option", 1usize)).as_deref(),
            Some("From review-tools")
        );
        let drawn = |cx: &mut gpui::VisualTestContext, id: gpui::ElementId| {
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                gpui_base::test_support::find(window, &[], &id).is_some()
            })
        };
        assert!(
            !drawn(cx, ("install-questions-shared", 1usize).into()),
            "one question for one name"
        );
        assert!(
            !drawn(cx, ("install-questions-plugin", 0usize).into()),
            "neither plugin asks anything of its own"
        );
        click(cx, ("install-questions-shared-option", 1usize));
        click(cx, "install-questions-add");
        assert!(!asking(&view, cx), "Add closes the sheet");
        assert!(content_of(&library, "review").is_some_and(|content| content.contains("Tools'")));
        assert!(
            content_of(&library, "lint").is_some(),
            "review-tools adds the rest"
        );
        assert_eq!(notices(cx), 1, "the queue says how it went once");
    }

    /// Cancel in the one sheet installs none of the plugins, and the queue ends.
    #[gpui::test]
    fn cancel_in_the_batch_sheet_installs_nothing(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = queue_of_two_clashing(&library, cx);
        assert!(asking(&view, cx), "the questions ask");
        click(cx, ("install-questions-clash-option", 1usize));
        click(cx, "install-questions-cancel");
        assert!(!asking(&view, cx), "Cancel closes the sheet");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "the queue ended"
        );
        for name in ["review", "notes"] {
            let content = content_of(&library, name).unwrap_or_default();
            assert!(content.contains("Mine"), "{name}: {content}");
        }
        assert!(
            view.read_with(cx, |view, cx| view
                .library
                .read(cx)
                .sources()
                .read(cx)
                .statuses()
                .is_empty()),
            "no plugin was added"
        );
        assert_eq!(notices(cx), 0);
    }

    /// The person's `mine` is their own version again, and its updates are paused.
    fn assert_mine_is_back(
        library: &TempLibrary,
        mine: &domain::identifiers::ResourceId,
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        cx: &gpui::VisualTestContext,
    ) {
        let content = storage::library_store::LibraryStore::open(library.path())
            .and_then(|mut store| store.authoritative_snapshot())
            .unwrap_or_else(|error| panic!("{error}"))
            .resources
            .into_iter()
            .find(|resource| resource.id == *mine)
            .map_or_else(
                || panic!("no review"),
                |resource| resource.entrypoint_content.clone(),
            );
        assert!(content.contains("Mine"), "{content}");
        let updates = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .sources()
                .read(cx)
                .for_resource(mine)
                .and_then(|status| status.updates_of(mine))
        });
        assert_eq!(
            updates,
            Some(engine::upstream::FollowState::Paused(
                engine::upstream::PauseReason::WentBack
            )),
            "going back pauses the skill's updates"
        );
    }

    /// A queue whose summary opens in a sheet offers Undo replace in its footer, which puts the
    /// person's version back, pauses its updates, and says so where the button was.
    #[gpui::test]
    fn the_summary_sheet_offers_undo_replace(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (mine, view, cx) = queue_replacing_mine(&library, cx);
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Added 1 of 2 · 1 couldn't be added · review replaced")
        );
        assert_eq!(
            label(cx, "queue-summary-undo-replace").as_deref(),
            Some(super::super::one_click::UNDO_REPLACE)
        );
        click(cx, "queue-summary-undo-replace");
        assert_mine_is_back(&library, &mine, &view, cx);
        assert_eq!(
            label(cx, "queue-summary-undo-state").as_deref(),
            Some("your review is back")
        );
        let still_offered = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(
                window,
                &[],
                &gpui::ElementId::from("queue-summary-undo-replace"),
            )
            .is_some()
        });
        assert!(!still_offered, "Undo replace is done");
    }
}
