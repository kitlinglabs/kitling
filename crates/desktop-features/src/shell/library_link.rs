//! What a route's flow reads from the window's Library session.
//!
//! The open Library, the window's sheets, and from the Library route its status, selected
//! Project, change notices and delivery-error toast. A flow holds a [`LibraryLink`] instead of
//! the session, so it owns its own state and never reaches into the session's.

use crate::routes::discover::discover_picks::DiscoverPicks;
use crate::routes::discover::install::install_controller::InstallFlow;
use crate::routes::discover::sources::sources_controller::DiscoverFlow;
use crate::routes::discover::sources::sources_state::SourcesState;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resources::publish::marketplace_publish_controller::PublishFlow;
use crate::shell::sheet_dialogs::{Sheet, SheetDialogs};
use desktop_app::library_queries::{CachedQuery, LibraryQueryKey};
use desktop_app::library_session::LibrarySession;
use desktop_app::pending_changes::PendingResources;
use desktop_app::query_state::QuerySnapshot;
use desktop_app::supervisor::sources::GitService;
use desktop_app::supervisor::{ApplicationSupervisor, LibraryRequestHandle, LibrarySubscription};
use engine::contexts::ContextMutation;
use engine::ids::LibraryId;
use engine::read_models::{LibraryStatusReadModel, ProjectSummary};
use gpui::{App, Context, Entity, SharedString, Subscription, Window};
use std::sync::Arc;

/// Library-wide status read model as its own GPUI entity so views that render only Library
/// status (Settings, Setup, Harnesses) observe status transitions without waking on Library
/// search keystrokes, filter changes, or resource-page updates.
#[derive(Default)]
pub(crate) struct LibraryStatusState {
    model: Option<Arc<LibraryStatusReadModel>>,
}

impl LibraryStatusState {
    pub(crate) fn set(
        &mut self,
        next: Option<Arc<LibraryStatusReadModel>>,
        cx: &mut Context<Self>,
    ) {
        let same = match (&self.model, &next) {
            (Some(current), Some(next)) => Arc::ptr_eq(current, next),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.model = next;
        cx.notify();
    }
}

/// In-flight pending resource mutations as their own GPUI entity so views outside the Library
/// collection (Sources settings, Usage) observe pending-change transitions without waking on
/// Library search or page updates.
#[derive(Default)]
pub(crate) struct PendingChangesState {
    pending: Arc<PendingResources>,
}

impl PendingChangesState {
    pub(crate) const fn pending(&self) -> &Arc<PendingResources> {
        &self.pending
    }

    pub(crate) fn set(&mut self, next: Arc<PendingResources>, cx: &mut Context<Self>) {
        if Arc::ptr_eq(&self.pending, &next) {
            return;
        }
        self.pending = next;
        cx.notify();
    }
}

/// Direct handles to the window's shared workflow entities (`DiscoverFlow`, `InstallFlow`,
/// `PublishFlow`, `SourcesState`, `DiscoverPicks`), cloned independently of
/// [`crate::routes::library::library_session_controller::LibrarySessionController`] so callers
/// drive flows with a single entity lease instead of nesting inside a controller `update`.
#[derive(Clone)]
pub(crate) struct LibraryServices {
    pub(crate) discover: Entity<DiscoverFlow>,
    pub(crate) install: Entity<InstallFlow>,
    pub(crate) publish: Entity<PublishFlow>,
    pub(crate) sources: Entity<SourcesState>,
    pub(crate) discover_picks: Entity<DiscoverPicks>,
}

/// A flow's view of the window's Library session, read when the flow acts.
#[derive(Clone)]
pub(crate) struct LibraryLink {
    session: Entity<LibrarySession>,
    sheet_dialogs: Entity<SheetDialogs>,
    library_route: Entity<LibraryRoute>,
}

impl LibraryLink {
    pub(crate) const fn new(
        session: Entity<LibrarySession>,
        sheet_dialogs: Entity<SheetDialogs>,
        library_route: Entity<LibraryRoute>,
    ) -> Self {
        Self {
            session,
            sheet_dialogs,
            library_route,
        }
    }

    /// The Library's status as last read: its Projects and what each holds.
    pub(crate) fn library_status(&self, cx: &App) -> Option<Arc<LibraryStatusReadModel>> {
        self.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone()
    }

