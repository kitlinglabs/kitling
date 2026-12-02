//! Bringing a harness's plugins to the user's other harnesses: reading which plugins a harness
//! has, the picker, and the queue that brings each chosen plugin over.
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
use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer};
use crate::routes::library::git_sheet_preview::PluginRef;
use crate::routes::library::harness_plugins::{
    ADD_PLUGINS_TITLE, HarnessPlugins, MOVE_TITLE, PluginPicker, PluginPickerFooter,
    PluginPickerView, QueueFailure, QueueMoved, QueueSummary, QueueSummaryFooter, QueueSummaryView,
    SummaryPlace, queue_progress, reading_progress,
};
use crate::routes::library::install_questions_presenters::plugins_title;
use crate::routes::library::install_questions_view::{
    CancelAction, ReviewSheet, ReviewSheetFooter,
};
use desktop_app::agent_setup::AgentSetup;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::GitService;
use domain::harness::HarnessId;
use domain::trust::visible_text;
use engine::one_click::InstallChoices;
use gpui::{AppContext as _, Context, Entity, Focusable as _, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// What to do once the plugins are read.
pub(super) type AfterRead = Box<
    dyn FnOnce(&mut LibrarySessionController, &mut Window, &mut Context<LibrarySessionController>),
>;

/// One plugin a queue brings over.
#[derive(Clone)]
pub(crate) enum QueuePlugin {
    /// One a harness or a team has: its marketplace is read first.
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
    /// The queue's one summary, said at `place`; plugins Claude Code had that moved whole are
    /// then offered for removal from it.
    Summary { moving: bool, place: SummaryPlace },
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
    /// The plugins installed whole (nothing left behind, every skill working), which the
    /// harness that installed them can now let go of.
    moved: Vec<PluginOffer>,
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
    fn new(
        chosen: Vec<PluginOffer>,
        moving: bool,
        place: SummaryPlace,
        carried: Vec<Replaced>,
    ) -> Self {
        Self::of(
            chosen.into_iter().map(QueuePlugin::Offered).collect(),
            QueueReport::Summary { moving, place },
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
            moved: Vec::new(),
            carried,
            earlier: QueueSummary::default(),
            marketplaces: HashMap::new(),
            opens_sheet: false,
            sheet: None,
        }
    }

    /// Try again on `summary`: only its failed plugins, said at `place`, counted with the
    /// plugins that came over or were kept before. `carried` is what it replaced and was not
    /// undone.
    fn retrying(summary: &QueueSummary, place: SummaryPlace, carried: Vec<Replaced>) -> Self {
        Self {
            total: summary.total,
            earlier: QueueSummary {
                failed: Vec::new(),
                replaced: Vec::new(),
                ..summary.clone()
            },
            ..Self::new(summary.failed_offers(), summary.moving, place, carried)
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
    fn begin_install(&mut self) -> Option<(QueuePlugin, ReadInstall, InstallChoices, QueueTurn)> {
        if !matches!(self.step, QueueStep::Waiting) {
            return None;
        }
        let (plugin, install, choices) = self.answered.pop_front()?;
        self.current = Some(plugin.clone());
        let turn = QueueTurn(Arc::default());
        self.step = QueueStep::Installing(turn.clone());
        Some((plugin, install, choices, turn))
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
    /// next. An install that moved `plugin` (the current one) whole, when Claude Code
    /// installed it, lets Claude Code then let go of it.
    pub(crate) fn ended(&mut self, plugin: &str, end: InstallEnd) {
        self.step = QueueStep::Waiting;
        let Some(current) = self.current.take() else {
            return;
        };
        if let Some(offer) = current.offer()
            && end.installed() == Some(true)
            && offer.plugin == plugin
            && offer
                .ids
                .iter()
                .any(|(harness, _)| *harness == HarnessId::ClaudeCode)
        {
            self.moved.push(offer.clone());
        }
        self.ends.push((current, end));
    }

    /// The current plugin could not be read, for the reason `line`.
    fn read_failed(&mut self, line: &str) {
        let plugin = self.current.as_ref().map_or_default(QueuePlugin::name);
        self.ended(&plugin, InstallEnd::Failed(line.to_owned()));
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

    /// What the queue's place says while it runs: "Reading 19 plugins…", then "Moving 12
    /// plugins…"; `None` for Setup's plugins, whose row says it, or while the sheet asks.
    fn progress(&self) -> Option<String> {
        let QueueReport::Summary { moving, .. } = self.report else {
            return None;
        };
        match self.step {
            QueueStep::Reading(_) => Some(queue_progress(false, moving, self.total)),
            QueueStep::Installing(_) => Some(queue_progress(true, moving, self.installing)),
            QueueStep::Waiting | QueueStep::Reviewing(_) => None,
        }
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
            moving: matches!(self.report, QueueReport::Summary { moving: true, .. }),
            total: self.total,
            moved: self
                .earlier
                .moved
                .iter()
                .cloned()
                .chain(offered().filter_map(|(offer, end)| {
                    end.installed().map(|whole| QueueMoved {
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

    /// Reads which plugins the user has installed in a harness, from the last observation; no
    /// harness file is read. Then `then`, if given. A read in flight is replaced, and what it
    /// would have done after runs once this one lands.
    pub(crate) fn read_harness_plugins(
        &mut self,
        then: Option<AfterRead>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let (Some(library), Some(supervisor)) =
            (self.library_id(), cx.try_global::<ApplicationSupervisor>())
        else {
            return;
        };
        self.pending_after_read.extend(then);
        let harnesses = supervisor.active_harnesses(cx);
        let read = supervisor.handle().read_installed_plugins(&library, cx);
        let plugins = self.harness_plugins.clone();
        self.harness_plugins_read = Some(cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let after = std::mem::take(&mut this.pending_after_read);
                match read {
                    Ok(installed) => {
                        plugins.update(cx, |plugins, cx| plugins.receive(installed, harnesses, cx));
                        for then in after {
                            then(this, window, cx);
                        }
                    }
                    Err(error) => tracing::warn!(%error, "could not read the installed plugins"),
                }
            });
        }));
    }

    /// Harnesses were added: once the plugins are read, offers to move into Kitling the ones
    /// they lack, which Kitling then gives them. Nothing shows when there are none, or while
    /// another sheet is open.
    pub(crate) fn offer_plugins_to(
        &mut self,
        added: Vec<HarnessId>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        self.read_harness_plugins(
            Some(Box::new(move |this, window, cx| {
                this.open_move_picker(&added, SummaryPlace::Sheet, window, cx);
            })),
            window,
            cx,
        );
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

    /// Opens the picker's dialog over `offers`.
    fn show_plugin_picker(
        &self,
        offers: Vec<PluginOffer>,
        added: Vec<HarnessId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_picker(PluginPicker::new(offers, added), window, cx);
    }

    /// Move into Kitling: the picker with every plugin a harness installed that the Library does
    /// not follow yet, or, when harnesses were just
    /// `added`, only those one of them lacks. Its queue says how it went at `place`.
    pub(crate) fn open_move_picker(
        &self,
        added: &[HarnessId],
        place: SummaryPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sheet_open(cx) || window.has_active_dialog(cx) || self.plugin_queue.is_some() {
            return;
        }
        let offers = self
            .harness_plugins
            .read(cx)
            .move_offers(self.sources.read(cx).statuses())
            .into_iter()
            .filter(|offer| {
                added.is_empty() || offer.missing.iter().any(|harness| added.contains(harness))
            })
            .collect::<Vec<_>>();
        if !offers.is_empty() {
            self.show_picker(PluginPicker::moving(offers, place), window, cx);
        }
    }

    /// Opens the picker's dialog.
    fn show_picker(&self, picker: PluginPicker, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.new(|_| picker);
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
    /// queue says how it went once, at `place`; a summary said in place before is cleared.
    pub(crate) fn start_plugin_queue(
        &mut self,
        chosen: Vec<PluginOffer>,
        moving: bool,
        place: SummaryPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue = PluginQueue {
            opens_sheet: true,
            ..PluginQueue::new(chosen, moving, place, Vec::new())
        };
        self.begin_plugin_queue(queue, window, cx);
    }

    /// Try again on a queue's `summary`: brings over only the plugins that failed, at `place`.
    /// What it replaced and was not undone (Undo replace at `undo`) stays offered for Undo
    /// replace when the new queue ends.
    pub(crate) fn retry_plugin_queue(
        &mut self,
        summary: &QueueSummary,
        undo: UndoReplace,
        place: SummaryPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let carried = if summary.undoable(undo) {
            summary.replaced.clone()
        } else {
            Vec::new()
        };
        let queue = PluginQueue::retrying(summary, place, carried);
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
        if matches!(queue.report, QueueReport::Summary { .. }) {
            self.harness_plugins
                .update(cx, |plugins, cx| plugins.set_summary(None, cx));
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
        self.harness_plugins
            .update(cx, |plugins, cx| plugins.set_progress(None, cx));
        self.collect_git_cache(cx);
        if let Some(next) = self.later_plugin_queues.pop_front() {
            self.begin_plugin_queue(next, window, cx);
        }
    }

    /// Undo replace on Setup's Move into Kitling row: the person's own that the queue said in
    /// place replaced go back (their updates paused), said on the row.
    pub(crate) fn undo_queue_replace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let replaced = self.harness_plugins.update(cx, |plugins, cx| {
            let replaced = plugins
                .summary()
                .filter(|summary| summary.undoable(plugins.undo()))
                .map(|summary| summary.replaced.clone())?;
            plugins.set_undo(UndoReplace::Undoing, cx);
            Some(replaced)
        });
        let Some(replaced) = replaced else {
            return;
        };
        self.undo_replace(
            replaced,
            Box::new(|this, result, _, cx| {
                this.harness_plugins.update(cx, |plugins, cx| {
                    plugins.set_undo(UndoReplace::after(&result), cx);
                });
            }),
            window,
            cx,
        );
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
        if let Some((plugin, install, choices, turn)) = queue.begin_install() {
            self.show_queue_progress(cx);
            self.install_with_choices(
                install,
                &choices,
                None,
                queue_install_ended(plugin.name(), turn),
                window,
                cx,
            );
            return;
        }
        if matches!(queue.step, QueueStep::Waiting) {
            self.finish_plugin_queue(window, cx);
        }
    }

    /// What the Move into Kitling row, and the review sheet while the plugins are read, say
    /// while the queue runs.
    fn show_queue_progress(&self, cx: &mut Context<Self>) {
        let Some(queue) = self.plugin_queue.as_ref() else {
            return;
        };
        if let Some(sheet) = &queue.sheet {
            let reading = queue.reading();
            sheet.update(cx, |sheet, cx| sheet.set_reading(reading, cx));
        }
        let progress = queue.progress();
        self.harness_plugins
            .update(cx, |plugins, cx| plugins.set_progress(progress, cx));
    }

    /// The queue ended: it says once how it went (in place, in one sheet, or on Setup's row),
    /// then offers to let Claude Code go of the plugins that moved whole. A queue waiting for
    /// it starts.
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
        let moved = std::mem::take(&mut queue.moved);
        match queue.report {
            QueueReport::Summary { place, .. } => {
                self.harness_plugins
                    .update(cx, |plugins, cx| plugins.set_progress(None, cx));
                let partial = summary.partial();
                self.say_queue_ended(summary, place, window, cx);
                if !moved.is_empty() {
                    Self::offer_uninstall(self.library_id(), moved, partial, window, cx);
                }
            }
            QueueReport::Setup(done) => {
                done(queue.ends.into_iter().map(|(_, end)| end).collect(), cx);
            }
        }
        if let Some(next) = self.later_plugin_queues.pop_front() {
            self.begin_plugin_queue(next, window, cx);
        }
    }

    /// Reads `plugin` for the queue (its marketplace first, when a harness or team has it);
    /// only an answer to `turn` moves the queue.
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
        let installed_copy = offer.installed_copy.clone();
        let repository = offer.repository;
        if let Some(read) = self
            .plugin_queue
            .as_ref()
            .and_then(|queue| queue.marketplaces.get(&repository))
            .cloned()
        {
            self.read_offered_plugin(read, plugin, installed_copy, turn, window, cx);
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
                this.read_offered_plugin(read, plugin, installed_copy, turn, window, cx);
            });
        })
        .detach();
    }

    /// Reads `plugin` from its marketplace `read` (`None`: it couldn't be read) for the queue,
    /// or, when the marketplace dropped or renamed it, Claude Code's `installed_copy`.
    fn read_offered_plugin(
        &mut self,
        read: Option<Arc<runtime::sources::Marketplace>>,
        plugin: domain::upstream::UpstreamName,
        installed_copy: Option<std::path::PathBuf>,
        turn: QueueTurn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(marketplace) = read else {
            self.collect_git_cache(cx);
            self.plugin_failed(COULDNT_READ_MARKETPLACE, window, cx);
            return;
        };
        let flags = marketplace
            .catalog
            .plugin(&plugin)
            .map(|entry| entry.flags.clone());
        match (flags, installed_copy) {
            (Some(flags), _) => {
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
            // The marketplace dropped or renamed it: Claude Code's installed copy moves
            // instead, still recorded as the marketplace's plugin.
            (None, Some(folder)) => {
                self.read_installed_plugin(
                    PluginRef {
                        marketplace,
                        plugin,
                        flags: Vec::new(),
                    },
                    folder,
                    queue_plugin_read(turn),
                    window,
                    cx,
                );
            }
            (None, None) => {
                self.collect_git_cache(cx);
                self.plugin_failed(NO_LONGER_LISTED, window, cx);
            }
        }
    }

    /// Asks once whether Claude Code should let go of the plugins that moved whole into
    /// Kitling, then runs Claude Code's own uninstall for each. The `partial` that moved only
    /// in part are not offered, and the prompt says they stay.
    /// Kitling never edits Claude Code's settings itself. Until they are removed,
    /// "Provided by plugin" keeps each from loading twice.
    fn offer_uninstall(
        library: Option<engine::ids::LibraryId>,
        moved: Vec<PluginOffer>,
        partial: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names: Vec<String> = moved.iter().map(|offer| offer.plugin.clone()).collect();
        let setup = desktop_app::host::Host::get(cx).agent_setup;
        let detail = uninstall_detail(names.len(), partial);
        let confirmation = window.prompt(
            gpui::PromptLevel::Info,
            &uninstall_title(&names),
            Some(&detail),
            &[
                gpui::PromptButton::cancel(KEEP_BOTH),
                gpui::PromptButton::ok(REMOVE_FROM_CLAUDE),
            ],
            cx,
        );
        cx.spawn_in(window, async move |_, cx| {
            if !matches!(confirmation.await, Ok(1)) {
                return;
            }
            let ids: Vec<(String, String)> = moved
                .iter()
                .filter_map(|offer| {
                    offer
                        .ids
                        .iter()
                        .find(|(harness, _)| *harness == HarnessId::ClaudeCode)
                        .map(|(_, id)| (offer.plugin.clone(), id.clone()))
                })
                .collect();
            let removed = cx
                .background_spawn(async move { uninstall_from_claude(&ids, setup.as_ref()) })
                .await;
            let _ = cx.update(|window, cx| {
                // Claude Code changed its records: read them now, so Kitling's copies reach it.
                if let (Some(library), Some(supervisor)) =
                    (&library, cx.try_global::<ApplicationSupervisor>())
                {
                    supervisor.handle().observe_plugins(library);
                }
                let notification = match removed {
                    Ok(count) => Notification::success(removed_message(count)),
                    Err(failure) => Notification::warning(failure),
                };
                window.push_notification(notification, cx);
            });
        })
        .detach();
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

    /// The queue ended as `summary` says, said once at `place`: on Setup's Move into Kitling
    /// row, or (outside Setup) in one sheet when some plugins couldn't come over, otherwise in
    /// one notification.
    fn say_queue_ended(
        &self,
        summary: QueueSummary,
        place: SummaryPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match place {
            SummaryPlace::InPlace => {
                self.harness_plugins
                    .update(cx, |plugins, cx| plugins.set_summary(Some(summary), cx));
            }
            SummaryPlace::Sheet if summary.failed.is_empty() => {
                if summary.added() > 0 || !summary.replaced.is_empty() {
                    let notification = Notification::success(summary.line());
                    let notification = if summary.replaced.is_empty() {
                        notification
                    } else {
                        Self::with_undo_replace(notification, summary.replaced, cx)
                    };
                    window.push_notification(notification, cx);
                }
            }
            SummaryPlace::Sheet => self.show_queue_summary(summary, window, cx),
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
        let title = if summary.moving {
            MOVE_TITLE
        } else {
            ADD_PLUGINS_TITLE
        };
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
            move |_| title.into(),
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

    /// Ends a move into Kitling that replaced the person's own `replaced`, said at `place`.
    ///
    /// As a queue's end says it: on Setup's Move into Kitling row (the one plugin moved), or in
    /// the summary sheet (one moved, `release-tools` couldn't). For verify scenarios: the
    /// sandbox has no git, so no real move replaces anything.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub(crate) fn show_finished_move(
        &self,
        replaced: Replaced,
        place: SummaryPlace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let failed = match place {
            SummaryPlace::InPlace => Vec::new(),
            SummaryPlace::Sheet => vec![QueueFailure {
                offer: PluginOffer {
                    plugin: "release-tools".to_owned(),
                    repository: "github.com/acme/plugins".to_owned(),
                    has: vec![HarnessId::ClaudeCode],
                    missing: Vec::new(),
                    ids: vec![(HarnessId::ClaudeCode, "release-tools@acme".to_owned())],
                    installed_copy: None,
                },
                line: PLUGIN_UNAVAILABLE.to_owned(),
            }],
        };
        let summary = QueueSummary {
            moving: true,
            total: 1 + failed.len(),
            moved: vec![QueueMoved {
                plugin: "deslop".to_owned(),
                whole: true,
            }],
            kept: 0,
            failed,
            replaced: vec![replaced],
        };
        match place {
            SummaryPlace::InPlace => self.say_queue_ended(summary, place, window, cx),
            SummaryPlace::Sheet => self.show_queue_summary(summary, window, cx),
        }
    }

    /// A move of 19 plugins into Kitling, just chosen in the picker, held at the read of its
    /// seventh: its review sheet says so (when `sheet`), and so does the Move into Kitling row.
    /// For verify scenarios: the sandbox has no git, so the read is held rather than run.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub(crate) fn show_reading_move(
        &mut self,
        sheet: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let offers = (1..=19)
            .map(|index| PluginOffer {
                plugin: format!("plugin-{index}"),
                repository: "github.com/acme/plugins".to_owned(),
                has: vec![HarnessId::ClaudeCode],
                missing: Vec::new(),
                ids: vec![(HarnessId::ClaudeCode, format!("plugin-{index}@acme"))],
                installed_copy: None,
            })
            .collect();
        let mut queue = PluginQueue {
            opens_sheet: sheet,
            ..PluginQueue::new(offers, true, SummaryPlace::Sheet, Vec::new())
        };
        // Six read before; the seventh's read is never answered.
        for _ in 0..6 {
            if queue.begin_read().is_some() {
                queue.step = QueueStep::Waiting;
            }
        }
        let _ = queue.begin_read();
        self.plugin_queue = Some(queue);
        self.open_review_sheet(window, cx);
        self.show_queue_progress(cx);
    }

    /// A move of eight plugins into Kitling, all read, whose one review is open: review-kit
    /// asks about two taken names and tool access, release-tools about tool access,
    /// review-tools and lint-kit both bring `lint` (asked once), and four ask nothing. For
    /// verify scenarios: the sandbox has no git, so the plugins are read as samples.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub(crate) fn show_batched_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Each plugin's skills: name, whether the name is taken, and the tools it asks for.
        type SampleSkill = (&'static str, bool, &'static [&'static str]);
        let plugins: [(&str, &[SampleSkill]); 8] = [
            (
                "review-kit",
                &[
                    (
                        "code-review",
                        true,
                        &["Read", "Grep", "Glob", "Bash(git diff:*)"],
                    ),
                    ("study", true, &[]),
                ],
            ),
            (
                "release-tools",
                &[("release-notes", false, &["Bash(git push:*)"])],
            ),
            (
                "review-tools",
                &[("lint", false, &[]), ("format", false, &[])],
            ),
            ("lint-kit", &[("lint", false, &[])]),
            ("deploy-kit", &[("deploy", false, &[])]),
            ("standup", &[("standup-notes", false, &[])]),
            ("docs-helper", &[("docs", false, &[])]),
            ("pdf-tools", &[("pdf", false, &[])]),
        ];
        let mut queue = PluginQueue::new(
            plugins
                .iter()
                .map(|(plugin, _)| PluginOffer {
                    plugin: (*plugin).to_owned(),
                    repository: "github.com/acme/plugins".to_owned(),
                    has: vec![HarnessId::ClaudeCode],
                    missing: Vec::new(),
                    ids: vec![(HarnessId::ClaudeCode, format!("{plugin}@acme"))],
                    installed_copy: None,
                })
                .collect(),
            true,
            SummaryPlace::InPlace,
            Vec::new(),
        );
        for (plugin, members) in plugins {
            let members = members
                .iter()
                .filter_map(|(name, taken, tools)| sample_member(name, *taken, tools))
                .collect();
            match ReadInstall::sample(plugin, members) {
                Ok(install) if queue.begin_read().is_some() => queue.read_done(install),
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(%error, "the sample plugin could not be read");
                    return;
                }
            }
        }
        self.begin_plugin_queue(queue, window, cx);
    }
}

/// Why a plugin's marketplace could not be read, in the queue's summary.
const COULDNT_READ_MARKETPLACE: &str = "Couldn't read its marketplace";
/// Why a plugin was not found in a marketplace that was read: the catalog dropped or renamed it.
const NO_LONGER_LISTED: &str = "Its marketplace no longer lists it";

/// What runs once the queue's install of the plugin `name` ends: how it ended is recorded for
/// the queue's one summary (no notification of its own), an install that moved it whole for
/// the uninstall offer, and the next plugin follows. Only the install the queue waits on moves
/// it.
fn queue_install_ended(name: String, turn: QueueTurn) -> super::one_click::Ended {
    super::one_click::Ended::inline(move |this, end, window, cx| {
        let Some(queue) = this
            .plugin_queue
            .as_mut()
            .filter(|queue| queue.is_turn(&turn))
        else {
            return;
        };
        queue.ended(&name, end.clone());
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

/// A skill a sample plugin brings: its name, whether the person has one by that name (which
/// Replace may replace), and the tools it asks to run without asking.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
fn sample_member(
    name: &str,
    taken: bool,
    tools: &[&str],
) -> Option<engine::install_preview::InstallPreview> {
    use engine::install_preview::{InstallDecision, InstallPreview, Permission, PermissionsAsk};
    let mine = domain::identifiers::ResourceId::try_new(format!("sample-{name}")).ok()?;
    Some(InstallPreview {
        address: format!("github.com/acme/plugins/skills/{name}"),
        commit: Some("a".repeat(40)),
        kind: domain::resource::ResourceKind::Skill,
        name: name.to_owned(),
        description: String::new(),
        name_taken: taken,
        linkable: None,
        replaceable: taken.then_some(Ok(mine)),
        same_files: false,
        keep_both_slug: None,
        bundle_digest: domain::identifiers::BundleDigest::try_from(format!(
            "sha256:{}",
            "a".repeat(64)
        ))
        .ok()?,
        files: Vec::new(),
        skipped: Vec::new(),
        targets: Vec::new(),
        project_name: None,
        project_id: None,
        flags: Vec::new(),
        decisions: vec![InstallDecision {
            path: "SKILL.md".to_owned(),
            digest: "sample".to_owned(),
            permissions: (!tools.is_empty()).then(|| {
                PermissionsAsk::Fields(vec![Permission {
                    field: "allowed-tools".to_owned(),
                    value: tools.join(", "),
                    entries: tools.iter().map(|tool| (*tool).to_owned()).collect(),
                }])
            }),
        }],
        licence: None,
    })
}

/// The uninstall confirmation's buttons and detail.
pub(crate) const KEEP_BOTH: &str = "Keep both";
pub(crate) const REMOVE_FROM_CLAUDE: &str = "Remove from Claude Code";
/// What the removal prompt says happens: Kitling gives the `count` plugins that moved whole to
/// Claude Code now, and Claude Code removes its own copy of each; the `partial` ones stay.
pub(crate) fn uninstall_detail(count: usize, partial: usize) -> String {
    let whole = if count == 1 {
        "Kitling now gives it to Claude Code. Claude Code removes its own copy."
    } else {
        "Kitling now gives them to Claude Code. Claude Code removes its own copies."
    };
    match partial {
        0 => whole.to_owned(),
        1 => format!("{whole} 1 plugin moved only in part and stays in Claude Code."),
        many => format!("{whole} {many} plugins moved only in part and stay in Claude Code."),
    }
}

/// "Remove release-tools from Claude Code?" or "Remove 3 plugins from Claude Code?".
pub(crate) fn uninstall_title(names: &[String]) -> String {
    match names {
        [one] => format!("Remove {} from Claude Code?", visible_text(one)),
        many => format!("Remove {} plugins from Claude Code?", many.len()),
    }
}

/// "Removed 1 plugin from Claude Code" or "Removed 3 plugins from Claude Code".
pub(crate) fn removed_message(count: usize) -> String {
    if count == 1 {
        "Removed 1 plugin from Claude Code".to_owned()
    } else {
        format!("Removed {count} plugins from Claude Code")
    }
}

/// Runs Claude Code's uninstall for each `(name, id)`, stopping at the first failure, which
/// names the plugin, why, and the command to run instead. An inert or sandboxed `setup` runs
/// nothing and reports every plugin removed.
fn uninstall_from_claude(
    ids: &[(String, String)],
    setup: &dyn AgentSetup,
) -> Result<usize, String> {
    for (index, (name, id)) in ids.iter().enumerate() {
        if let Err(error) = setup.uninstall_claude_plugin(id) {
            tracing::warn!(%error, "could not uninstall a plugin from Claude Code");
            let command = if runtime::harness_cli::plain_plugin_id(id) {
                format!(" Run: claude plugin uninstall {id}")
            } else {
                String::new()
            };
            let done = if index == 0 {
                String::new()
            } else {
                format!("{}. ", removed_message(index))
            };
            return Err(format!(
                "{done}Couldn't remove {} from Claude Code: {error}.{command}",
                visible_text(name)
            ));
        }
    }
    Ok(ids.len())
}

/// What Your team's plugins says when the repository's settings enable none.
pub(crate) const NO_TEAM_PLUGINS: &str =
    "This repository's Claude Code settings enable no plugins from a marketplace it names.";

/// One offer per team plugin some other active agent lacks, unless the Library already follows
/// it: the same rule as a harness's own plugins, with Claude Code as the one that has it.
fn team_offers(
    team: &[engine::marketplace::TeamPlugin],
    active: &[HarnessId],
    followed: &[engine::upstream::UpstreamSourceStatus],
) -> Vec<PluginOffer> {
    let installed = team
        .iter()
        .map(|plugin| engine::plugin_provision::InstalledPlugin {
            plugin: plugin.plugin.clone(),
            repository: plugin.repository.clone(),
            harnesses: vec![HarnessId::ClaudeCode],
            members: 0,
            // A team plugin is the repository's: nothing offers to uninstall it.
            ids: Vec::new(),
            claude_folder: None,
        })
        .collect::<Vec<_>>();
    crate::routes::discover::discover_presenters::plugin_offers(&installed, active, followed)
}

#[cfg(test)]
mod tests {
    use super::{
        InstallEnd, PluginQueue, SummaryPlace, removed_message, uninstall_detail, uninstall_title,
    };
    use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer};
    use crate::routes::library::install_questions_view::ReviewSheet;

    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use domain::harness::HarnessId;

    #[test]
    fn a_team_plugin_is_offered_to_the_other_active_agents() {
        let team = [engine::marketplace::TeamPlugin {
            plugin: "review-kit".to_owned(),
            repository: "github.com/acme/agent-plugins".to_owned(),
        }];
        let active = [
            domain::harness::HarnessId::ClaudeCode,
            domain::harness::HarnessId::Codex,
            domain::harness::HarnessId::Cursor,
        ];
        let offers = super::team_offers(&team, &active, &[]);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].plugin, "review-kit");
        assert_eq!(
            offers[0].missing,
            [
                domain::harness::HarnessId::Codex,
                domain::harness::HarnessId::Cursor
            ]
        );
        assert!(
            super::team_offers(&team, &[domain::harness::HarnessId::ClaudeCode], &[]).is_empty(),
            "nothing to offer when Claude Code is the only agent"
        );
    }

    fn offer(plugin: &str) -> PluginOffer {
        PluginOffer {
            ids: Vec::new(),
            plugin: plugin.into(),
            repository: "kitling.invalid/acme/plugins".into(),
            has: vec![HarnessId::ClaudeCode],
            missing: vec![HarnessId::Codex],
            installed_copy: None,
        }
    }

    fn claude_offer(plugin: &str) -> PluginOffer {
        PluginOffer {
            ids: vec![(HarnessId::ClaudeCode, format!("{plugin}@acme"))],
            ..offer(plugin)
        }
    }

    fn installed(whole: bool) -> InstallEnd {
        InstallEnd::Installed {
            whole,
            items: 1,
            replaced: Vec::new(),
        }
    }

    /// Only a plugin Claude Code installed that installed whole, and is the one the queue
    /// opened, is offered for removal from Claude Code; a team plugin (no id) never is. Every
    /// plugin's end is recorded for the one summary: a failed install and an unread marketplace
    /// each with its reason, a closed dialog as neither.
    #[test]
    fn only_whole_claude_code_installs_are_offered_for_removal() {
        let mut queue = PluginQueue::new(
            vec![
                claude_offer("whole"),
                claude_offer("with-hooks"),
                offer("team"),
                claude_offer("skipped"),
                claude_offer("changed"),
                claude_offer("unread"),
                claude_offer("renamed"),
            ],
            true,
            SummaryPlace::InPlace,
            Vec::new(),
        );
        let next = |queue: &mut PluginQueue| {
            let (_, read) = queue
                .begin_read()
                .unwrap_or_else(|| panic!("a plugin waits"));
            assert!(queue.is_turn(&read));
        };
        next(&mut queue);
        queue.ended("whole", installed(true));
        next(&mut queue);
        queue.ended("with-hooks", installed(false));
        next(&mut queue);
        queue.ended("team", installed(true));
        next(&mut queue);
        queue.ended("skipped", InstallEnd::Cancelled);
        next(&mut queue);
        let changed = "A copy of review in Claude Code changed while moving. Nothing installed.";
        queue.ended("changed", InstallEnd::Failed(changed.to_owned()));
        next(&mut queue);
        queue.read_failed(super::COULDNT_READ_MARKETPLACE);
        next(&mut queue);
        // Another plugin than the one opened installed: it is never offered for removal.
        queue.ended("another-name", installed(true));
        assert!(queue.begin_read().is_none(), "every plugin was read");
        assert_eq!(
            queue
                .moved
                .iter()
                .map(|offer| offer.plugin.as_str())
                .collect::<Vec<_>>(),
            ["whole"]
        );
        let summary = queue.summary();
        assert_eq!(summary.line(), "Moved 4 of 7 (1 in part) · 2 couldn't move");
        assert_eq!(
            summary.failure_lines(),
            [
                format!("changed: {changed}"),
                format!("unread: {}", super::COULDNT_READ_MARKETPLACE),
            ]
        );
    }

    /// Try again brings over only the failed plugins, but its summary keeps the earlier
    /// queue's ends: what moved and what the person kept count against the first total.
    #[test]
    fn a_retry_keeps_earlier_successes_in_its_summary() {
        let mut queue = PluginQueue::new(
            vec![
                claude_offer("moved"),
                claude_offer("kept"),
                claude_offer("failed"),
            ],
            true,
            SummaryPlace::InPlace,
            Vec::new(),
        );
        for (plugin, end) in [
            ("moved", installed(true)),
            ("kept", InstallEnd::KeptYours),
            (
                "failed",
                InstallEnd::Failed("Couldn't find this plugin".to_owned()),
            ),
        ] {
            assert!(queue.begin_read().is_some());
            queue.ended(plugin, end);
        }
        let first = queue.summary();
        assert_eq!(
            first.line(),
            "Moved 1 of 3 · 1 kept yours · 1 couldn't move"
        );

        let mut retry = PluginQueue::retrying(&first, SummaryPlace::InPlace, Vec::new());
        let (offer, _) = retry
            .begin_read()
            .unwrap_or_else(|| panic!("the failed plugin waits"));
        assert_eq!(offer.name(), "failed");
        retry.ended("failed", installed(false));
        assert!(retry.begin_read().is_none(), "only the failed one is tried");
        let summary = retry.summary();
        assert_eq!(summary.line(), "Moved 2 of 3 (1 in part) · 1 kept yours");
        assert_eq!(
            summary.moved_lines(),
            ["moved: Moved", "failed: Moved in part"]
        );
    }

    /// The removal prompt names the plugins that moved whole and says why the ones that moved
    /// only in part stay in Claude Code.
    #[test]
    fn the_removal_prompt_explains_partial_moves() {
        assert_eq!(
            uninstall_detail(2, 0),
            "Kitling now gives them to Claude Code. Claude Code removes its own copies."
        );
        assert_eq!(
            uninstall_detail(1, 3),
            "Kitling now gives it to Claude Code. Claude Code removes its own copy. \
             3 plugins moved only in part and stay in Claude Code."
        );
        assert_eq!(
            uninstall_detail(2, 1),
            "Kitling now gives them to Claude Code. Claude Code removes its own copies. \
             1 plugin moved only in part and stays in Claude Code."
        );
    }

    #[test]
    fn the_removal_prompt_names_one_plugin_or_counts_them() {
        assert_eq!(
            uninstall_title(&["release-tools".to_owned()]),
            "Remove release-tools from Claude Code?"
        );
        assert_eq!(
            uninstall_title(&["a".to_owned(), "b".to_owned()]),
            "Remove 2 plugins from Claude Code?"
        );
        assert_eq!(removed_message(1), "Removed 1 plugin from Claude Code");
        assert!(uninstall_detail(1, 0).contains("gives it to"));
        assert!(uninstall_detail(2, 0).contains("gives them to"));
        assert_eq!(removed_message(2), "Removed 2 plugins from Claude Code");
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
                    true,
                    SummaryPlace::InPlace,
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
        let failed = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .summary()
                .map(|summary| {
                    summary
                        .failed
                        .iter()
                        .map(|failure| (failure.offer.plugin.clone(), failure.line.clone()))
                        .collect::<Vec<_>>()
                })
        });
        let needs_git = crate::routes::library::install_sheet_presenters::NEEDS_GIT;
        assert_eq!(
            failed,
            Some(
                [
                    ("tool-0", needs_git),
                    ("tool-1", needs_git),
                    ("gone", super::NO_LONGER_LISTED),
                    ("elsewhere", PLUGIN_UNAVAILABLE),
                ]
                .map(|(plugin, line)| (plugin.to_owned(), line.to_owned()))
                .to_vec()
            )
        );
    }

    /// Move opens the review sheet at once, saying how the reading goes with Add busy; Cancel
    /// there stops the queue: the read in flight answers nothing, nothing is added or said,
    /// and the Move into Kitling row is no longer busy.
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
                library.start_plugin_queue(
                    vec![offer("one"), offer("two")],
                    true,
                    SummaryPlace::Sheet,
                    window,
                    cx,
                );
            });
        });
        // Before the read answers: the sheet is open, reading the first plugin.
        assert_eq!(dialog_layers(cx), 1, "the review sheet opened at once");
        assert_eq!(
            label(cx, "review-sheet-reading").as_deref(),
            Some("Reading 1 of 2 plugins…")
        );
        assert_eq!(
            view.read_with(cx, |view, cx| view
                .library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .progress()
                .map(str::to_owned)),
            Some("Reading 2 plugins…".to_owned()),
            "Settings' row says it too"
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
        view.read_with(cx, |view, cx| {
            let library = view.library.read(cx);
            assert!(library.plugin_queue.is_none(), "the queue stopped");
            let plugins = library.harness_plugins().read(cx);
            assert_eq!(plugins.progress(), None, "the row is no longer busy");
            assert!(plugins.summary().is_none(), "no summary");
        });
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
        queue_from(
            &view,
            previews,
            vec![offer("review-kit")],
            SummaryPlace::InPlace,
            true,
            cx,
        );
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
                library.start_plugin_queue(
                    vec![offer("one"), offer("two")],
                    true,
                    SummaryPlace::Sheet,
                    window,
                    cx,
                );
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

    /// Starts a queue of `offers` said at `place` whose first plugin, release-tools, reads as
    /// `library`'s own preview; the rest read as a queue does.
    fn queue_with_release_tools(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        library: &TempLibrary,
        offers: Vec<PluginOffer>,
        place: SummaryPlace,
        cx: &mut gpui::VisualTestContext,
    ) {
        let preview = super::super::one_click::tests::plugin_preview(library, "release-tools");
        queue_with(view, vec![preview], offers, place, cx);
    }

    /// Starts a queue of `offers` said at `place` whose first plugins read as `previews`, in
    /// order (the sandbox has no git); the rest read as a queue does.
    fn queue_with(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        previews: Vec<runtime::sources::GitPreview>,
        offers: Vec<PluginOffer>,
        place: SummaryPlace,
        cx: &mut gpui::VisualTestContext,
    ) {
        queue_from(view, previews, offers, place, false, cx);
    }

    /// [`queue_with`], whose review sheet opens as the queue starts when `opens_sheet`, as the
    /// picker's does.
    fn queue_from(
        view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
        previews: Vec<runtime::sources::GitPreview>,
        offers: Vec<PluginOffer>,
        place: SummaryPlace,
        opens_sheet: bool,
        cx: &mut gpui::VisualTestContext,
    ) {
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                let mut queue = PluginQueue {
                    opens_sheet,
                    ..PluginQueue::new(offers, true, place, Vec::new())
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

    /// Move into Kitling asks about a plugin's permission once, in the dialog adding opens, and
    /// waits for it; Return adds with Allow off, so the field is declined rather than left
    /// waiting on the skill. Once the queue ends it says so once, in place, with no
    /// notification, and the plugins that moved whole are offered for removal from Claude Code.
    #[gpui::test]
    fn the_queue_asks_once_then_offers_the_uninstall(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        queue_with_release_tools(
            &view,
            &library,
            vec![claude_offer("release-tools")],
            SummaryPlace::InPlace,
            cx,
        );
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
        assert_eq!(notices(cx), 0, "a queue's install says nothing on its own");
        assert_eq!(
            view.read_with(cx, |view, cx| view
                .library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .summary()
                .map(super::QueueSummary::line)),
            Some("Moved 1 plugin".to_owned()),
            "the queue says how it went in place"
        );
        assert!(
            cx.has_pending_prompt(),
            "the plugin moved whole, so Claude Code may let it go"
        );
        cx.simulate_prompt_answer(super::KEEP_BOTH);
        settle_library(cx);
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
            vec![claude_offer("release-tools"), claude_offer("missing")],
            SummaryPlace::Sheet,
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
        assert!(cx.has_pending_prompt(), "release-tools moved whole");
        cx.simulate_prompt_answer(super::KEEP_BOTH);
        settle_library(cx);
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Moved 1 of 2 · 1 couldn't move")
        );
        assert_eq!(
            label(cx, ("queue-summary-failure", 0usize)).as_deref(),
            Some("missing: Couldn't find this plugin")
        );
        click(cx, "queue-summary-retry");
        // Only the failed plugin is tried again; it fails again at once, and the summary still
        // counts the one that moved before.
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Moved 1 of 2 · 1 couldn't move")
        );
        assert_eq!(
            label(cx, ("queue-summary-moved-plugin", 0usize)).as_deref(),
            Some("release-tools: Moved")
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
    /// another `review`, answered Replace) and a plugin whose marketplace can't be read,
    /// said at `place`. Returns the person's `review`.
    fn queue_replacing_mine<'a>(
        library: &TempLibrary,
        place: SummaryPlace,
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
        queue_with(
            &view,
            vec![preview],
            vec![offer("review-kit"), offer("missing")],
            place,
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
    /// notes-kit, each bringing another of one of them, said in place.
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
        queue_with(
            &view,
            previews,
            vec![offer("review-kit"), offer("notes-kit")],
            SummaryPlace::InPlace,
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
    /// either installs; Add installs both with their answers, and the summary offers Undo
    /// replace for everything the batch replaced.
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
        let summary = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .summary()
                .cloned()
        });
        let summary = summary.unwrap_or_else(|| panic!("the queue says how it went"));
        assert_eq!(
            summary.line(),
            "Moved 2 plugins · review and notes replaced"
        );
        assert_eq!(summary.replaced.len(), 2, "Undo replace puts both back");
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
        queue_with(
            &view,
            previews,
            vec![offer("review-kit"), offer("review-tools")],
            SummaryPlace::InPlace,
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
        let summary = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .summary()
                .map(super::QueueSummary::line)
        });
        assert_eq!(summary.as_deref(), Some("Moved 1 of 2 · 1 kept yours"));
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
        let moved = view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .harness_plugins()
                .read(cx)
                .summary()
                .map(|summary| summary.moved.len())
        });
        assert_eq!(moved, Some(0));
        assert_eq!(notices(cx), 0);
    }

    /// The verify scenario's sample move opens its one review: the plugins that ask get a
    /// section, the skill two of them bring is asked once, and the rest are one line.
    #[gpui::test]
    fn the_sample_move_opens_one_review(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.show_batched_review(window, cx));
        });
        settle_library(cx);
        assert!(asking(&view, cx), "the one review is open");
        assert_eq!(
            label(cx, ("install-questions-shared", 0usize)).as_deref(),
            Some("lint")
        );
        assert_eq!(
            label(cx, "install-questions-quiet-line").as_deref(),
            Some("4 more plugins ask nothing")
        );
        click(cx, "install-questions-cancel");
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).plugin_queue.is_none()),
            "Cancel ends the move"
        );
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

    /// A queue whose Replace replaced the person's own keeps it for Undo replace, said in
    /// place: Undo replace (Setup's Move into Kitling row runs it) puts their version back and
    /// pauses its updates.
    #[gpui::test]
    fn a_queue_said_in_place_keeps_what_replace_replaced_for_undo(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (mine, view, cx) = queue_replacing_mine(&library, SummaryPlace::InPlace, cx);
        let plugins = view.read_with(cx, |view, cx| {
            view.library.read(cx).harness_plugins().clone()
        });
        let replaced = plugins.read_with(cx, |plugins, _| {
            plugins.summary().map_or_default(|summary| {
                summary
                    .replaced
                    .iter()
                    .map(|skill| skill.resource_id.clone())
                    .collect::<Vec<_>>()
            })
        });
        assert_eq!(replaced, std::slice::from_ref(&mine));
        assert_eq!(
            plugins.read_with(cx, |plugins, _| plugins
                .summary()
                .map(super::QueueSummary::line)),
            Some("Moved 1 of 2 · 1 couldn't move · review replaced".to_owned())
        );

        view.update_in(cx, |view, window, cx| {
            view.library
                .update(cx, |library, cx| library.undo_queue_replace(window, cx));
        });
        settle_library(cx);
        assert_eq!(
            plugins.read_with(cx, |plugins, _| plugins.undo()),
            super::UndoReplace::Done
        );
        assert_mine_is_back(&library, &mine, &view, cx);
    }

    /// A queue whose summary opens in a sheet offers Undo replace in its footer, which puts the
    /// person's version back, pauses its updates, and says so where the button was.
    #[gpui::test]
    fn the_summary_sheet_offers_undo_replace(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (mine, view, cx) = queue_replacing_mine(&library, SummaryPlace::Sheet, cx);
        assert_eq!(
            label(cx, "queue-summary-line").as_deref(),
            Some("Moved 1 of 2 · 1 couldn't move · review replaced")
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
