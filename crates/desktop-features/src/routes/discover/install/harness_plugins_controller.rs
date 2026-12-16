//! Reading what Kitling did with the harnesses' plugins, a Project's team plugins in the
//! picker, and the queue that brings each chosen plugin over.
//!
//! The queue works in three steps: it reads every chosen plugin (its marketplace, then its
//! files), asks once about all of them in one sheet, then installs each with its answers. A
//! plugin that could not be read, or whose install fails (the Library changed under an answer
//! since the read, say), ends in the queue's one summary; nothing is asked twice. Setup's
//! chosen plugins of a marketplace go through the same queue.

use super::install_controller::InstallFlow;
use super::one_click_install::{InstallEnd, ReadInstall, Replaced, UndoReplace, UnreadPlugin};
use crate::routes::discover::discover_presenters::{PLUGIN_UNAVAILABLE, PluginOffer, team_offers};
use crate::routes::discover::install::harness_plugins::{
    ADD_PLUGINS_TITLE, HarnessPlugins, PluginPicker, PluginPickerFooter, PluginPickerView,
    QueueAdded, QueueFailure, QueueSummary, QueueSummaryFooter, QueueSummaryView, reading_progress,
};
use crate::routes::discover::install::install_questions_presenters::plugins_title;
use crate::routes::discover::install::install_questions_view::{
    CancelAction, ReviewSheet, ReviewSheetFooter,
};
use crate::routes::discover::sources::git_sheet_preview::PluginRef;
use crate::routes::discover::sources::setup_sources_controller::SetupInstallDone;
use crate::routes::query_observation::observe;
use crate::shell::sheet_dialogs::open_sheet_dialog;
use desktop_app::library_queries::{HarnessPluginsRead, LibraryQueryKey};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::sources::GitService;
use engine::one_click::InstallChoices;
use gpui::{AppContext as _, Context, Entity, Focusable as _, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone)]
pub(crate) enum QueuePlugin {
    Offered(PluginOffer),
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

#[derive(Clone)]
struct QueueTurn(Arc<AtomicBool>);

enum QueueStep {
    Waiting,
    Reading(QueueTurn),
    Reviewing(QueueTurn),
    Installing(QueueTurn),
}

enum QueueReport {
    Summary,
    Setup(SetupInstallDone),
}

pub(crate) struct PluginQueue {
    waiting: VecDeque<QueuePlugin>,
    step: QueueStep,
    total: usize,
    report: QueueReport,
    read: Vec<(QueuePlugin, ReadInstall)>,
    answered: VecDeque<(QueuePlugin, ReadInstall, InstallChoices)>,
    installing: usize,
    ends: Vec<(QueuePlugin, InstallEnd)>,
    current: Option<QueuePlugin>,
    carried: Vec<Replaced>,
    earlier: QueueSummary,
    marketplaces: HashMap<String, Option<Arc<runtime::sources::Marketplace>>>,
    /// Whether the review sheet opens as the queue starts, saying how the reading goes, rather
    /// than once every plugin is read (the picker's queue does).
    opens_sheet: bool,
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

    fn is_turn(&self, turn: &QueueTurn) -> bool {
        match &self.step {
            QueueStep::Reading(current)
            | QueueStep::Reviewing(current)
            | QueueStep::Installing(current) => Arc::ptr_eq(&current.0, &turn.0),
            QueueStep::Waiting => false,
        }
    }

    fn read_done(&mut self, install: ReadInstall) {
        self.step = QueueStep::Waiting;
        if let Some(current) = self.current.take() {
            self.read.push((current, install));
        }
    }

    pub(crate) fn ended(&mut self, end: InstallEnd) {
        self.step = QueueStep::Waiting;
        if let Some(current) = self.current.take() {
            self.ends.push((current, end));
        }
    }

    fn read_failed(&mut self, line: &str) {
        self.ended(InstallEnd::Failed(line.to_owned()));
    }

    fn reading(&self) -> String {
        reading_progress((self.total - self.waiting.len()).max(1), self.total)
    }

