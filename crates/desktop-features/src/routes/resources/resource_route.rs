//! The Resources route entity: the selected Resource's inspector, its detail delivery, the
//! selection its panes observe, and the inline inspector edit and save workflow.
//!
//! The route owns its view, which lays out the collection and detail panes; the shell places
//! that view. The route follows the Library session itself (detail queries, accepted pages, a
//! detached subscription, an added project), applies its collection's paging and filter
//! requests, owns query resets, deletion, and the version history shown in place of the details,
//! and writes the [`Selection`] its panes observe. It reports [`ResourceRouteEvent`]s: a loaded or
//! failed detail, which a proposal review in the editor sheet and a Settings instruction page
//! wait on, and the detail pane's close and the version history's opening and leaving, which the
//! shell records in navigation history.

use std::sync::Arc;

use crate::busy_backoff::BUSY_BACKOFF;
use crate::debounce::Debounced;
use crate::routes::library::library_collection_view::{
    ResourceCollectionEvent, ResourceCollectionView, ResourceRowAction,
};
use crate::routes::library::library_projection::{
    KindFilter, global_instruction_summaries_from_read_model,
};
use crate::routes::library::library_route::project_library_route_resources;
use crate::routes::library::library_route::{LibraryRoute, LibraryRouteEvent};
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::resource_inspector::{ResourceInspectorEvent, ResourceInspectorView};
use crate::routes::resources::resource_presenters::{
    PluginCopyRemoval, current_plugin_name, resource_invocation_command, resource_local_path,
    resource_row_local_path,
};
use crate::routes::resources::resource_route_view::ResourceRouteView;
use crate::routes::resources::selection::Selection;
use crate::routes::resources::version_history::{VersionHistory, VersionHistoryEvent};
use crate::routes::settings::settings_route::SettingsRoute;
use crate::shell::desktop_shell::MutationState;
use crate::shell::navigation::SettingsPage;
use crate::shell::shell_state::ShellState;
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::resource_edit_session::{
    AuthoritativeResourceUpdate, AuthoritativeUpdateAdmission, ResourceEditSnapshot,
    ResourceEditStatus, SaveRequest,
};
use desktop_app::workspace_selection::WorkspaceSelection;
use detail_view::ResourceDetailView;
use domain::harness::HarnessId;
use domain::identifiers::DraftId;
use domain::identifiers::{ResourceId, RevisionId};
use domain::revision::RevisionOrigin;
use engine::errors::RequestError;
use engine::read_models::ResourceDetail;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    Subscription, Window,
};
use gpui_component::WindowExt as _;
use runtime::errors::SupervisorError;

#[path = "resource_delete.rs"]
pub(crate) mod delete;
#[path = "resource_detail_view.rs"]
pub(crate) mod detail_view;
#[path = "resource_edit_controller.rs"]
mod edit_controller;
#[path = "resource_tags.rs"]
mod tags;
#[path = "resource_turn_off.rs"]
pub(crate) mod turn_off;
#[path = "resource_version_restore.rs"]
mod version_restore;

use desktop_app::navigation::Route;
use desktop_app::resource_edit_session::ResourceEditSession;
use desktop_app::resource_edit_session::drafts::DraftTracker;
use desktop_app::resource_inspector_session::ResourceInspectorSession;

/// Where the inspector's inline edit stands. The save in flight lives in the edit session's save
/// lane; the waits around it live in [`CommitHold`], so the two cannot disagree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InlineEditStatus {
    Clean,
    Dirty,
    Invalid,
    /// A rename waits for the person to confirm it. Nothing is submitted, so it is not saving.
    AwaitingRename,
    Saving,
    /// A save is in flight, and an edit finished behind it saves once it completes.
    SavingWithQueuedCommit,
    /// Use this version is deleting the edit's draft before it discards the edit.
    Discarding,
    Error,
    Conflict,
}

/// What the inspector's commit waits on besides the save lane.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CommitHold {
    #[default]
    None,
    /// The rename prompt for edit session `session_id` is open.
    AwaitingRename { session_id: uuid::Uuid },
    /// An edit was finished while a save was in flight.
    Queued,
    /// Use this version asks whether to discard session `session_id`'s edit. Nothing commits it
    /// meanwhile.
    ConfirmingDiscard { session_id: uuid::Uuid },
    /// The person chose to discard session `session_id`'s edit; its draft is being deleted.
    Discarding { session_id: uuid::Uuid },
}

/// An edit the inspector moved away from while it still owed a save or a rename answer. It is
/// kept until that settles, so the answer applies to the edit it was about.
struct LeftEdit {
    session: ResourceEditSession,
    draft_id: Option<DraftId>,
    hold: CommitHold,
}

#[derive(Default)]
struct ResourceInspectorEditRoute {
    session: Option<ResourceEditSession>,
    draft_id: Option<DraftId>,
    base_bundle_digest: Option<String>,
    drafts: DraftTracker,
    hold: CommitHold,
    /// Edits moved away from that still owe a save or a rename answer.
    left: Vec<LeftEdit>,
    /// Writes the recovery draft once typing pauses.
    draft_write: Debounced,
    /// The window the inspector shows in, for notices raised by saves that finish later.
    notice_window: Option<AnyWindowHandle>,
}

/// The inline edit's transitions. The session's own edits and save lane stay in
/// [`ResourceEditSession`]; these are the steps the route adds around it.
impl ResourceInspectorEditRoute {
    fn status(&self) -> Option<InlineEditStatus> {
        let session = self.session.as_ref()?;
        Some(match (session.status(), self.hold) {
            (_, CommitHold::Discarding { .. }) => InlineEditStatus::Discarding,
            (ResourceEditStatus::Conflict, _) => InlineEditStatus::Conflict,
            (ResourceEditStatus::Saving, CommitHold::Queued) => {
                InlineEditStatus::SavingWithQueuedCommit
            }
            (ResourceEditStatus::Saving, _) => InlineEditStatus::Saving,
            (_, CommitHold::AwaitingRename { .. }) => InlineEditStatus::AwaitingRename,
            (ResourceEditStatus::Clean, _) => InlineEditStatus::Clean,
            (ResourceEditStatus::Dirty, _) => InlineEditStatus::Dirty,
            (ResourceEditStatus::Invalid, _) => InlineEditStatus::Invalid,
            (ResourceEditStatus::Error, _) => InlineEditStatus::Error,
        })
    }

    /// Whether Use this version is asking about, or discarding, the current edit: nothing may
    /// commit it then.
    const fn discard_pending(&self) -> bool {
        matches!(
            self.hold,
            CommitHold::ConfirmingDiscard { .. } | CommitHold::Discarding { .. }
        )
    }

    /// Whether leaving should write the edit's draft and commit it. A chosen discard does
    /// neither; a discard still being asked about keeps the draft but does not commit.
    const fn leaving_keeps(&self) -> (bool, bool) {
        match self.hold {
            CommitHold::Discarding { .. } => (false, false),
            CommitHold::ConfirmingDiscard { .. } => (true, false),
            CommitHold::None | CommitHold::AwaitingRename { .. } | CommitHold::Queued => {
                (true, true)
            }
        }
    }

