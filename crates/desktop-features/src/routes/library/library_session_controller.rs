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
use crate::features::library_unavailable::{LibraryGate, LibraryGateState, UnavailableScreen};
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

const SHEET_MIN_WIDTH: f32 = 400.;
const SHEET_MIN_HEIGHT: f32 = 280.;

/// Opens `sheet` as a native macOS modal sheet recorded in `dialogs`, which closes it by
/// identity. `content` finishes the sheet inside its own window, as
/// [`open_native_sheet_with`](crate::shell::native_sheet::open_native_sheet_with)'s does: it
/// gets `sheet`'s spec (its preferred size, resizable, a scrolling body under `title`, the record
/// forgotten once the window closes) and adds the body, footer, focus, and the Return and Escape
/// handlers, each of which says whether the sheet may close.
///
/// Returns what `content` kept. When the sheet cannot open, the error is logged and returned: the
/// caller leaves its state as it was.
pub(crate) fn open_sheet_dialog<T>(
    dialogs: &Entity<SheetDialogs>,
    sheet: Sheet,
    title: impl Fn(&App) -> gpui::SharedString + 'static,
    window: &Window,
    cx: &mut App,
    content: impl FnOnce(
        crate::shell::native_sheet::NativeSheetSpec,
        &mut Window,
        &mut App,
    ) -> (crate::shell::native_sheet::NativeSheetSpec, T),
) -> anyhow::Result<T> {
    use crate::shell::native_sheet::{NativeSheetSpec, open_native_sheet_with};
    use gpui::{px, size};

    let forget = dialogs.clone();
    let spec = NativeSheetSpec::without_body(title, sheet.default_size())
        .min_size(size(px(SHEET_MIN_WIDTH), px(SHEET_MIN_HEIGHT)))
        .resizable(true)
        .scrollable_body(true)
        .on_close(move |closed, cx| forget.update(cx, |dialogs, _| dialogs.forget(closed)));
    match open_native_sheet_with(window, cx, spec, content) {
        Ok((handle, kept)) => {
            dialogs.update(cx, |dialogs, _| dialogs.opened(sheet, handle));
            Ok(kept)
        }
        Err(error) => {
            tracing::warn!(?sheet, error = %error, "failed to open native sheet");
            Err(error)
        }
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

/// Owns the active GPUI task and transient state for each phase of the window's Library
/// connection, so leaving a phase automatically cancels its tasks on drop.
#[derive(Default)]
pub(super) enum LibraryConnectionTask {
    #[default]
    Idle,
    Registering {
        slow_open: bool,
        retrying: Option<UnavailableScreen>,
        in_use_attempts: u32,
        _slow_open_task: gpui::Task<()>,
        _registration_task: Option<gpui::Task<()>>,
    },
    WaitingInUse {
        attempts: u32,
        _retry_task: gpui::Task<()>,
    },
    Subscribed {
        _subscription_task: gpui::Task<()>,
    },
}

impl LibraryConnectionTask {
    const fn slow_open(&self) -> bool {
        matches!(
            self,
            Self::Registering {
                slow_open: true,
                ..
            }
        )
    }

    const fn retrying_screen(&self) -> Option<UnavailableScreen> {
        match self {
            Self::Registering { retrying, .. } => *retrying,
            _ => None,
        }
    }

    const fn in_use_attempts(&self) -> u32 {
        match self {
            Self::Registering {
                in_use_attempts, ..
            } => *in_use_attempts,
            Self::WaitingInUse { attempts, .. } => *attempts,
            Self::Idle | Self::Subscribed { .. } => 0,
        }
    }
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
    #[cfg(test)]
    auto_trust_reads: std::cell::Cell<usize>,
    session: LibrarySession,
    data_root: Option<PathBuf>,
    library_route: Entity<LibraryRoute>,
    global_search_route: Entity<GlobalSearchRoute>,
    setup_route: Entity<SetupRoute>,
    shell_state: Entity<ShellState>,
    mutation_state: Entity<MutationState>,
    requests: Entity<LibraryRequests>,
    changes: Entity<LibraryChanges>,
    project_trust: std::cell::OnceCell<Entity<ProjectTrustSheet>>,
    install_sheet: std::cell::OnceCell<Entity<InstallSheet>>,
    discover_picks: Entity<DiscoverPicks>,
    harness_plugins: Entity<HarnessPlugins>,
    plugin_queue: Option<harness_plugins_queue::PluginQueue>,
    later_plugin_queues: std::collections::VecDeque<harness_plugins_queue::PluginQueue>,
    sources: Entity<SourcesState>,
    add_from_git: std::cell::OnceCell<Entity<AddFromGitSheet>>,
    add_from_git_view: Option<Entity<AddFromGitView>>,
    source_folder: std::cell::OnceCell<Entity<SourceFolderSheet>>,
    sheet_dialogs: Entity<SheetDialogs>,
    share_sheet: std::cell::OnceCell<Entity<crate::routes::library::share_sheet::ShareSheet>>,
    publications: Entity<crate::routes::library::publications::Publications>,
    replace_dialog:
        std::cell::OnceCell<Entity<crate::routes::library::publications::ReplaceDialog>>,
    source_scan_wanted: bool,
    usage_history_read: bool,
    usage_history_reading: Vec<domain::harness::HarnessId>,
    resource_page_busy_retry: BusyRetry,
    sources_busy_retry: BusyRetry,
    auto_adoption: QuietWindow,
    project_suggestions_for: Option<Vec<PathBuf>>,
    project_suggestions_task: Option<gpui::Task<()>>,
    team_plugins_for: Option<(String, String)>,
    team_plugins: Vec<engine::marketplace::TeamPlugin>,
    dismissed_team_plugin_projects: std::collections::BTreeSet<String>,
    team_plugins_task: Option<gpui::Task<()>>,
    waiting_archive: Option<Subscription>,
    gate: Entity<LibraryGateState>,
    connection: LibraryConnectionTask,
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
        let team_plugins_subscription = cx.observe(&library_route, |this: &mut Self, _, cx| {
            this.refresh_project_team_plugins(cx);
        });
        let requests = cx.new(|_| LibraryRequests::default());
        let mut session = LibrarySession::default();
        if data_root.is_none() {
            *session.open_mut() = LibraryOpen::no_library();
        }
        let initial_gate = LibraryGate::of(session.open(), false, None);
        let gate = cx.new(|_| LibraryGateState::new(initial_gate, data_root.is_some()));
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
            project_trust: std::cell::OnceCell::new(),
            seen_changes: None,
            #[cfg(test)]
            source_refreshes: std::cell::Cell::new(0),
            #[cfg(test)]
            adoption_batches: std::cell::Cell::new(0),
            #[cfg(test)]
            auto_trust_reads: std::cell::Cell::new(0),
            install_sheet: std::cell::OnceCell::new(),
            discover_picks,
            harness_plugins: cx.new(|_| HarnessPlugins::default()),
            plugin_queue: None,
            later_plugin_queues: std::collections::VecDeque::new(),
            sources,
            add_from_git: std::cell::OnceCell::new(),
            add_from_git_view: None,
            source_folder: std::cell::OnceCell::new(),
            sheet_dialogs: cx.new(|_| SheetDialogs::default()),
            share_sheet: std::cell::OnceCell::new(),
            publications: cx.new(|_| crate::routes::library::publications::Publications::default()),
            replace_dialog: std::cell::OnceCell::new(),
            source_scan_wanted: false,
            usage_history_read: false,
            usage_history_reading: Vec::new(),
            resource_page_busy_retry: BusyRetry::default(),
            sources_busy_retry: BusyRetry::default(),
            auto_adoption: QuietWindow::new(AUTO_ADOPTION_QUIET, AUTO_ADOPTION_MAX_WAIT),
            project_suggestions_for: None,
            project_suggestions_task: None,
            team_plugins_for: None,
            team_plugins: Vec::new(),
            dismissed_team_plugin_projects: std::collections::BTreeSet::new(),
            team_plugins_task: None,
            waiting_archive: None,
            gate,
            connection: LibraryConnectionTask::Idle,
            change_watch: None,
            _subscriptions: vec![
                global_search_subscription,
                discover_subscription,
                team_plugins_subscription,
            ],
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
                desktop_app::navigation::Route::Skills,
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
            controller.sync_gate(cx);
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

    pub(crate) const fn gate(&self) -> &Entity<LibraryGateState> {
        &self.gate
    }

    pub(crate) const fn library_gate(&self) -> LibraryGate {
        LibraryGate::of(
            self.session.open(),
            self.connection.slow_open(),
            self.connection.retrying_screen(),
        )
    }

    pub(crate) const fn unavailable_screen(&self) -> Option<UnavailableScreen> {
        self.library_gate().unavailable_screen()
    }

    pub(crate) fn sync_gate(&self, cx: &mut App) {
        let gate = self.library_gate();
        let has_data_root = self.data_root.is_some();
        self.gate
            .update(cx, |state, cx| state.sync(gate, has_data_root, cx));
    }
    pub(super) fn project_trust_sheet(&self, cx: &mut App) -> Entity<ProjectTrustSheet> {
        self.project_trust
            .get_or_init(|| cx.new(|_| ProjectTrustSheet::default()))
            .clone()
    }

    pub(super) fn existing_project_trust(&self) -> Option<&Entity<ProjectTrustSheet>> {
        self.project_trust.get()
    }

    pub(super) fn install_sheet_entity(&self, cx: &mut App) -> Entity<InstallSheet> {
        self.install_sheet
            .get_or_init(|| cx.new(|_| InstallSheet::default()))
            .clone()
    }

    pub(super) fn existing_install_sheet(&self) -> Option<&Entity<InstallSheet>> {
        self.install_sheet.get()
    }

    pub(super) fn add_from_git_sheet(&self, cx: &mut App) -> Entity<AddFromGitSheet> {
        self.add_from_git
            .get_or_init(|| cx.new(|_| AddFromGitSheet::default()))
            .clone()
    }

    pub(super) fn existing_add_from_git(&self) -> Option<&Entity<AddFromGitSheet>> {
        self.add_from_git.get()
    }

    pub(super) fn source_folder_sheet(&self, cx: &mut App) -> Entity<SourceFolderSheet> {
        self.source_folder
            .get_or_init(|| cx.new(|_| SourceFolderSheet::default()))
            .clone()
    }

    pub(super) fn existing_source_folder(&self) -> Option<&Entity<SourceFolderSheet>> {
        self.source_folder.get()
    }

    pub(super) fn share_sheet_entity(
        &self,
        cx: &mut App,
    ) -> Entity<crate::routes::library::share_sheet::ShareSheet> {
        self.share_sheet
            .get_or_init(|| cx.new(|_| crate::routes::library::share_sheet::ShareSheet::default()))
            .clone()
    }

    pub(super) fn existing_share_sheet(
        &self,
    ) -> Option<&Entity<crate::routes::library::share_sheet::ShareSheet>> {
        self.share_sheet.get()
    }

    pub(super) fn replace_dialog_entity(
        &self,
        cx: &mut App,
    ) -> Entity<crate::routes::library::publications::ReplaceDialog> {
        self.replace_dialog
            .get_or_init(|| {
                cx.new(|_| crate::routes::library::publications::ReplaceDialog::default())
            })
            .clone()
    }

    pub(super) fn existing_replace_dialog(
        &self,
    ) -> Option<&Entity<crate::routes::library::publications::ReplaceDialog>> {
        self.replace_dialog.get()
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
            "{failure}\n{folder} (Kitling {})",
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

    pub(crate) fn switch_library(&mut self, data_root: PathBuf, cx: &mut Context<Self>) {
        self.session.switch_library();
        self.source_scan_wanted = false;
        self.update_setup_session(cx, SetupSession::switch_library);
        // Marketplaces, a result, or an install from the old Library are not this Library's.
        self.discover_picks
            .update(cx, DiscoverPicks::switch_library);
        self.close_sheets_for_switch(cx);
        // Update checks of the old Library are not this Library's; a re-open keeps them.
        self.sources.update(cx, SourcesState::library_switched);
        self.reset_project_suggestions(cx);
        self.reset_project_team_plugins();
        self.data_root = Some(data_root);
        self.connection = LibraryConnectionTask::Idle;
        self.sync_gate(cx);
        cx.notify();
    }

    fn close_sheets_for_switch(&mut self, cx: &mut Context<Self>) {
        // The plugins chosen from the old Library's are not brought into the new one.
        self.end_plugin_queue();
        if let Some(sheet) = self.project_trust.get() {
            sheet.update(cx, ProjectTrustSheet::reset);
        }
        if let Some(sheet) = self.install_sheet.get() {
            sheet.update(cx, InstallSheet::finished);
        }
        if let Some(sheet) = self.add_from_git.get() {
            sheet.update(cx, AddFromGitSheet::close);
        }
        self.add_from_git_view = None;
        if let Some(sheet) = self.source_folder.get() {
            sheet.update(cx, SourceFolderSheet::close);
        }
        if let Some(sheet) = self.share_sheet.get() {
            sheet.update(cx, crate::routes::library::share_sheet::ShareSheet::close);
        }
        if let Some(dialog) = self.replace_dialog.get() {
            dialog.update(
                cx,
                crate::routes::library::publications::ReplaceDialog::close,
            );
        }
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
            self.close_sheet(sheet, cx);
        }
    }

    pub(crate) const fn sheet_dialogs(&self) -> &Entity<SheetDialogs> {
        &self.sheet_dialogs
    }

    pub(crate) fn close_sheet(&self, sheet: Sheet, cx: &mut Context<Self>) {
        if let Some(handle) = self
            .sheet_dialogs
            .update(cx, |dialogs, _| dialogs.take(sheet))
        {
            handle.close(cx);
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

    pub(crate) fn queue_refresh(&mut self, cx: &mut Context<Self>) {
        if self.data_root.is_none() || self.session.open().is_unusable() {
            return;
        }
        tracing::debug!("queueing indexed library refresh");
        self.source_scan_wanted = true;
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
        self.queue_refresh(cx);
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