    fn title(&self) -> String {
        let first = self.current.iter().chain(&self.waiting).next();
        plugins_title(self.total, first.map(QueuePlugin::name).as_deref())
    }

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

    fn end(self) {
        match self.step {
            QueueStep::Reading(turn) | QueueStep::Reviewing(turn) | QueueStep::Installing(turn) => {
                turn.0.store(true, Ordering::Relaxed);
            }
            QueueStep::Waiting => {}
        }
    }
}

impl InstallFlow {
    pub(crate) const fn harness_plugins(&self) -> &Entity<HarnessPlugins> {
        &self.harness_plugins
    }

    pub(crate) fn settings_opened(&self, cx: &mut Context<Self>) {
        let (Some(library), Some(supervisor)) = (
            self.link.library_id(cx),
            cx.try_global::<ApplicationSupervisor>(),
        ) else {
            return;
        };
        supervisor.handle().read_harness_plugins_again(&library, cx);
        self.show_harness_plugins(cx);
    }

    pub(crate) fn show_harness_plugins(&self, cx: &mut Context<Self>) {
        let Some((library, snapshot)) = self
            .link
            .query_snapshot::<HarnessPluginsRead>(&LibraryQueryKey::HarnessPlugins, cx)
        else {
            return;
        };
        let observed = observe(snapshot);
        if observed.needs_read() {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .request_harness_plugins(&library, cx);
        }
        if let Some(error) = observed.error() {
            tracing::warn!(%error, "could not read the harnesses' plugins");
        }
        if let Some(read) = observed.into_data() {
            self.harness_plugins
                .update(cx, |plugins, cx| plugins.receive(read, cx));
        }
    }