    /// Whether moved-away edits are unsaved (a rename waits) or saving.
    fn left_status(&self) -> (bool, bool) {
        let saving = self.left.iter().any(|left| left.session.is_saving());
        let waiting = self
            .left
            .iter()
            .any(|left| matches!(left.hold, CommitHold::AwaitingRename { .. }));
        (waiting, saving)
    }

    /// Opens the rename prompt for the current session.
    const fn await_rename(&mut self) {
        if let Some(session) = &self.session {
            self.hold = CommitHold::AwaitingRename {
                session_id: session.session_id(),
            };
        }
    }

    /// Closes the rename prompt of `session_id` on the current session. `false` when it is not
    /// the current session's.
    fn finish_rename(&mut self, session_id: uuid::Uuid) -> bool {
        if self.hold != (CommitHold::AwaitingRename { session_id }) {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

    /// Closes the rename prompt of `session_id` on an edit moved away from, which is taken out
    /// to be saved or dropped.
    fn take_left_rename(&mut self, session_id: uuid::Uuid) -> Option<LeftEdit> {
        let index = self
            .left
            .iter()
            .position(|left| left.hold == (CommitHold::AwaitingRename { session_id }))?;
        let mut left = self.left.swap_remove(index);
        left.hold = CommitHold::None;
        Some(left)
    }

    /// Takes out the moved-away edit whose session admitted `request`.
    fn take_left_owner(&mut self, request: &SaveRequest) -> Option<LeftEdit> {
        let index = self
            .left
            .iter()
            .position(|left| left.session.owns(request))?;
        Some(self.left.swap_remove(index))
    }

    /// Keeps `left` until its save in flight settles.
    fn keep_left(&mut self, left: LeftEdit) {
        self.left.push(left);
    }

    /// An edit finished while a save is in flight saves once that save completes.
    const fn queue_commit(&mut self) {
        self.hold = CommitHold::Queued;
    }

    /// Takes the queued commit, if any, as the save in flight completes.
    fn take_queued(&mut self) -> bool {
        if self.hold != CommitHold::Queued {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

    /// Use this version asks whether to discard the current edit.
    const fn confirm_discard(&mut self) {
        if let Some(session) = &self.session {
            self.hold = CommitHold::ConfirmingDiscard {
                session_id: session.session_id(),
            };
        }
    }

    /// The person answered the discard prompt of `session_id`. `true` when that session is still
    /// current: it then becomes Discarding if `confirmed`, and is released otherwise.
    fn answer_discard(&mut self, session_id: uuid::Uuid, confirmed: bool) -> bool {
        if self.hold != (CommitHold::ConfirmingDiscard { session_id }) {
            return false;
        }
        self.hold = if confirmed {
            CommitHold::Discarding { session_id }
        } else {
            CommitHold::None
        };
        true
    }

    /// The draft delete of `session_id`'s discard answered. `true` when that session is still
    /// current, which the discard then applies to.
    fn end_discard(&mut self, session_id: uuid::Uuid) -> bool {
        if self.hold != (CommitHold::Discarding { session_id }) {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

    /// The inspector moved on. An edit that still owes a save or a rename answer is kept until
    /// it settles; the current session and its waits go.
    fn leave(&mut self) {
        if let Some(session) = self.session.take()
            && (session.is_saving() || matches!(self.hold, CommitHold::AwaitingRename { .. }))
        {
            self.left.push(LeftEdit {
                session,
                draft_id: self.draft_id.clone(),
                hold: self.hold,
            });
        }
        self.reset();
    }

    /// Ends every edit, kept ones included, as a Library switch does.
    fn reset_all(&mut self) {
        self.left.clear();
        self.reset();
    }

    fn reset(&mut self) {
        self.session = None;
        self.draft_id = None;
        self.base_bundle_digest = None;
        self.drafts = DraftTracker::default();
        self.hold = CommitHold::None;
        self.draft_write.cancel();
    }
}

/// Where the selected Resource's current version came from, read once per head.
struct HeadOrigin {
    revision_id: RevisionId,
    origin: Option<RevisionOrigin>,
    /// Whether the head has no parent: the Resource's first version.
    first_version: bool,
    /// When the head was made, parsed once; the stored text when it does not parse.
    created_at: Result<chrono::DateTime<chrono::FixedOffset>, String>,
    /// How many versions the Resource has, up to the history's limit.
    versions: usize,
}

/// Window-local Resource inspector workflow. Selection changes invalidate inspector editing as
/// one operation so no caller can retain an edit session for a different selected Resource.
struct InspectorWorkflow {
    inspector: ResourceInspectorSession,
    edit: ResourceInspectorEditRoute,
    /// The shown head's origin, for the inspector's delivery exception line.
    head_origin: Option<HeadOrigin>,
}

impl InspectorWorkflow {
    fn new(route: Route) -> Self {
        Self {
            inspector: ResourceInspectorSession::new(route),
            edit: ResourceInspectorEditRoute::default(),
            head_origin: None,
        }
    }

    /// Whether a proposal review was waiting for `resource_id`'s detail; clears it.
    fn admit_detail(&mut self, detail: &ResourceDetail) -> (bool, bool) {
        let resource_id = Some(detail.resource.id.clone());
        let snapshot = ResourceEditSnapshot::new(
            detail.resource.name.clone(),
            detail.resource.description.clone(),
            detail.resource.tags.clone(),
            domain::skill_frontmatter::editable_entrypoint(&detail.resource),
        )
        .with_invocation_policy(detail.resource.invocation_policy);
        let mut should_restore_draft = false;
        let sync_inputs = if let (Some(session), Some(resource_id)) =
            (self.edit.session.as_mut(), resource_id.as_ref())
        {
            match session.admit_authoritative_update(AuthoritativeResourceUpdate::new(
                resource_id.clone(),
                detail.head_revision_id.clone(),
                snapshot,
            )) {
                AuthoritativeUpdateAdmission::Applied => true,
                AuthoritativeUpdateAdmission::Ignored | AuthoritativeUpdateAdmission::Conflict => {
                    false
                }
            }
        } else if let Some(resource_id) = resource_id {
            self.edit.session = Some(ResourceEditSession::new(
                resource_id,
                detail.head_revision_id.clone(),
                snapshot,
            ));
            self.edit.draft_id = DraftId::try_new(format!(
                "{}{}",
                desktop_app::supervisor::proposals::APP_DRAFT_ID_PREFIX,
                uuid::Uuid::new_v4().simple()
            ))
            .ok();
            should_restore_draft = true;
            true
        } else {
            false
        };
        if sync_inputs {
            self.edit.base_bundle_digest = Some(detail.resource.bundle_digest.to_string());
        }
        (sync_inputs, should_restore_draft)
    }

    /// The selection changed or closed: the detail, any request in flight, and the edit go. An
    /// edit still owing a save or a rename answer is kept until it settles.
    fn clear_selection(&mut self) {
        self.inspector.clear_detail();
        self.edit.leave();
        self.head_origin = None;
    }

    /// The selection moved to another Resource: as [`Self::clear_selection`], but the detail
    /// being left stays on screen as a stand-in until the next one is read. Its head origin stays
    /// too, so the stand-in keeps its Versions fact and the body does not jump;
    /// [`Self::shown_head_origin`] shows it only beside the head it was read for.
    fn move_to_next(&mut self) {
        self.inspector.move_to_next();
        self.edit.leave();
    }

    /// The head origin, while it belongs to the head on screen: the selected detail's, or the
    /// outgoing stand-in's.
    fn shown_head_origin(&self) -> Option<&HeadOrigin> {
        let shown = self
            .inspector
            .shared_detail()
            .or_else(|| self.inspector.outgoing())?;
        self.head_origin
            .as_ref()
            .filter(|head| head.revision_id == shown.head_revision_id)
    }
}

/// How long a detail read may run before the pane says it is loading. Most reads answer well
/// within it, so the message (and the empty pane under it) never flashes.
const LOADING_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

pub(crate) const fn should_render_resource_inspector(
    inspector_visible: bool,
    has_visible_selection: bool,
) -> bool {
    inspector_visible && has_visible_selection
}

/// What the Resources route reports: a loaded or failed detail, which a proposal review in the
/// editor sheet and a Settings instruction page wait on, and the detail pane's close and the
/// version history's opening and leaving, which the shell records in navigation history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceRouteEvent {
    /// The selected Resource's detail was admitted.
    DetailLoaded,
    /// The requested detail of `resource_id` could not be loaded.
    DetailFailed { resource_id: ResourceId },
    /// The detail pane asked to close the details.
    CloseDetails,
    /// Version history opens in place of the details, with `select` expanded (the current
    /// version when `None`). The shell records it in navigation history.
    ShowVersionHistory { select: Option<RevisionId> },
    /// See changes on a waiting update: the version history opens with the update above the
    /// current version, expanded to what it would change.
    ShowWaitingUpdate,
    /// The version history asked to return to the details.
    LeaveVersionHistory,
    /// A Delete submitted to the Library ended, deleted or not (one, or a run of several).
    DeletionsEnded,
    /// The details asked for Settings → Harnesses, where harnesses are enabled.
    ManageHarnesses,
    /// A Project was just added; its page opens.
    ShowProject(String),
    /// More actions → Add eval or Edit eval: Evals opens with the skill's eval sheet.
    OpenEvalSheet(ResourceId),
    /// The update-check card's See cases: Evals opens on the skill's cases.
    SeeEvalCases(ResourceId),
    /// The details asked to show another Resource (the one whose copy already uses this one's
    /// name).
    OpenResource(ResourceId),
    /// The details asked for a tag's page.
    ShowTag(String),
}

/// A follow-up action waiting for a row's detail read to arrive (from a row's context menu).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingRowOpen {
    Edit,
    VersionHistory,
}

/// Window-local Resources route entity: owns the inspector workflow, its detail delivery, the
/// selection, the route view with its collection and detail panes, and the inline inspector edit
/// and save workflow.
pub(crate) struct ResourceRoute {
    workflow: InspectorWorkflow,
    /// The shell route currently shown; detail requests are admitted only for it.
    active_route: Route,
    /// A shell lifecycle transition (close, quit, Library switch) holds queued saves.
    saves_suspended: bool,
    /// The selection the panes and the route layout observe; the route writes it.
    selection: Entity<Selection>,
    /// Built, with the detail view that shows it, when a selection first opens the inspector.
    inspector_view: Option<Entity<ResourceInspectorView>>,
    /// The selected Resource's version history, which the detail pane shows in place of the
    /// details while it is open.
    version_history: Entity<VersionHistory>,
    collection_view: Entity<ResourceCollectionView>,
    view: Entity<ResourceRouteView>,
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    /// Read for the Harnesses page, whose instruction selection outlives the Library page.
    settings_route: Entity<SettingsRoute>,
    /// Busy while a deletion runs.
    mutation_state: Entity<MutationState>,
    /// Where the last Remove copy on a plugin line of the selection stands.
    plugin_copy_removal: Option<PluginCopyRemoval>,
    /// The Delete sheet: the Resources a Delete acts on and their plans.
    pub(crate) delete_sheet: Entity<delete::sheet::DeleteSheet>,
    /// A just-saved Resource the accepted page may not list yet. It stays selected until a page
    /// lists it or another Resource is selected.
    awaiting_listing: Option<ResourceId>,
    /// A row context-menu Edit or Version history waiting for that Resource's detail read.
    pending_row_open: Option<(ResourceId, PendingRowOpen)>,
    /// How many busy answers the selected Resource's detail read has had.
    detail_busy_answers: u8,
    /// The quiet retry waiting out a busy detail answer's pause.
    detail_busy_retry: Debounced,
    /// Waits out [`LOADING_DELAY`] while a detail is read, then drops the outgoing stand-in and
    /// lets the pane say it is loading. The next selection or answer replaces or cancels it.
    loading_delay: Debounced,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceRouteEvent> for ResourceRoute {}

impl ResourceRoute {
    /// Builds the route over the window's Library session, following the shell's current route.
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        shell_state: Entity<ShellState>,
        settings_route: Entity<SettingsRoute>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let route = shell_state.read(cx).route();
        let (library_route, mutation_state) = {
            let library = library.read(cx);
            (
                library.library_route().clone(),
                library.mutation_state().clone(),
            )
        };
        let selection = cx.new(|_| Selection::default());
        let version_history = cx.new(|cx| VersionHistory::new(library.clone(), cx));
        let collection_view = cx.new(|cx| {
            ResourceCollectionView::new(library.clone(), selection.clone(), shell_state, cx)
        });
        let view = cx.new(|cx| {
            ResourceRouteView::new(
                library_route.clone(),
                selection.clone(),
                collection_view.clone(),
                cx,
            )
        });
        let subscriptions = vec![
            // Details open on several paths (a click, history, search, a proposal review); the
            // inspector and detail pane are built the first time any of them does.
            cx.observe_in(&selection, window, |this, selection, window, cx| {
                if this.inspector_view.is_none() && selection.read(cx).inspector_visible() {
                    this.ensure_inspector_view(window, cx);
                }
            }),
            cx.subscribe_in(&collection_view, window, |this, _, event, window, cx| {
                this.handle_collection_event(event, window, cx);
            }),
            // A settled search query starts the Library page over.
            cx.subscribe(&library_route, |this, _, event, cx| match event {
                LibraryRouteEvent::QueryChanged => this.reset_query(cx),
            }),
            cx.subscribe_in(&library, window, |this, _, event, window, cx| {
                this.handle_library_event(event, window, cx);
            }),
            cx.subscribe_in(
                &version_history,
                window,
                |this, _, event, window, cx| match event {
                    VersionHistoryEvent::UseVersion => this.use_selected_version(window, cx),
                    VersionHistoryEvent::AllowPermissions => {
                        this.allow_permissions_from_history(window, cx);
                    }
                },
            ),
        ];
        Self {
            workflow: InspectorWorkflow::new(Route::Resources),
            active_route: route,
            saves_suspended: false,
            selection,
            inspector_view: None,
            version_history,
            collection_view,
            view,
            library,
            library_route,
            settings_route,
            mutation_state,
            plugin_copy_removal: None,
            delete_sheet: cx.new(|_| delete::sheet::DeleteSheet::default()),
            awaiting_listing: None,
            pending_row_open: None,
            detail_busy_answers: 0,
            detail_busy_retry: Debounced::default(),
            loading_delay: Debounced::default(),
            subscriptions,
        }
    }

    /// Follows the Library session: a detached subscription drops the detail, a changed detail
    /// query reaches the selection, an accepted page may drop a selection it no longer lists, and
    /// an added project becomes the workspace.
    fn handle_library_event(
        &mut self,
        event: &LibrarySessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            LibrarySessionEvent::Detached => self.clear_detail(cx),
            LibrarySessionEvent::Attached(_) => {
                self.version_history
                    .update(cx, VersionHistory::retry_failed_list);
            }
            LibrarySessionEvent::Query(LibraryQueryKey::ResourceDetail(id)) => {
                self.receive_detail_query(id, window, cx);
            }
            LibrarySessionEvent::ResourcePageAccepted => self.reconcile_selection(cx),
            LibrarySessionEvent::ProjectAdded(selection) => {
                // A new Project opens on its own page, which the shell navigates to.
                if let Some(project_id) = selection.project_id() {
                    cx.emit(ResourceRouteEvent::ShowProject(project_id.to_owned()));
                }
            }
            LibrarySessionEvent::StatusUpdated => self.leave_vanished_tag_page(cx),
            LibrarySessionEvent::Query(_) => {}
        }
    }

    /// Applies the collection's requests that stay on this route: opening the selection, the
    /// harness filter's removal, clearing filters, and paging. Selection and filter changes that
    /// navigation history records go to the shell.
    fn handle_collection_event(
        &mut self,
        event: &ResourceCollectionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ResourceCollectionEvent::OpenSelected => {
                if self.active_route.is_library() && self.selected_id(cx).is_some() {
                    self.set_inspector_visible(true, cx);
                    self.request_detail(window, cx);
                }
            }
            ResourceCollectionEvent::RemoveHarnessFilter => {
                self.set_harness_filter(None, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::AttentionFilter(needs_attention) => {
                self.set_needs_attention(*needs_attention, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::OffFilter(only_off) => {
                self.set_only_off(*only_off, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::ClearFilters => self.clear_filters(window, cx),
            ResourceCollectionEvent::PageRequested => {
                self.library
                    .update(cx, LibrarySessionController::request_library_resource_page);
            }
            ResourceCollectionEvent::LoadMore => {
                self.library
                    .update(cx, LibrarySessionController::request_next_resource_page);
            }
            ResourceCollectionEvent::RetryResourcePage => {
                self.library
                    .update(cx, LibrarySessionController::retry_resource_page);
            }
            ResourceCollectionEvent::Reload => {
                self.library
                    .update(cx, |library, cx| library.reload(window, cx));
            }
            // No single Resource is selected while several are: the details close.
            ResourceCollectionEvent::SelectingStarted => self.close_inspector(cx),
            ResourceCollectionEvent::DeleteSelected => {
                let targets = self.selection.read(cx).many_targets();
                self.request_targets_deletion(targets, &[], window, cx);
            }
            ResourceCollectionEvent::TurnOffSelected => {
                let selected = self.selection.read(cx).many_resources();
                let switchable = selected.iter().filter(|selected| {
                    selected.target.kind != domain::resource::ResourceKind::Instruction
                });
                // Turn on only once every one it acts on is off, as its label says.
                let turn_on = switchable.clone().all(|selected| selected.off);
                let targets = switchable
                    .filter(|selected| selected.off == turn_on)
                    .map(|selected| turn_off::TurnOffTarget {
                        resource_id: selected.target.resource_id.clone(),
                        name: selected.target.name.clone(),
                        kind: selected.target.kind,
                    })
                    .collect();
                self.turn_off_resources(targets, turn_on, true, window, cx);
            }
            ResourceCollectionEvent::TagFilter(filter) => {
                self.set_tag_filter(filter.clone(), false, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::TagSelected { tag, add } => {
                self.tag_selected(tag, *add, window, cx);
            }
            ResourceCollectionEvent::SwitchTag { turn_on } => self.switch_tag(*turn_on, window, cx),
            ResourceCollectionEvent::RenameTag => self.rename_tag(window, cx),
            ResourceCollectionEvent::RemoveTag => self.remove_tag(window, cx),
            ResourceCollectionEvent::RowAction(action) => {
                self.handle_row_action(action, window, cx);
            }
            ResourceCollectionEvent::DismissAutoSyncNotice => {
                self.library.update(cx, |library, cx| {
                    library.dismiss_auto_sync_notice(window, cx);
                });
            }
            ResourceCollectionEvent::Select { .. }
            | ResourceCollectionEvent::Navigate { .. }
            | ResourceCollectionEvent::KindFilter { .. }
            | ResourceCollectionEvent::HarnessFilter { .. }
            | ResourceCollectionEvent::FilterOperator { .. }
            | ResourceCollectionEvent::ManageHarnesses
            | ResourceCollectionEvent::Create(_) => {}
        }
    }

    fn handle_row_action(
        &self,
        action: &ResourceRowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            // Navigation-recording actions (Edit, VersionHistory) are handled by the shell.
            ResourceRowAction::Edit { .. } | ResourceRowAction::VersionHistory { .. } => {}
            ResourceRowAction::CopyInvocation { kind, slug } => {
                let plugin_name = current_plugin_name(cx);
                if let Some(command) =
                    resource_invocation_command(&plugin_name, *kind, slug.as_str())
                {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()));
                    window.push_notification(
                        gpui_component::notification::Notification::success(format!(
                            "Copied {command}"
                        )),
                        cx,
                    );
                }
            }
            ResourceRowAction::SetOff { target, turn_on } => {
                self.turn_off_resources(vec![target.clone()], *turn_on, true, window, cx);
            }
            ResourceRowAction::Tag { resource_id, name } => {
                self.open_row_tag_dialog(resource_id.clone(), name, window, cx);
            }
            ResourceRowAction::Share(skill) => {
                let library = self.library.clone();
                let skill = skill.clone();
                window.defer(cx, move |window, cx| {
                    library.update(cx, |library, cx| library.open_share(skill, window, cx));
                });
            }
            ResourceRowAction::ShowInFinder {
                resource_id,
                origin_summary,
            } => {
                let data_root = self.library.read(cx).data_root();
                let path = self
                    .selected_detail()
                    .filter(|detail| &detail.resource.id == resource_id)
                    .and_then(|detail| resource_local_path(detail, data_root))
                    .or_else(|| {
                        resource_row_local_path(
                            resource_id.as_str(),
                            origin_summary.as_deref(),
                            data_root,
                        )
                    });
                if let Some(path) = path {
                    cx.reveal_path(&path);
                }
            }
            ResourceRowAction::Delete(selected) => {
                self.request_targets_deletion(vec![selected.target.clone()], &[], window, cx);
            }
        }
    }

    /// Row context menu → Edit: selects `resource_id`, shows its details, and enters inline Edit
    /// mode as soon as its detail is ready.
    pub(crate) fn open_row_for_edit(
        &mut self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_detail()
            .is_some_and(|detail| detail.resource.id == resource_id)
        {
            self.pending_row_open = None;
            self.set_inspector_visible(true, cx);
            self.close_version_history(cx);
            self.ensure_inspector_view(window, cx);
            self.update_resource_inspector(cx, |inspector, cx| {
                inspector.start_editing(window, cx);
            });
            return;
        }
        self.pending_row_open = Some((resource_id.clone(), PendingRowOpen::Edit));
        self.select(Some(resource_id), cx);
        self.set_inspector_visible(true, cx);
        self.request_detail(window, cx);
    }

    /// Row context menu → Version history: selects `resource_id`, shows its details, and opens
    /// its Version history as soon as its detail is ready.
    pub(crate) fn open_row_version_history(
        &mut self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_detail()
            .is_some_and(|detail| detail.resource.id == resource_id)
        {
            self.pending_row_open = None;
            self.set_inspector_visible(true, cx);
            cx.emit(ResourceRouteEvent::ShowVersionHistory { select: None });
            return;
        }
        self.pending_row_open = Some((resource_id.clone(), PendingRowOpen::VersionHistory));
        self.select(Some(resource_id), cx);
        self.set_inspector_visible(true, cx);
        self.request_detail(window, cx);
    }

    /// Focuses the Resource collection, so keyboard navigation starts there.
    pub(crate) fn focus_collection(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.library_route.focus_handle(cx).focus(window, cx);
    }

    /// The shell route the route follows.
    pub(crate) const fn active_route(&self) -> Route {
        self.active_route
    }

    /// Starts the Library page over for a changed query: the selection and its details close.
    pub(crate) fn reset_query(&mut self, cx: &mut Context<Self>) {
        self.select(None, cx);
        self.set_inspector_visible(false, cx);
        self.clear_detail(cx);
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
    }

    /// Shows `selection`'s Resources: the Library page starts over for the new workspace.
    pub(crate) fn select_workspace(
        &mut self,
        selection: WorkspaceSelection,
        cx: &mut Context<Self>,
    ) {
        if !LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_workspace_selection(selection.clone())
        }) {
            return;
        }
        self.set_workspace_selection(selection, cx);
        self.reset_query(cx);
    }

    /// Filters the Library to `filter` and starts the page over when it changed.
    pub(crate) fn set_kind_filter(&mut self, filter: KindFilter, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().kind_filter == filter {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_kind_filter(filter);
        });
        self.reset_query(cx);
    }

    /// Filters the Library to `harness` and starts the page over when it changed.
    pub(crate) fn set_harness_filter(
        &mut self,
        harness: Option<HarnessId>,
        cx: &mut Context<Self>,
    ) {
        if self.library_route.read(cx).model().harness_filter == harness {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_harness_filter(harness);
        });
        self.reset_query(cx);
    }

    /// Lists only the Resources needing attention, or lifts that filter; the page starts over.
    pub(crate) fn set_needs_attention(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().needs_attention == value {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_needs_attention(value);
        });
        self.reset_query(cx);
    }

    /// Lists only the Resources that are off, or lifts that filter; the page starts over.
    pub(crate) fn set_only_off(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().only_off == value {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_only_off(value);
        });
        self.reset_query(cx);
    }

    /// Lists exactly the Resources needing attention: the kind and harness filters and the
    /// search are cleared, so none of them hides one, and the details close.
    pub(crate) fn show_needing_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_filters(true, window, cx);
    }

