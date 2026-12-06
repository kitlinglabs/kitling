//! The window's Library session as its own GPUI entity: the supervisor subscription and the
//! mailbox task that drains it, opening and watching the Library, resource paging, debounced
//! refresh, folder picking, project adding, Setup's source checks and automatic adoption, and the
//! sync status copy derived from them.
//!
//! Views that render the session's state observe it; every state change here that a view
//! renders notifies this entity. Entities that follow the subscription itself (the Prompts and
//! Contexts views, the Resources route) subscribe to [`LibrarySessionEvent`].

use crate::busy_backoff::BusyRetry;
use crate::debounce::QuietWindow;

pub(crate) const AUTO_ADOPTION_QUIET: std::time::Duration = std::time::Duration::from_millis(1500);
pub(crate) const AUTO_ADOPTION_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(30);
use crate::features::library_unavailable::UnavailableScreen;
use crate::routes::discover::discover_picks::DiscoverPicks;
use crate::routes::library::add_from_git::AddFromGitSheet;
use crate::routes::library::add_from_git_view::AddFromGitView;
use crate::routes::library::harness_plugins::HarnessPlugins;
use crate::routes::library::install_sheet::InstallSheet;
use crate::routes::library::library_changes::LibraryChanges;
use crate::routes::library::library_requests::LibraryRequests;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::project_trust::ProjectTrustSheet;
use crate::routes::library::sheet_dialogs::{Sheet, SheetDialogs};
use crate::routes::library::source_folder::SourceFolderSheet;
use crate::routes::library::sources_state::SourcesState;
use crate::routes::search::global_search_route::{GlobalSearchRoute, GlobalSearchRouteEvent};
use crate::routes::setup::setup_presenters::adoption_progress_label;
use crate::routes::setup::setup_route::SetupRoute;
use crate::shell::desktop_shell::MutationState;
use crate::shell::shell_state::ShellState;
use crate::{
    presenters::{library_watch_error_message, source_scan_last_checked_label},
    routes::library::library_route::RESOURCE_PAGE_SIZE,
};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::library_session::{
    DEBOUNCE_DELAY, LibraryErrorCause, LibraryOpen, LibrarySession, LibraryWatchStatus,
    LibraryWatchStatusError, MUTATION_RECHECK_DELAY, RefreshGate, ReloadAction, refresh_gate,
};
use desktop_app::library_status::{LibraryDataErrorKind, library_data_error_kind};
use desktop_app::library_watch::WatchMessage;
use desktop_app::setup::{SetupAdoptionProgress, SetupSession, SetupState};
use desktop_app::supervisor::{LibraryRequestHandle, LibrarySubscription};
use desktop_app::workspace_selection::WorkspaceSelection;
use engine::queries::ResourcePageRequest;
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Subscription, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::path::{Path, PathBuf};

#[path = "discover_controller.rs"]
mod discover;
#[path = "requests_controller.rs"]
pub(crate) mod requests;

pub(crate) const SHEET_WIDTH: f32 = 480.;

/// Opens `sheet` (design spec, Shared patterns): a dialog of [`SHEET_WIDTH`] with 28 of padding
/// around `body`, no close button, and the caller's Return and Escape handlers. Each handler
/// says whether the dialog may close. `dialogs` records the dialog, which closes by identity.
/// The `footer` holds the sheet's buttons and stays in view while the body scrolls, so a tall
/// sheet never puts its actions below the fold.
#[allow(clippy::too_many_arguments)] // The sheet, its record, and the dialog's parts.
pub(crate) fn open_sheet_dialog<V: gpui::Render>(
    dialogs: &Entity<SheetDialogs>,
    sheet: Sheet,
    window: &mut Window,
    cx: &mut App,
    body: Entity<V>,
    footer: gpui::AnyView,
    title: impl Fn(&App) -> gpui::SharedString + 'static,
    on_ok: impl Fn(&mut Window, &mut App) -> bool + 'static,
    on_cancel: impl Fn(&mut Window, &mut App) -> bool + 'static,
) {
    use gpui::{ParentElement as _, Styled as _, px};
    let on_ok = std::rc::Rc::new(on_ok);
    let on_cancel = std::rc::Rc::new(tracked_cancel(dialogs, on_cancel));
    let opened = on_cancel.clone();
    window.open_dialog(cx, move |dialog, _, cx| {
        let ok = on_ok.clone();
        let cancel = on_cancel.clone();
        let title = title(cx);
        dialog
            .title(title)
            .w(px(SHEET_WIDTH))
            .px(px(28.))
            .py(px(28.))
            .close_button(false)
            .overlay_closable(false)
            .child(body.clone())
            .footer(footer.clone())
            .on_ok(move |_, window, cx| ok(window, cx))
            .on_cancel(move |_, window, cx| cancel.call(window, cx))
    });
    track_dialog(dialogs, sheet, opened.dialog(), window, cx);
}