    /// Shows the Library's status a finished mutation answered with.
    pub(crate) fn accept_status(
        &self,
        status: impl Into<Arc<LibraryStatusReadModel>>,
        cx: &mut App,
    ) {
        LibraryRoute::mutate(&self.library_route, cx, |route| route.accept_status(status));
    }

    /// The Project selected in the Library, when one is.
    pub(crate) fn selected_project_id(&self, cx: &App) -> Option<String> {
        self.library_route
            .read(cx)
            .model()
            .workspace_selection
            .project_id()
            .map(ToOwned::to_owned)
    }

    /// The selected Project's summary, when one is selected and the status lists it.
    pub(crate) fn selected_project<'a>(&self, cx: &'a App) -> Option<&'a ProjectSummary> {
        let model = self.library_route.read(cx).model();
        crate::shell::project_menu::selected_project_summary(
            &model.workspace_selection,
            model.library_status_read_model.as_deref(),
        )
    }

    /// Calls `changed` whenever the Library's selection or status may have changed.
    pub(crate) fn observe_library<T: 'static>(
        &self,
        cx: &mut Context<T>,
        mut changed: impl FnMut(&mut T, &mut Context<T>) + 'static,
    ) -> Subscription {
        cx.observe(&self.library_route, move |this, _, cx| changed(this, cx))
    }

    /// Shows a delivery error, with a way to report it.
    pub(crate) fn show_delivery_error(
        &self,
        message: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        crate::shell::problem_toast::show_delivery_error(message, &self.library_route, window, cx);
    }

    /// The open Library; `None` while none is open.
    pub(crate) fn library_id(&self, cx: &App) -> Option<LibraryId> {
        self.session
            .read(cx)
            .subscription()
            .map(|subscription| subscription.library_id().clone())
    }

    /// Where requests to the open Library go; `None` while none is open.
    pub(crate) fn request_handle(&self, cx: &App) -> Option<LibraryRequestHandle> {
        self.session
            .read(cx)
            .subscription()
            .map(LibrarySubscription::request_handle)
    }

    /// The open Library's cached answer to `key`, with the Library it is for.
    pub(crate) fn query_snapshot<T: CachedQuery>(
        &self,
        key: &LibraryQueryKey,
        cx: &App,
    ) -> Option<(LibraryId, QuerySnapshot<Arc<T>>)> {
        let library = self.library_id(cx)?;
        let snapshot = self.request_handle(cx)?.snapshot::<T>(key)?;
        Some((library, snapshot))
    }

    /// Lets the supervisor drop git clones no source of the open Library still uses.
    pub(crate) fn collect_git_cache(&self, cx: &App) {
        if let (Some(library), Some(git)) = (self.library_id(cx), GitService::get(cx)) {
            cx.global::<ApplicationSupervisor>()
                .handle()
                .collect_git_cache(&library, git, cx);
        }
    }

    /// Declines the proposal `id` (a proposed source or a trust request).
    pub(crate) fn dismiss_proposal(&self, id: String, cx: &App) {
        let Some(handle) = self.request_handle(cx) else {
            return;
        };
        let Some(receiver) = handle.mutate_context(ContextMutation::DismissProposal { id }) else {
            return;
        };
        cx.spawn(async move |_| {
            if let Err(error) = receiver.recv().await {
                tracing::warn!(%error, "could not decline a request");
            }
            handle.proposals_changed();
        })
        .detach();
    }

    /// The open Library's session, for an operation's admission and its mutation lane.
    pub(crate) const fn session(&self) -> &Entity<LibrarySession> {
        &self.session
    }

    pub(crate) const fn sheet_dialogs(&self) -> &Entity<SheetDialogs> {
        &self.sheet_dialogs
    }

    /// Whether any sheet is open in the window: a second one never opens over it.
    pub(crate) fn sheet_open(&self, cx: &App) -> bool {
        self.sheet_dialogs.read(cx).any_open()
    }

    pub(crate) fn close_sheet(&self, sheet: Sheet, cx: &mut App) {
        if let Some(handle) = self
            .sheet_dialogs
            .update(cx, |dialogs, _| dialogs.take(sheet))
        {
            handle.close(cx);
        }
    }
}