    /// Clears the kind, harness, attention, Off, and search filters and hides the details; the
    /// page starts over when a filter was set.
    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_filters(false, window, cx);
    }

    /// Clears the kind, harness, and Off filters and the search, sets the attention filter to
    /// `needs_attention` and hides the details; the page starts over when anything changed.
    fn reset_filters(
        &mut self,
        needs_attention: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (unchanged, search) = {
            let model = self.library_route.read(cx).model();
            (
                model.kind_filter == KindFilter::All
                    && model.harness_filter.is_none()
                    && !model.only_off
                    && model.needs_attention == needs_attention,
                model.search.clone(),
            )
        };
        let filters_changed = !unchanged || !search.read(cx).value().is_empty();
        if !unchanged {
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.set_kind_filter(KindFilter::All);
                route.set_harness_filter(None);
                route.set_needs_attention(needs_attention);
                route.set_only_off(false);
            });
        }
        search.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.set_inspector_visible(false, cx);
        if filters_changed {
            self.reset_query(cx);
        }
    }

    /// Keeps the selection only while the accepted page still lists it. A global instruction
    /// selected on the Harnesses page is not on the Library page, so it stays.
    fn reconcile_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_id_cloned(cx);
        let on_harnesses = self.active_route == Route::Settings
            && self.settings_route.read(cx).page() == SettingsPage::Harnesses;
        let mut revealed = None;
        let selected_resource_id = {
            let route = self.library_route.read(cx);
            let view = project_library_route_resources(route);
            let selected_global_instruction = on_harnesses
                && selected.as_ref().is_some_and(|selected| {
                    global_instruction_summaries_from_read_model(
                        route.model().library_status_read_model.as_deref(),
                        None,
                    )
                    .iter()
                    .any(|entry| &entry.id == selected)
                });
            if selected_global_instruction {
                selected
            } else if let Some(entries) = view.page.as_ref().map(|page| &page.entries) {
                let listed = selected
                    .as_ref()
                    .is_some_and(|selected| entries.iter().any(|entry| &entry.id == selected));
                if listed {
                    revealed = self.awaiting_listing.take();
                }
                selected
                    .filter(|selected| listed || self.awaiting_listing.as_ref() == Some(selected))
            } else {
                None
            }
        };
        self.select(selected_resource_id, cx);
        if self.selected_id(cx).is_none() {
            self.close_inspector(cx);
        } else if let Some(resource_id) = revealed {
            // A just-saved Resource is shown: its details open and its row scrolls into view.
            self.set_inspector_visible(true, cx);
            self.collection_view
                .update(cx, |collection, cx| collection.reveal(&resource_id, cx));
        }
        // A page read again while selecting (after a Turn off, say) updates what the selection
        // bar shows of the rows it lists.
        if self.selection.read(cx).many().is_some() {
            let shown = project_library_route_resources(self.library_route.read(cx))
                .page
                .map_or_default(|page| {
                    page.entries
                        .iter()
                        .filter_map(
                            crate::routes::resources::selection::SelectedResource::from_entry,
                        )
                        .collect::<Vec<_>>()
                });
            self.selection
                .update(cx, |selection, cx| selection.remember_shown(shown, cx));
        }
    }

    /// Writes whether the inspector is loading or showing the selection, after a transition of
    /// its request or detail. The setter notifies only on change, so an inspector edit
    /// re-renders nothing that shows it.
    fn write_inspector_pending(&self, cx: &mut Context<Self>) {
        let inspector = &self.workflow.inspector;
        let pending = inspector.loading() || inspector.detail().is_some();
        self.selection.update(cx, |selection, cx| {
            selection.set_inspector_pending(pending, cx);
        });
    }

    fn set_selected_id(&self, selected_id: Option<ResourceId>, cx: &mut Context<Self>) {
        self.selection.update(cx, |selection, cx| {
            selection.set_selected_id(selected_id, cx);
        });
    }

    /// Selecting several ends without reopening the details: after a delete, or a Library
    /// switch.
    pub(crate) fn end_selecting(&self, cx: &mut Context<Self>) {
        self.selection.update(cx, |selection, cx| {
            selection.end_many(cx);
        });
    }

    pub(crate) const fn selection(&self) -> &Entity<Selection> {
        &self.selection
    }

    pub(crate) const fn version_history(&self) -> &Entity<VersionHistory> {
        &self.version_history
    }

    /// The view the shell places for the Resources route.
    pub(crate) const fn view(&self) -> &Entity<ResourceRouteView> {
        &self.view
    }

    /// The inspector, once a selection has opened it.
    #[cfg(test)]
    pub(crate) const fn inspector_view(&self) -> Option<&Entity<ResourceInspectorView>> {
        self.inspector_view.as_ref()
    }

    /// The inspector, built with the detail view that shows it on first use: its inputs and
    /// rendered document are not needed until a selection opens the details.
    fn ensure_inspector_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ResourceInspectorView> {
        if let Some(inspector_view) = &self.inspector_view {
            return inspector_view.clone();
        }
        let inspector_view = cx.new(|cx| ResourceInspectorView::new(window, cx));
        let this = cx.entity();
        let detail_view = cx.new(|cx| {
            ResourceDetailView::new(
                inspector_view.clone(),
                &this,
                &self.selection,
                &self.library_route,
                self.version_history.clone(),
                &self.library,
                cx,
            )
        });
        self.subscriptions.extend([
            cx.subscribe(&inspector_view, |this, _, event, cx| match event {
                ResourceInspectorEvent::InputChanged(field) => {
                    this.resource_inspector_input_changed(*field, cx);
                }
                ResourceInspectorEvent::SavedFeedbackChanged => cx.notify(),
                ResourceInspectorEvent::CommitRequested => {
                    this.commit_resource_edit(cx).detach();
                }
            }),
            cx.subscribe_in(&detail_view, window, |this, _, event, window, cx| {
                this.handle_detail_event(event.clone(), window, cx);
            }),
        ]);
        self.view
            .update(cx, |view, cx| view.set_detail(detail_view, cx));
        self.inspector_view = Some(inspector_view.clone());
        inspector_view
    }

    /// Lets the collection see whether the Resource editor, built on first use, is open.
    pub(crate) fn attach_editor(&self, editor: Entity<ResourceEditorState>, cx: &mut App) {
        self.collection_view
            .update(cx, |collection, _| collection.set_editor(editor));
    }

    pub(crate) const fn collection_view(&self) -> &Entity<ResourceCollectionView> {
        &self.collection_view
    }

    pub(crate) const fn inspector(&self) -> &ResourceInspectorSession {
        &self.workflow.inspector
    }

    pub(crate) fn selected_id<'a>(&self, cx: &'a App) -> Option<&'a ResourceId> {
        self.selection.read(cx).selected_id()
    }

    pub(crate) fn selected_id_cloned(&self, cx: &App) -> Option<ResourceId> {
        self.selected_id(cx).cloned()
    }

    /// Where the last Remove copy on a plugin line of the selection stands.
    pub(crate) const fn plugin_copy_removal(&self) -> Option<&PluginCopyRemoval> {
        self.plugin_copy_removal.as_ref()
    }

    pub(crate) fn set_plugin_copy_removal(
        &mut self,
        removal: Option<PluginCopyRemoval>,
        cx: &mut Context<Self>,
    ) {
        self.plugin_copy_removal = removal;
        cx.notify();
    }

    /// The loaded detail of the selected Resource. A selection change clears the detail, and a
    /// replaced detail becomes the selection, so the detail is always the selected Resource's.
    pub(crate) fn selected_detail(&self) -> Option<&ResourceDetail> {
        self.workflow.inspector.detail()
    }

    pub(crate) const fn edit_session(&self) -> Option<&ResourceEditSession> {
        self.workflow.edit.session.as_ref()
    }

    /// Where the inspector's inline edit stands, while one is open.
    pub(crate) fn inline_edit_status(&self) -> Option<InlineEditStatus> {
        self.workflow.edit.status()
    }

    /// Whether edits the inspector moved away from are unsaved (a rename waits on the person)
    /// or saving.
    pub(crate) fn left_edit_status(&self) -> (bool, bool) {
        self.workflow.edit.left_status()
    }

    pub(crate) fn draft_identity(&self) -> Option<(ResourceId, DraftId)> {
        Some((
            self.workflow.edit.session.as_ref()?.resource_id().clone(),
            self.workflow.edit.draft_id.clone()?,
        ))
    }

    /// Holds queued saves while the shell settles a lifecycle transition (close, quit, switch).
    pub(crate) const fn suspend_saves(&mut self) {
        self.saves_suspended = true;
    }

    /// Ends a lifecycle transition; `resume` restarts the draft write of an edit that is still
    /// dirty.
    pub(crate) fn resume_saves(&mut self, resume: bool, cx: &mut Context<Self>) {
        self.saves_suspended = false;
        if resume {
            self.resource_edit_state_changed(false, cx);
        }
    }

    pub(crate) fn cancel_draft_work(&mut self) {
        self.workflow.edit.draft_write.cancel();
    }

    /// Follows the shell to `route`. `clear_detail` drops the loaded detail when the Resource
    /// file scope changed with the route.
    pub(crate) fn set_active_route(
        &mut self,
        route: Route,
        clear_detail: bool,
        cx: &mut Context<Self>,
    ) {
        self.active_route = route;
        self.workflow.inspector.normalize_route(route);
        self.write_inspector_pending(cx);
        self.set_inspector_visible(false, cx);
        self.close_sub_views(cx);
        if clear_detail {
            self.clear_detail(cx);
        }
        cx.notify();
    }

    pub(crate) fn set_workspace_selection(
        &mut self,
        selection: WorkspaceSelection,
        cx: &mut Context<Self>,
    ) {
        if self.workflow.inspector.set_workspace_selection(selection) {
            self.write_inspector_pending(cx);
            cx.notify();
        }
    }

    /// Updates the inspector when it has been built; one that does not exist yet has nothing to
    /// clear or show.
    fn update_resource_inspector(
        &self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut ResourceInspectorView, &mut Context<ResourceInspectorView>),
    ) {
        let Some(inspector_view) = &self.inspector_view else {
            return;
        };
        inspector_view.update(cx, |inspector, cx| {
            update(inspector, cx);
            cx.notify();
        });
        // The route's observers see the inspector change.
        cx.notify();
    }

    pub(crate) fn set_inspector_visible(&self, visible: bool, cx: &mut Context<Self>) {
        self.selection.update(cx, |selection, cx| {
            selection.set_inspector_visible(visible, cx);
        });
    }

    /// Selects `selected_id`; a changed selection drops the detail and the edit of the previous
    /// one. Returns whether the selection changed.
    pub(crate) fn select(
        &mut self,
        selected_id: Option<ResourceId>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.awaiting_listing != selected_id {
            self.awaiting_listing = None;
        }
        if self.selection.read(cx).selected_id() == selected_id.as_ref() {
            return false;
        }
        // Moving on finishes the edit of the Resource being left, and leaves its history.
        self.leave_resource_edit(cx);
        // Moving to another Resource keeps the one being left on screen, as a stand-in, while
        // the next is read, so the pane does not flash empty between them.
        let moving_on = selected_id.is_some();
        if moving_on {
            self.workflow.move_to_next();
        } else {
            self.workflow.clear_selection();
        }
        self.plugin_copy_removal = None;
        self.close_sub_views(cx);
        self.set_selected_id(selected_id, cx);
        self.write_inspector_pending(cx);
        if moving_on && self.workflow.inspector.outgoing().is_some() {
            self.update_resource_inspector(cx, |inspector, _| inspector.leave_detail());
            self.start_loading_delay(cx);
        } else {
            self.loading_delay.cancel();
            self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
        }
        true
    }

    /// Starts the wait before the pane says the selection's detail is loading. A read that
    /// answers within it never flashes the loading message; one that does not drops the
    /// outgoing stand-in, with the inspector's rendering of it, for that message.
    fn start_loading_delay(&mut self, cx: &Context<Self>) {
        self.loading_delay.schedule(LOADING_DELAY, cx, |this, cx| {
            let had_outgoing = this.workflow.inspector.outgoing().is_some();
            this.workflow.inspector.loading_delay_elapsed();
            if had_outgoing {
                this.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
            }
            cx.notify();
        });
    }

    /// The selection's detail read failed: the error shows at once, in place of any stand-in.
    fn finish_detail_error(&mut self, message: String, cx: &mut Context<Self>) {
        let had_outgoing = self.workflow.inspector.outgoing().is_some();
        self.loading_delay.cancel();
        self.workflow.inspector.finish_error(message);
        if had_outgoing {
            self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
        }
        self.write_inspector_pending(cx);
        cx.notify();
    }

    /// Selects a Resource a save just committed. The Resource page re-reads itself after the
    /// save, and the selection holds until a page lists the Resource, so a create is not
    /// dropped by a page that does not show it yet.
    pub(crate) fn select_saved(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        self.select(Some(resource_id.clone()), cx);
        self.awaiting_listing = Some(resource_id);
    }

    pub(crate) fn clear_detail(&mut self, cx: &mut Context<Self>) {
        self.workflow.inspector.clear_detail();
        self.loading_delay.cancel();
        self.write_inspector_pending(cx);
        self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
    }

    /// Clears the selection, its detail, and its edit, and hides the details. Closing finishes
    /// the edit first.
    fn clear_selection(&mut self, cx: &mut Context<Self>) {
        self.pending_row_open = None;
        self.leave_resource_edit(cx);
        self.workflow.clear_selection();
        self.loading_delay.cancel();
        self.close_sub_views(cx);
        self.set_selected_id(None, cx);
        self.write_inspector_pending(cx);
        self.set_inspector_visible(false, cx);
    }

    pub(crate) fn close_inspector(&mut self, cx: &mut Context<Self>) {
        self.clear_selection(cx);
        self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
    }

    pub(crate) fn close_inspector_with_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_selection(cx);
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.clear_detail_inputs(window, cx);
        });
    }

    /// Drops the selection, the inspector, and its edit for a Library switch.
    pub(crate) fn reset_for_library_switch(&mut self, cx: &mut Context<Self>) {
        self.pending_row_open = None;
        self.end_selecting(cx);
        self.abandon_plugin_copy_removals(cx);
        self.workflow.clear_selection();
        self.loading_delay.cancel();
        self.workflow.edit.reset_all();
        self.close_sub_views(cx);
        self.set_selected_id(None, cx);
        self.write_inspector_pending(cx);
        cx.notify();
    }

    /// Shows `detail` for the selection: admits it into the edit session, then offers the stored
    /// draft or reports a waiting proposal review.
    pub(crate) fn replace_detail(
        &mut self,
        detail: impl Into<Arc<ResourceDetail>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = detail.into();
        self.ensure_inspector_view(window, cx);
        self.workflow.edit.notice_window = Some(window.window_handle());
        let (sync_inputs, should_restore_draft) = self.workflow.admit_detail(&detail);
        self.loading_delay.cancel();
        // The inspector still renders the outgoing stand-in; it starts over for this detail.
        if self.workflow.inspector.outgoing().is_some() {
            self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
        }
        if sync_inputs {
            self.update_resource_inspector(cx, |inspector, cx| {
                inspector.replace_detail(&detail, window, cx);
            });
        } else {
            // The route clears the rendered document while leaving the edit session intact. An
            // ignored same-revision update or a conflicting remote update must keep local input
            // values, but its presentation still needs to be rehydrated from those values.
            self.update_resource_inspector(cx, |inspector, cx| {
                inspector.rehydrate_preview(&detail, cx);
            });
        }
        // A shown detail is the selection.
        self.set_selected_id(Some(detail.resource.id.clone()), cx);
        self.workflow.inspector.replace_detail(detail);
        self.write_inspector_pending(cx);
        if should_restore_draft {
            self.request_resource_edit_draft(window, cx);
        }
        self.request_head_origin(cx);
        // A Skill's Marketplace rows are read whenever its details are shown again.
        if let Some(resource_id) = self
            .selected_detail()
            .filter(|detail| detail.resource.kind == domain::resource::ResourceKind::Skill)
            .map(|detail| detail.resource.id.clone())
        {
            self.library
                .update(cx, |library, cx| library.load_publications(resource_id, cx));
        }
        cx.emit(ResourceRouteEvent::DetailLoaded);
        if let Some((pending_id, action)) = self.pending_row_open.take()
            && self
                .selected_detail()
                .is_some_and(|detail| detail.resource.id == pending_id)
        {
            match action {
                PendingRowOpen::Edit => {
                    self.update_resource_inspector(cx, |inspector, cx| {
                        inspector.start_editing(window, cx);
                    });
                }
                PendingRowOpen::VersionHistory => {
                    cx.emit(ResourceRouteEvent::ShowVersionHistory { select: None });
                }
            }
        }
    }

    /// Reads where the shown head came from, and how many versions there are, once per head.
    fn request_head_origin(&self, cx: &Context<Self>) {
        let Some(detail) = self.selected_detail() else {
            return;
        };
        if self
            .workflow
            .head_origin
            .as_ref()
            .is_some_and(|origin| origin.revision_id == detail.head_revision_id)
        {
            return;
        }
        let head = detail.head_revision_id.clone();
        let Some(receiver) = self.library.read(cx).request_handle().and_then(|handle| {
            handle.request_resource_revisions(
                detail.resource.id.clone(),
                super::version_history::VERSION_HISTORY_LIMIT,
            )
        }) else {
            return;
        };
        cx.spawn(async move |route, cx| {
            let Ok(revisions) = receiver.recv().await else {
                return;
            };
            let versions = revisions.len();
            let Some(revision) = revisions.into_iter().next() else {
                return;
            };
            let _ = route.update(cx, |route, cx| {
                let current = route
                    .selected_detail()
                    .map(|detail| &detail.head_revision_id);
                if current != Some(&head) || *revision.revision_id() != head {
                    return;
                }
                route.workflow.head_origin = Some(HeadOrigin {
                    revision_id: head,
                    origin: revision.origin().cloned(),
                    first_version: revision.parents.is_empty(),
                    created_at: chrono::DateTime::parse_from_rfc3339(
                        &revision.content().created_at,
                    )
                    .map_err(|_| revision.content().created_at.clone()),
                    versions,
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// The Versions fact for the shown Resource ("3 versions · changed 2m ago"), once read.
    pub(crate) fn versions_fact(&self) -> Option<String> {
        let head = self.workflow.shown_head_origin()?;
        let now = chrono::Local::now();
        let when = match &head.created_at {
            Ok(created) => super::version_history::parsed_version_date_label(*created, now),
            Err(raw) => super::version_history::version_date_label(raw, now),
        };
        Some(super::resource_presenters::versions_fact(
            head.versions,
            head.versions >= super::version_history::VERSION_HISTORY_LIMIT,
            &when,
        ))
    }

    /// The shown head's origin, whether it is the first version, and how long ago it was made,
    /// once read.
    pub(crate) fn head_origin(&self) -> Option<(&RevisionOrigin, bool, Option<String>)> {
        let head = self.workflow.shown_head_origin()?;
        let when = head.created_at.as_ref().ok().map(|created| {
            crate::routes::library::library_presenters::used_recency_label(
                created.timestamp_millis(),
            )
        });
        Some((head.origin.as_ref()?, head.first_version, when))
    }

    /// Starts an explicit single-resource hydration through the library coordinator.
    pub(crate) fn request_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resource_id) = self.selection.read(cx).selected_id().cloned() else {
            self.clear_detail(cx);
            return;
        };
        self.ensure_inspector_view(window, cx);
        self.library.update(cx, |library, _| {
            library
                .session_mut()
                .bind_resource_detail_query(&resource_id);
        });
        let detail_snapshot = self.selected_detail_snapshot(cx);
        let clean_cached_detail = detail_snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.state == desktop_app::query_state::QueryLoadState::Ready
        });
        if let Some(detail) = detail_snapshot.and_then(|snapshot| snapshot.data)
            && (self.workflow.inspector.detail() != Some(&*detail)
                || self.workflow.inspector.loading()
                || self.workflow.inspector.error().is_some())
        {
            self.replace_detail(detail, window, cx);
        }
        if clean_cached_detail
            && self
                .workflow
                .inspector
                .detail()
                .is_some_and(|detail| detail.resource.id == resource_id.as_str())
        {
            return;
        }
        if self.workflow.inspector.loading() {
            return;
        }
        let request = self
            .workflow
            .inspector
            .begin_request(self.active_route, Some(resource_id.as_str()));
        self.write_inspector_pending(cx);
        self.detail_busy_retry.cancel();
        self.detail_busy_answers = 0;
        let Some(resource_id) = request else {
            return;
        };
        if self.workflow.inspector.detail().is_none() {
            self.start_loading_delay(cx);
        }
        cx.notify();
        self.read_detail(resource_id, cx);
    }

    /// Asks the Library for `resource_id`'s detail, which the inspector waits for; when it
    /// cannot be asked, the wait ends in a failure.
    fn read_detail(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        if self
            .library
            .read(cx)
            .session()
            .subscription()
            .is_some_and(|subscription| subscription.request_resource(resource_id))
        {
            return;
        }
        self.finish_detail_error(
            "Item details are unavailable until the Library is ready".to_owned(),
            cx,
        );
    }

    /// The Library was busy reading `id`'s detail: the inspector keeps waiting and it is asked
    /// again after the next pause of [`BUSY_BACKOFF`], unless the selection moved on by then.
    /// `false` once every pause is spent, when busy is a failure like any other.
    fn retry_busy_detail(&mut self, id: &ResourceId, cx: &Context<Self>) -> bool {
        let Some(pause) = BUSY_BACKOFF.get(usize::from(self.detail_busy_answers)) else {
            return false;
        };
        self.detail_busy_answers = self.detail_busy_answers.saturating_add(1);
        let id = id.clone();
        self.detail_busy_retry
            .schedule(*pause, cx, move |this, cx| {
                if this.selected_id(cx) == Some(&id) && this.workflow.inspector.loading() {
                    this.read_detail(id, cx);
                }
            });
        true
    }

    /// The Library's cached detail snapshot for the Resource the window shows.
    fn selected_detail_snapshot(
        &self,
        cx: &App,
    ) -> Option<desktop_app::query_state::QuerySnapshot<Arc<ResourceDetail>>> {
        self.library.read(cx).session().resource_detail_snapshot()
    }

    /// Shows a delivered detail the inspector is still waiting for.
    fn receive_detail(
        &mut self,
        detail: Arc<ResourceDetail>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected_id(cx).map(ResourceId::as_str);
        if !self.workflow.inspector.accepts_result(
            detail.resource.id.as_str(),
            self.active_route,
            selected,
        ) {
            return;
        }
        self.replace_detail(detail, window, cx);
        cx.notify();
    }

    /// Applies a changed detail query for `id` when it is the selected Resource.
    pub(crate) fn receive_detail_query(
        &mut self,
        id: &ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_id(cx) != Some(id) {
            return;
        }
        let Some(snapshot) = self.selected_detail_snapshot(cx) else {
            return;
        };
        match snapshot.state {
            desktop_app::query_state::QueryLoadState::Ready => {
                if let Some(detail) = snapshot.data
                    && (self.workflow.inspector.loading()
                        || self.workflow.inspector.detail() != Some(&*detail)
                        || self.workflow.inspector.error().is_some())
                {
                    self.workflow
                        .inspector
                        .begin_request(self.active_route, Some(id.as_str()));
                    self.write_inspector_pending(cx);
                    self.receive_detail(detail, window, cx);
                }
            }
            desktop_app::query_state::QueryLoadState::Failed
            | desktop_app::query_state::QueryLoadState::RefreshFailed => {
                if let Some(message) = snapshot.error {
                    if matches!(message, SupervisorError::Request(RequestError::Busy { .. }))
                        && self.workflow.inspector.loading()
                        && self.retry_busy_detail(id, cx)
                    {
                        return;
                    }
                    tracing::warn!(error = %message, "resource detail read failed");
                    cx.emit(ResourceRouteEvent::DetailFailed {
                        resource_id: id.clone(),
                    });
                    self.finish_detail_error(
                        crate::presenters::supervisor_error_message(&message),
                        cx,
                    );
                }
            }
            // Neither state has a read in flight: a change retired the read the inspector waits
            // for, and with automatic work paused nothing reads it again. Ask again.
            desktop_app::query_state::QueryLoadState::Stale
            | desktop_app::query_state::QueryLoadState::NeverLoaded
                if self.workflow.inspector.loading() =>
            {
                self.read_detail(id.clone(), cx);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "resource_route_tests.rs"]
mod tests;