/// A sheet's Escape handler that closes the sheet's own dialog by identity when it lets it
/// close, never whichever dialog is on top.
pub(crate) struct TrackedCancel<C> {
    dialogs: Entity<SheetDialogs>,
    dialog: std::rc::Rc<std::cell::RefCell<Option<gpui::FocusHandle>>>,
    on_cancel: C,
}

impl<C: Fn(&mut Window, &mut App) -> bool> TrackedCancel<C> {
    pub(crate) const fn dialog(
        &self,
    ) -> &std::rc::Rc<std::cell::RefCell<Option<gpui::FocusHandle>>> {
        &self.dialog
    }

    /// Returns whether the dialog layer must still close the top dialog: only for a dialog that
    /// was never recorded.
    pub(crate) fn call(&self, window: &mut Window, cx: &mut App) -> bool {
        if !(self.on_cancel)(window, cx) {
            return false;
        }
        let Some(dialog) = self.dialog.borrow().clone() else {
            return true;
        };
        self.dialogs
            .update(cx, |dialogs, _| dialogs.forget(&dialog));
        window.close_dialog_by_focus(&dialog, cx);
        false
    }
}

pub(crate) fn tracked_cancel<C: Fn(&mut Window, &mut App) -> bool>(
    dialogs: &Entity<SheetDialogs>,
    on_cancel: C,
) -> TrackedCancel<C> {
    TrackedCancel {
        dialogs: dialogs.clone(),
        dialog: std::rc::Rc::default(),
        on_cancel,
    }
}

pub(crate) fn track_dialog(
    dialogs: &Entity<SheetDialogs>,
    sheet: Sheet,
    slot: &std::rc::Rc<std::cell::RefCell<Option<gpui::FocusHandle>>>,
    window: &Window,
    cx: &mut App,
) {
    if let Some(dialog) = window.focused(cx) {
        *slot.borrow_mut() = Some(dialog.clone());
        dialogs.update(cx, |dialogs, _| dialogs.opened(sheet, dialog));
    }
}
#[path = "change_watch.rs"]
mod change_watch;
#[path = "harness_plugins_controller.rs"]
mod harness_plugins_queue;
#[path = "install_controller.rs"]
mod installs;
#[path = "marketplace_follow_controller.rs"]
pub(crate) mod marketplace_follow;
#[path = "marketplace_publish_controller.rs"]
mod marketplace_publish;
#[path = "one_click_install.rs"]
pub(crate) mod one_click;
#[path = "library_controller.rs"]
mod opening;
#[path = "project_removal_controller.rs"]
mod project_removal;
#[path = "project_suggestions_controller.rs"]
mod project_suggestions;
#[path = "setup_sources_controller.rs"]
pub(crate) mod setup_sources;
#[path = "sources_controller.rs"]
mod sources;
#[path = "project_trust_controller.rs"]
mod trust;
#[path = "library_updates.rs"]
mod updates;

#[derive(Clone)]
pub(crate) enum LibrarySessionEvent {
    Detached,
    Attached(LibraryRequestHandle),
    Query(LibraryQueryKey),
    ResourcePageAccepted,
    ProjectAdded(WorkspaceSelection),
    StatusUpdated,
}