    /// Scans the selected trusted Project's committed plugin settings (`.claude/settings.json`
    /// and `.codex/config.toml`) in the background so the Project page can surface unfollowed
    /// plugins in a banner without a dead-end menu item.
    pub(crate) fn refresh_project_team_plugins(&mut self, cx: &mut Context<Self>) {
        let Some((project_id, _, project_path)) = self.selected_trusted_project(cx) else {
            let changed = !self.team_plugins.is_empty() || self.team_plugins_for.is_some();
            self.team_plugins_for = None;
            self.team_plugins.clear();
            self.team_plugins_task = None;
            if changed {
                cx.notify();
            }
            return;
        };
        let key = (project_id, project_path.clone());
        if self.team_plugins_for.as_ref() == Some(&key) {
            return;
        }
        self.team_plugins_for = Some(key.clone());
        self.team_plugins.clear();
        let read = cx.background_executor().spawn(async move {
            runtime::marketplace_follows::team_plugins(std::path::Path::new(&project_path))
        });
        self.team_plugins_task = Some(cx.spawn(async move |this, cx| {
            let team = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.team_plugins_for.as_ref() != Some(&key) {
                    return;
                }
                if this.team_plugins != team {
                    this.team_plugins = team;
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn reset_project_team_plugins(&mut self) {
        self.team_plugins_for = None;
        self.team_plugins.clear();
        self.dismissed_team_plugin_projects.clear();
        self.team_plugins_task = None;
    }

    /// Unfollowed team plugins declared in `project_id`'s committed settings, or empty when
    /// none apply or the user dismissed the banner for this Project.
    pub(crate) fn project_team_plugin_offers(
        &self,
        project_id: &str,
        cx: &gpui::App,
    ) -> Vec<PluginOffer> {
        if self.dismissed_team_plugin_projects.contains(project_id) {
            return Vec::new();
        }
        if self
            .team_plugins_for
            .as_ref()
            .is_none_or(|(id, _)| id != project_id)
            || self.team_plugins.is_empty()
        {
            return Vec::new();
        }
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return Vec::new();
        };
        let active = supervisor.active_harnesses(cx);
        let followed = self.sources.read(cx).statuses();
        team_offers(&self.team_plugins, &active, followed)
    }

    pub(crate) fn dismiss_team_plugins(&mut self, cx: &mut Context<Self>) {
        let Some((project_id, _, _)) = self.selected_trusted_project(cx) else {
            return;
        };
        if self.dismissed_team_plugin_projects.insert(project_id) {
            cx.notify();
        }
    }

    /// Opens the plugin picker for the selected trusted Project's unfollowed team plugins.
    /// Uses the cached background scan when already read; does nothing when no offers exist.
    pub(crate) fn offer_team_plugins(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((project_id, project_name, project_path)) = self.selected_trusted_project(cx)
        else {
            return;
        };
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        let active = supervisor.active_harnesses(cx);
        if self.team_plugins_for.as_ref() == Some(&(project_id, project_path.clone())) {
            let followed = self.sources.read(cx).statuses();
            let offers = team_offers(&self.team_plugins, &active, followed);
            if !offers.is_empty()
                && !self.link.sheet_open(cx)
                && !window.has_active_dialog(cx)
                && window.attached_sheet(cx).is_none()
            {
                self.show_plugin_picker(offers, Some(project_name), window, cx);
            }
            return;
        }
        let read = cx.background_executor().spawn(async move {
            runtime::marketplace_follows::team_plugins(std::path::Path::new(&project_path))
        });
        cx.spawn_in(window, async move |this, cx| {
            let team = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let followed = this.sources.read(cx).statuses();
                let offers = team_offers(&team, &active, followed);
                if offers.is_empty() {
                    return;
                }
                if !this.link.sheet_open(cx)
                    && !window.has_active_dialog(cx)
                    && window.attached_sheet(cx).is_none()
                {
                    this.show_plugin_picker(offers, Some(project_name), window, cx);
                }
            });
        })
        .detach();
    }

    fn selected_trusted_project(&self, cx: &gpui::App) -> Option<(String, String, String)> {
        let route = self.library_route.read(cx).model();
        let summary = crate::shell::project_menu::selected_project_summary(
            &route.workspace_selection,
            route.library_status_read_model.as_deref(),
        )?;
        summary.trusted.then(|| {
            (
                summary.id.clone(),
                summary.name.clone(),
                summary.path.clone(),
            )
        })
    }

    fn show_plugin_picker(
        &self,
        offers: Vec<PluginOffer>,
        project_name: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let picker = cx.new(|_| PluginPicker::new(offers, project_name));
        let controller = cx.entity().downgrade();
        let body = cx.new(|cx| PluginPickerView::new(picker.clone(), cx));
        let footer = cx.new(|cx| PluginPickerFooter::new(picker.clone(), controller.clone(), cx));
        let focus = body.read(cx).focus_handle(cx);
        let titled = picker.clone();
        let _ = open_sheet_dialog(
            self.link.sheet_dialogs(),
            crate::shell::sheet_dialogs::Sheet::PluginPicker,
            move |cx| titled.read(cx).title().into(),
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(body)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    .on_ok(move |window, cx| {
                        let _ = crate::shell::native_sheet::with_host_window(
                            window,
                            cx,
                            |window, cx| {
                                PluginPickerView::add(&picker, &controller, window, cx);
                            },
                        );
                        false
                    });
                (spec, ())
            },
        );
    }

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

    fn open_review_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(queue) = self.plugin_queue.as_ref().filter(|queue| queue.opens_sheet) else {
            return;
        };
        if self.link.sheet_open(cx)
            || window.has_active_dialog(cx)
            || window.attached_sheet(cx).is_some()
        {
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
        let focus = sheet.read(cx).focus_handle(cx);
        // A queue whose sheet cannot open still runs; it just shows nowhere.
        let shown = sheet.clone();
        let opened = open_sheet_dialog(
            self.link.sheet_dialogs(),
            crate::shell::sheet_dialogs::Sheet::InstallQuestions,
            move |cx| titled.read(cx).title(),
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(shown)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    // Return adds once the questions show; nothing while the plugins are read.
                    .on_ok(move |window, cx| {
                        ReviewSheet::add(&add, window, cx);
                        false
                    })
                    .on_cancel(move |window, cx| {
                        ReviewSheet::cancel(&cancel, window, cx);
                        false
                    });
                (spec, ())
            },
        );
        if opened.is_ok()
            && let Some(queue) = self.plugin_queue.as_mut()
        {
            queue.sheet = Some(sheet);
        }
    }

    fn cancel_plugin_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.link
            .close_sheet(crate::shell::sheet_dialogs::Sheet::InstallQuestions, cx);
        if let Some(queue) = self.plugin_queue.take() {
            queue.end();
        }
        self.link.collect_git_cache(cx);
        if let Some(next) = self.later_plugin_queues.pop_front() {
            self.begin_plugin_queue(next, window, cx);
        }
    }

    pub(crate) fn end_plugin_queue(&mut self) {
        if let Some(queue) = self.plugin_queue.take() {
            queue.end();
        }
        self.later_plugin_queues.clear();
    }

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
                        this.link.collect_git_cache(cx);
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

    fn finish_plugin_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut queue) = self.plugin_queue.take() else {
            return;
        };
        // No plugin could be read: the review sheet gives way to how the queue went.
        if queue.sheet.take().is_some() {
            self.link
                .close_sheet(crate::shell::sheet_dialogs::Sheet::InstallQuestions, cx);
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
        let started = self.link.session().read(cx).begin_operation();
        let read =
            crate::routes::discover::sources::sources_controller::DiscoverFlow::read_marketplace(
                git,
                source,
                crate::routes::discover::sources::discover_controller::DISCOVERED_FETCH,
                Arc::clone(&turn.0),
                cx,
            );
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Only the read the queue waits on answers: a switch ended its queue, and a
                // queue started since is another.
                if !this.link.session().read(cx).same_library(started) {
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

    fn read_offered_plugin(
        &mut self,
        read: Option<Arc<runtime::sources::Marketplace>>,
        plugin: domain::upstream::UpstreamName,
        turn: QueueTurn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(marketplace) = read else {
            self.link.collect_git_cache(cx);
            self.plugin_failed(COULDNT_READ_MARKETPLACE, window, cx);
            return;
        };
        let Some(flags) = marketplace
            .catalog
            .plugin(&plugin)
            .map(|entry| entry.flags.clone())
        else {
            self.link.collect_git_cache(cx);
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
            crate::shell::native_sheet::push_host_notification(window, notification, cx);
        }
    }

    fn show_queue_summary(&self, summary: QueueSummary, window: &Window, cx: &mut Context<Self>) {
        let controller = cx.entity().downgrade();
        let body = cx.new(|cx| QueueSummaryView::new(summary.clone(), cx));
        let footer = cx.new(|_| QueueSummaryFooter::new(summary, controller.clone()));
        let focus = body.read(cx).focus_handle(cx);
        let _ = open_sheet_dialog(
            self.link.sheet_dialogs(),
            crate::shell::sheet_dialogs::Sheet::QueueSummary,
            move |_| ADD_PLUGINS_TITLE.into(),
            window,
            cx,
            move |spec, _, _| {
                let spec = spec
                    .body_view(body)
                    .footer_view(footer)
                    .initial_focus(move |_, _| Some(focus.clone()))
                    .on_ok(move |_, cx| {
                        let _ = controller.update(cx, |this, cx| {
                            this.link
                                .close_sheet(crate::shell::sheet_dialogs::Sheet::QueueSummary, cx);
                        });
                        false
                    });
                (spec, ())
            },
        );
    }
}

const COULDNT_READ_MARKETPLACE: &str = "Couldn't read its marketplace";
const NO_LONGER_LISTED: &str = "Its marketplace no longer lists it";

fn queue_install_ended(turn: QueueTurn) -> super::one_click_install::Ended {
    super::one_click_install::Ended::inline(move |this, end, window, cx| {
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

fn queue_plugin_read(turn: QueueTurn) -> super::one_click_install::PluginRead {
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

#[cfg(test)]
#[path = "harness_plugins_controller_tests.rs"]
mod tests;