pub(crate) struct LibrarySessionController {
    seen_changes: Option<
        std::collections::HashMap<
            String,
            std::collections::BTreeSet<domain::library::ProjectChange>,
        >,
    >,
    #[cfg(test)]
    source_refreshes: std::cell::Cell<usize>,
    #[cfg(test)]
    adoption_batches: std::cell::Cell<usize>,
    session: LibrarySession,
    data_root: Option<PathBuf>,
    library_route: Entity<LibraryRoute>,
    global_search_route: Entity<GlobalSearchRoute>,
    setup_route: Entity<SetupRoute>,
    shell_state: Entity<ShellState>,
    mutation_state: Entity<MutationState>,
    requests: Entity<LibraryRequests>,
    changes: Entity<LibraryChanges>,
    project_trust: Entity<ProjectTrustSheet>,
    install_sheet: Entity<InstallSheet>,
    discover_picks: Entity<DiscoverPicks>,
    harness_plugins: Entity<HarnessPlugins>,
    plugin_queue: Option<harness_plugins_queue::PluginQueue>,
    later_plugin_queues: std::collections::VecDeque<harness_plugins_queue::PluginQueue>,
    sources: Entity<SourcesState>,
    add_from_git: Entity<AddFromGitSheet>,
    add_from_git_view: Option<Entity<AddFromGitView>>,
    source_folder: Entity<SourceFolderSheet>,
    sheet_dialogs: Entity<SheetDialogs>,
    share_sheet: Entity<crate::routes::library::share_sheet::ShareSheet>,
    publications: Entity<crate::routes::library::publications::Publications>,
    replace_dialog: Entity<crate::routes::library::publications::ReplaceDialog>,
    source_scan_wanted: bool,
    usage_history_read: bool,
    usage_history_reading: Vec<domain::harness::HarnessId>,
    resource_page_busy_retry: BusyRetry,
    sources_busy_retry: BusyRetry,
    auto_adoption: QuietWindow,
    project_suggestions_for: Option<Vec<PathBuf>>,
    project_suggestions_task: Option<gpui::Task<()>>,
    waiting_archive: Option<Subscription>,
    slow_open: bool,
    slow_open_task: Option<gpui::Task<()>>,
    retrying_screen: Option<UnavailableScreen>,
    in_use_attempts: u32,
    in_use_retry: Option<gpui::Task<()>>,
    change_watch: Option<change_watch::ChangeWatch>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LibrarySessionEvent> for LibrarySessionController {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NewChange {
    pub(crate) project_name: String,
    pub(crate) change: domain::library::ProjectChange,
}

impl LibrarySessionController {
    pub(crate) fn take_new_changes(&mut self, cx: &gpui::App) -> Vec<NewChange> {
        let Some(status) = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone()
        else {
            self.seen_changes = None;
            return Vec::new();
        };
        let current = status
            .projects
            .iter()
            .map(|project| {
                (
                    project.id.clone(),
                    project
                        .changes_to_commit
                        .iter()
                        .cloned()
                        .collect::<std::collections::BTreeSet<_>>(),
                )
            })
            .collect::<std::collections::HashMap<_, _>>();
        let Some(seen) = self.seen_changes.replace(current.clone()) else {
            return Vec::new();
        };
        status
            .projects
            .iter()
            .flat_map(|project| {
                let before = seen.get(&project.id);
                current
                    .get(&project.id)
                    .into_iter()
                    .flatten()
                    .filter(move |change| !before.is_some_and(|before| before.contains(*change)))
                    .map(move |change| NewChange {
                        project_name: project.name.clone(),
                        change: change.clone(),
                    })
            })
            .collect()
    }
}

impl LibrarySessionController {
    pub(crate) fn new(
        data_root: Option<PathBuf>,
        library_route: Entity<LibraryRoute>,
        global_search_route: Entity<GlobalSearchRoute>,
        setup_route: Entity<SetupRoute>,
        shell_state: Entity<ShellState>,
        mutation_state: Entity<MutationState>,
        cx: &mut Context<Self>,
    ) -> Self {
        // Global search asks the session for the pages that answer its query, and gives the
        // Library route's paging back once it closes.
        let global_search_subscription =
            cx.subscribe(&global_search_route, |this, _, event, cx| match event {
                GlobalSearchRouteEvent::QueryChanged => this.request_global_search_page(cx),
                GlobalSearchRouteEvent::Closed => this.request_library_resource_page(cx),
                GlobalSearchRouteEvent::OpenTarget(_)
                | GlobalSearchRouteEvent::SearchDiscover(_) => {}
            });
        let sources = cx.new(|_| SourcesState::default());
        let discover_picks = cx.new(|_| DiscoverPicks::default());
        // A search reads the Library's own marketplace catalogs from the git cache, once.
        // A marketplace shown reads whether it is followed and which plugins are new.
        let discover_subscription = cx.observe(&discover_picks, |this: &mut Self, _, cx| {
            this.read_followed_marketplaces(cx);
            this.read_marketplace_follow(cx);
        });
        let requests = cx.new(|_| LibraryRequests::default());
        let mut session = LibrarySession::default();
        if data_root.is_none() {
            *session.open_mut() = LibraryOpen::no_library();
        }
        Self {
            session,
            data_root,
            library_route,
            global_search_route,
            setup_route,
            shell_state,
            mutation_state,
            requests,
            changes: cx.new(|_| LibraryChanges::default()),
            project_trust: cx.new(|_| ProjectTrustSheet::default()),
            seen_changes: None,
            #[cfg(test)]
            source_refreshes: std::cell::Cell::new(0),
            #[cfg(test)]
            adoption_batches: std::cell::Cell::new(0),
            install_sheet: cx.new(|_| InstallSheet::default()),
            discover_picks,
            harness_plugins: cx.new(|_| HarnessPlugins::default()),
            plugin_queue: None,
            later_plugin_queues: std::collections::VecDeque::new(),
            sources,
            add_from_git: cx.new(|_| AddFromGitSheet::default()),
            add_from_git_view: None,
            source_folder: cx.new(|_| SourceFolderSheet::default()),
            sheet_dialogs: cx.new(|_| SheetDialogs::default()),
            share_sheet: cx.new(|_| crate::routes::library::share_sheet::ShareSheet::default()),
            publications: cx.new(|_| crate::routes::library::publications::Publications::default()),
            replace_dialog: cx
                .new(|_| crate::routes::library::publications::ReplaceDialog::default()),
            source_scan_wanted: false,
            usage_history_read: false,
            usage_history_reading: Vec::new(),
            resource_page_busy_retry: BusyRetry::default(),
            sources_busy_retry: BusyRetry::default(),
            auto_adoption: QuietWindow::new(AUTO_ADOPTION_QUIET, AUTO_ADOPTION_MAX_WAIT),
            project_suggestions_for: None,
            project_suggestions_task: None,
            waiting_archive: None,
            slow_open: false,
            slow_open_task: None,
            retrying_screen: None,
            in_use_attempts: 0,
            in_use_retry: None,
            change_watch: None,
            _subscriptions: vec![global_search_subscription, discover_subscription],
        }
    }

    #[cfg(test)]
    pub(crate) fn unattached(window: &mut Window, cx: &mut App) -> Entity<Self> {
        use gpui_component::input::InputState;
        let search = cx.new(|cx| InputState::new(window, cx));
        let library_route = cx.new(|cx| LibraryRoute::new(search, cx));
        let global_search_route = cx.new(|_| GlobalSearchRoute::default());
        let setup_route = cx.new(|cx| SetupRoute::new(true, false, window, cx));
        let shell_state = cx.new(|cx| {
            ShellState::new(
                desktop_app::navigation::Route::Resources,
                crate::shell::app_window::sidebar_surface_policy::SidebarSurfaceMode::Solid,
                cx.focus_handle(),
            )
        });
        let mutation_state = cx.new(|_| MutationState::default());
        cx.new(|cx| {
            let mut controller = Self::new(
                None,
                library_route,
                global_search_route,
                setup_route,
                shell_state,
                mutation_state,
                cx,
            );
            // Shown as an empty Library, not the missing-folder error page.
            controller.session.open_mut().close();
            controller
        })
    }

    pub(crate) const fn session(&self) -> &LibrarySession {
        &self.session
    }

    pub(crate) const fn session_mut(&mut self) -> &mut LibrarySession {
        &mut self.session
    }

    pub(crate) fn request_handle(&self) -> Option<LibraryRequestHandle> {
        self.session
            .subscription()
            .map(LibrarySubscription::request_handle)
    }

    pub(crate) fn data_root(&self) -> Option<&Path> {
        self.data_root.as_deref()
    }

    pub(crate) const fn usage_history_read(&self) -> bool {
        self.usage_history_read
    }

    pub(crate) fn usage_history_reading(&self) -> &[domain::harness::HarnessId] {
        &self.usage_history_reading
    }

    pub(crate) fn set_usage_history_reading(
        &mut self,
        harnesses: Vec<domain::harness::HarnessId>,
        cx: &mut Context<Self>,
    ) {
        if self.usage_history_reading != harnesses {
            self.usage_history_reading = harnesses;
            cx.emit(LibrarySessionEvent::StatusUpdated);
            cx.notify();
        }
    }

    pub(crate) fn set_usage_history_read(&mut self, read: bool, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.usage_history_read, read) != read {
            cx.emit(LibrarySessionEvent::StatusUpdated);
            cx.notify();
        }
    }

    pub(crate) const fn library_route(&self) -> &Entity<LibraryRoute> {
        &self.library_route
    }

    pub(crate) fn accept_pending_changes(
        &self,
        pending: std::sync::Arc<desktop_app::pending_changes::PendingResources>,
        cx: &mut App,
    ) {
        self.library_route.update(cx, |route, cx| {
            if route.accept_pending_changes(pending) {
                cx.notify();
            }
        });
    }

    pub(crate) fn submit_resource_change(
        &mut self,
        mutation: engine::mutations::LibraryMutation,
        cx: &mut App,
    ) -> Result<
        desktop_app::library_session::AdmittedLibraryMutation,
        desktop_app::library_session::LibraryMutationSubmissionError,
    > {
        self.watch_change(&mutation);
        let admitted = self.session.submit_mutation(mutation)?;
        if let Some(subscription) = self.session.subscription() {
            self.accept_pending_changes(subscription.pending_changes(), cx);
        }
        self.check_change_watch(cx);
        Ok(admitted)
    }

    pub(crate) const fn setup_route(&self) -> &Entity<SetupRoute> {
        &self.setup_route
    }

    pub(crate) const fn mutation_state(&self) -> &Entity<MutationState> {
        &self.mutation_state
    }

    pub(crate) const fn requests(&self) -> &Entity<LibraryRequests> {
        &self.requests
    }

    pub(crate) const fn changes(&self) -> &Entity<LibraryChanges> {
        &self.changes
    }

    fn source_check_active(&self) -> bool {
        self.session.subscription().is_some_and(|subscription| {
            let progress = subscription.source_check_progress();
            progress.running || progress.pending
        })
    }

    pub(crate) const fn library_open_failed(&self) -> bool {
        self.session.open().error_page().is_some()
    }

    pub(crate) const fn unavailable_screen(&self) -> Option<UnavailableScreen> {
        UnavailableScreen::of(self.session.open(), self.slow_open, self.retrying_screen)
    }

    pub(crate) fn unavailable_detail(&self) -> String {
        let failure = match self.session.open().error_page() {
            Some(LibraryErrorCause::Registration(error)) => error.to_string(),
            Some(LibraryErrorCause::NoLibrary) => {
                "there is no Library folder: HOME is not set".to_owned()
            }
            None => "the Library is opening".to_owned(),
        };
        let folder = self
            .data_root
            .as_deref()
            .map_or_else(|| "no folder".to_owned(), |root| root.display().to_string());
        format!(
            "{failure}\n{folder} · Kitling {}",
            env!("CARGO_PKG_VERSION")
        )
    }

    pub(crate) fn library_data_error_kind(&self, cx: &App) -> Option<LibraryDataErrorKind> {
        let route = self.library_route.read(cx);
        library_data_error_kind(
            route.resource_page_failure().is_some(),
            self.session.open(),
            self.setup_session(cx, |session| session.source_scan_error().is_some()),
            self.session.status(),
        )
    }

    pub(crate) fn unreadable_harness_folders(
        &self,
        cx: &App,
    ) -> Vec<desktop_app::setup::UnreadableHarnessFolder> {
        self.setup_session(cx, |session| match session.source_scan_error() {
            Some(desktop_app::setup::SetupError::HarnessUnavailable(folders)) => folders.clone(),
            _ => Vec::new(),
        })
    }

    pub(crate) fn broken_link_folders(&self, cx: &App) -> Vec<(std::path::PathBuf, usize)> {
        self.setup_session(cx, desktop_app::setup::SetupSession::broken_link_folders)
    }

    pub(crate) fn library_data_refresh_in_flight(&self, cx: &App) -> bool {
        matches!(self.session.status(), LibraryWatchStatus::Pending)
            || self.source_scan_busy(cx)
            || self.library_route.read(cx).resource_page_pending()
    }

    pub(crate) fn switch_library(
        &mut self,
        data_root: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.switch_library();
        self.source_scan_wanted = false;
        self.update_setup_session(cx, SetupSession::switch_library);
        // Marketplaces, a result, or an install from the old Library are not this Library's.
        self.discover_picks
            .update(cx, DiscoverPicks::switch_library);
        self.close_sheets_for_switch(window, cx);
        // Update checks of the old Library are not this Library's; a re-open keeps them.
        self.sources.update(cx, SourcesState::library_switched);
        self.reset_project_suggestions(cx);
        self.data_root = Some(data_root);
        cx.notify();
    }

    fn close_sheets_for_switch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The plugins chosen from the old Library's are not brought into the new one.
        self.end_plugin_queue();
        self.project_trust.update(cx, ProjectTrustSheet::trusted);
        self.install_sheet.update(cx, InstallSheet::finished);
        self.add_from_git.update(cx, AddFromGitSheet::close);
        self.add_from_git_view = None;
        self.source_folder.update(cx, SourceFolderSheet::close);
        self.share_sheet
            .update(cx, crate::routes::library::share_sheet::ShareSheet::close);
        self.replace_dialog.update(
            cx,
            crate::routes::library::publications::ReplaceDialog::close,
        );
        let ended = [
            Sheet::ProjectTrust,
            Sheet::Install,
            Sheet::AddFromGit,
            Sheet::SourceFolder,
            Sheet::PluginPicker,
            Sheet::InstallQuestions,
            Sheet::Share,
            Sheet::Replace,
            Sheet::Delete,
        ];
        let open = self.sheet_dialogs.read(cx).open_top_first();
        for sheet in open.into_iter().filter(|sheet| ended.contains(sheet)) {
            self.close_sheet(sheet, window, cx);
        }
    }

    pub(crate) const fn sheet_dialogs(&self) -> &Entity<SheetDialogs> {
        &self.sheet_dialogs
    }

    pub(crate) fn close_sheet(&self, sheet: Sheet, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self
            .sheet_dialogs
            .update(cx, |dialogs, _| dialogs.take(sheet))
        {
            window.close_dialog_by_focus(&dialog, cx);
        }
    }

    fn setup_session<R>(&self, cx: &App, read: impl FnOnce(&SetupSession) -> R) -> R {
        read(self.setup_route.read(cx).session())
    }

    pub(crate) fn set_status(&mut self, status: LibraryWatchStatus, cx: &mut Context<Self>) {
        self.session.set_status(status);
        cx.notify();
    }

    pub(crate) fn current_resource_page_request(&self, cx: &App) -> ResourcePageRequest {
        self.library_route.read(cx).page_request(cx)
    }

    pub(crate) fn request_library_resource_page(&mut self, cx: &mut Context<Self>) {
        self.begin_resource_page_read();
        let request = self.current_resource_page_request(cx);
        self.session.bind_resource_query(&request);
        let request = LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.start_initial_resource_page_request(request)
        });
        self.submit_resource_page_request(&request, cx);
    }

    pub(crate) fn request_next_resource_page(&mut self, cx: &mut Context<Self>) {
        self.begin_resource_page_read();
        let request = LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.start_next_resource_page_request(RESOURCE_PAGE_SIZE)
        });
        if let Some(request) = request {
            self.submit_resource_page_request(&request, cx);
        }
    }

    pub(crate) fn retry_resource_page(&mut self, cx: &mut Context<Self>) {
        self.begin_resource_page_read();
        let request = LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::retry_resource_page_request,
        );
        if let Some(request) = request {
            self.submit_resource_page_request(&request, cx);
        }
    }

    fn submit_resource_page_request(
        &mut self,
        request: &ResourcePageRequest,
        cx: &mut Context<Self>,
    ) {
        if self.global_search_route.read(cx).is_active() {
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.finish_resource_page_request(request)
            });
            return;
        }
        let Some(subscription) = self.session.subscription() else {
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.finish_resource_page_request(request)
            });
            return;
        };
        // A full queue is busy: asked again quietly, and a failure only once the pauses are spent.
        if !subscription.request_page(request) && !self.retry_busy_resource_page(request, cx) {
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.fail_resource_page_request(request)
            });
        }
    }

    pub(super) fn begin_resource_page_read(&mut self) {
        self.resource_page_busy_retry.reset();
    }

    pub(super) fn retry_busy_resource_page(
        &mut self,
        request: &ResourcePageRequest,
        cx: &Context<Self>,
    ) -> bool {
        let request = request.clone();
        self.resource_page_busy_retry.schedule(cx, move |this, cx| {
            if this
                .library_route
                .read(cx)
                .resource_page_request_pending(&request)
            {
                this.submit_resource_page_request(&request, cx);
            }
        })
    }

    pub(crate) fn request_global_search_page(&self, cx: &mut Context<Self>) {
        let request = {
            let route = self.global_search_route.read(cx);
            if !route.is_active() {
                return;
            }
            route.page_request(cx)
        };
        let Some(subscription) = self.session.subscription() else {
            return;
        };
        let handle = subscription.request_handle();
        self.global_search_route.update(cx, |route, _| {
            route.prepare_resource_query(&handle, &request);
        });
        if !subscription.request_page(&request) {
            self.global_search_route
                .update(cx, GlobalSearchRoute::resource_ask_refused);
        }
        self.global_search_route.update(cx, |route, cx| {
            route.request_prompts(&handle, cx);
            route.request_contexts(&handle, cx);
        });
    }

    pub(crate) fn mark_activity_coverage_unavailable(&self, cx: &mut Context<Self>) -> bool {
        LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::mark_activity_coverage_unavailable,
        )
    }

    pub(crate) fn startup_adoption_progress(&self, cx: &App) -> Option<SetupAdoptionProgress> {
        self.setup_session(cx, SetupSession::adoption_progress)
    }

    pub(crate) fn startup_in_progress(&self, cx: &App) -> bool {
        self.data_root.is_some()
            && (self.session.open().is_opening()
                || self.setup_session(cx, SetupSession::source_scan_requested)
                || self.startup_adoption_progress(cx).is_some())
    }

    pub(crate) fn startup_status_label(&self, cx: &App) -> String {
        self.startup_adoption_progress(cx).map_or_else(
            || {
                if self.setup_session(cx, SetupSession::source_scan_requested) {
                    "Checking supported AI harnesses".to_owned()
                } else {
                    "Opening your Library".to_owned()
                }
            },
            adoption_progress_label,
        )
    }

    pub(crate) fn source_scan_busy(&self, cx: &App) -> bool {
        self.setup_session(cx, SetupSession::source_scan_requested) && self.source_check_active()
    }

    pub(crate) fn source_scan_status_label(&self, cx: &App) -> String {
        let (source_scan_error, last_checked) = self.setup_session(cx, |session| {
            (
                session.source_scan_error().is_some(),
                session.source_scan_last_checked().map(str::to_owned),
            )
        });
        if self.source_scan_busy(cx) {
            "Checking your harnesses".to_owned()
        } else if source_scan_error {
            "Couldn’t refresh right now. Try again.".to_owned()
        } else if let Some(checked_at) = last_checked.as_deref() {
            source_scan_last_checked_label(checked_at)
        } else {
            "Changes have not been checked yet.".to_owned()
        }
    }

    pub(crate) fn sync_status_label(&self, cx: &App) -> String {
        let source_scan_error =
            self.setup_session(cx, |session| session.source_scan_error().is_some());
        if self.session.open().is_unusable() {
            library_watch_error_message(LibraryWatchStatusError::Unusable).to_owned()
        } else if self.startup_in_progress(cx) {
            self.startup_status_label(cx)
        } else if self.source_scan_busy(cx) {
            self.source_scan_status_label(cx)
        } else if source_scan_error {
            "Couldn’t refresh right now. Your existing Library is still available.".to_owned()
        } else {
            match self.session.status() {
                LibraryWatchStatus::Pending => "Refreshing library".to_owned(),
                LibraryWatchStatus::Starting => "Opening your Library".to_owned(),
                LibraryWatchStatus::Error(error) => library_watch_error_message(*error).to_owned(),
                LibraryWatchStatus::WaitingForLibrary | LibraryWatchStatus::Watching => {
                    self.source_scan_status_label(cx)
                }
            }
        }
    }

    pub(crate) fn report_refresh_failure(
        &mut self,
        error: &dyn std::fmt::Display,
        cx: &mut Context<Self>,
    ) {
        tracing::warn!(
            %error,
            "library refresh failed; keeping the last good snapshot"
        );
        self.set_status(
            LibraryWatchStatus::Error(LibraryWatchStatusError::RefreshFailed),
            cx,
        );
    }

    pub(crate) fn receive_watch_message(&mut self, message: WatchMessage, cx: &mut Context<Self>) {
        match message {
            WatchMessage::Event(trigger) => {
                if trigger.root_changed() {
                    let status = if self.data_root.as_deref().is_some_and(Path::is_dir) {
                        LibraryWatchStatus::Watching
                    } else {
                        LibraryWatchStatus::WaitingForLibrary
                    };
                    self.set_status(status, cx);
                }
                if trigger.library_refresh() || trigger.source_refresh() {
                    self.set_status(LibraryWatchStatus::Pending, cx);
                }
            }
            WatchMessage::Error(error) => self.report_refresh_failure(&error, cx),
        }
    }

    pub(crate) fn ensure_setup_source_scan(&self, cx: &mut App) {
        let on_setup_route =
            self.shell_state.read(cx).route() == desktop_app::navigation::Route::Setup;
        if !on_setup_route
            || self.setup_session(cx, SetupSession::state) != SetupState::Scanning
            || self.setup_session(cx, SetupSession::source_scan_requested)
            || self
                .library_route
                .read(cx)
                .model()
                .library_status_read_model
                .is_none()
        {
            return;
        }
        let source_check_in_flight = self.session.subscription().is_some_and(|subscription| {
            let progress = subscription.source_check_progress();
            progress.pending || progress.running
        });
        self.update_setup_session(cx, |session| session.begin_source_scan(true));
        if source_check_in_flight {
            return;
        }
        let queued = self
            .session
            .subscription()
            .is_some_and(LibrarySubscription::request_source_refresh);
        if !queued {
            self.update_setup_session(cx, |session| {
                session.receive_scan(None, Err(desktop_app::setup::SetupError::ScanNotQueued));
            });
        }
    }

    fn update_setup_session<R>(
        &self,
        cx: &mut App,
        update: impl FnOnce(&mut SetupSession) -> R,
    ) -> R {
        self.setup_route.update(cx, |route, cx| {
            let result = route.update_session(update, cx);
            cx.notify();
            result
        })
    }

    pub(crate) fn queue_refresh(&mut self, include_sources: bool, cx: &mut Context<Self>) {
        if self.data_root.is_none() || self.session.open().is_unusable() {
            return;
        }
        tracing::debug!(include_sources, "queueing indexed library refresh");
        self.source_scan_wanted |= include_sources;
        // This asks over one subscription. The next one loads the Library's indexed data anyway,
        // but scans no sources by itself, so its attach asks for a scan that is still wanted.
        if self.session.subscription().is_none() {
            return;
        }
        let generation = self.session.request_refresh();
        let epoch = self.session.current_epoch();
        let refresh_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE_DELAY).await;
            if !this
                .read_with(cx, |this, _| this.session.is_current_epoch(epoch))
                .unwrap_or(false)
            {
                return;
            }
            loop {
                let Ok(gate) = this.update(cx, |this, cx| {
                    let gate = refresh_gate(
                        this.session.generation(),
                        generation,
                        this.library_route.read(cx).resource_changes_writing(),
                    );
                    if gate == RefreshGate::Ready {
                        this.set_status(LibraryWatchStatus::Pending, cx);
                    }
                    gate
                }) else {
                    return;
                };
                match gate {
                    RefreshGate::Stale => return,
                    RefreshGate::WaitForMutation => {
                        cx.background_executor().timer(MUTATION_RECHECK_DELAY).await;
                    }
                    RefreshGate::Ready => break,
                }
            }
            let _ = this.update(cx, |this, cx| {
                let include_sources = this.source_scan_wanted;
                let sent = this.session.accept_refresh(generation)
                    && this.session.subscription().is_some_and(|subscription| {
                        if include_sources {
                            subscription.request_source_refresh()
                        } else {
                            subscription.request_refresh()
                        }
                    });
                if sent {
                    this.source_scan_wanted = false;
                } else {
                    this.report_refresh_failure(
                        &"The indexed library refresh could not be queued.",
                        cx,
                    );
                }
            });
        });
        self.library_route
            .update(cx, |route, _| route.set_refresh_task(refresh_task));
        cx.notify();
    }

    pub(crate) fn reload(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.data_root.is_none() {
            return;
        }
        match self.session.open().reload_action() {
            ReloadAction::Nothing => return,
            ReloadAction::Register => {
                self.open_library(window, cx);
                return;
            }
            ReloadAction::Refresh => {}
        }
        self.library_route
            .update(cx, |route, _| route.clear_refresh_task());
        // The process-owned controller merges indexed and native-source reconciliation into one
        // current-generation pass.
        self.queue_refresh(true, cx);
    }

    pub(crate) fn refresh_usage_summaries(&self, window: &mut Window, cx: &mut App) {
        let queued = self
            .session
            .subscription()
            .is_some_and(LibrarySubscription::request_activity_scan);
        if queued {
            window.push_notification(Notification::info("Refreshing usage summaries"), cx);
        } else {
            window.push_notification(
                Notification::error("Your Library is still loading. Try again in a moment."),
                cx,
            );
        }
    }
}

#[cfg(test)]
#[path = "library_controller_tests.rs"]
mod tests;
