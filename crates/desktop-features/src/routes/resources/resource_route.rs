//! The Resources route entity: the selected Resource's inspector, its detail delivery, the
//! selection its panes observe, and the inline inspector edit and save workflow.
//!
//! The route owns its view, which lays out the collection and detail panes; the shell places
//! that view. The route follows the Library session itself (detail queries, accepted pages, a
//! detached subscription, an added project), applies its collection's paging and filter
//! requests, owns query resets, deletion, and the version history shown in place of the details,
//! and writes the [`Selection`] its panes observe. It reports [`ResourceRouteEvent`]s: a loaded or
//! failed detail, which a proposal review in the editor sheet and a file on the Instructions page
//! wait on, and the detail pane's close and the version history's opening and leaving, which the
//! shell records in navigation history.

use std::sync::Arc;

use crate::busy_backoff::BusyRetry;
use crate::debounce::Debounced;
use crate::routes::library::library_collection_view::{
    ResourceCollectionEvent, ResourceCollectionView, ResourceRowAction,
};
use crate::routes::library::library_presenters::RowFix;
use crate::routes::library::library_projection::{
    KindFilter, global_instruction_summaries_from_read_model,
};
use crate::routes::library::library_route::project_library_route_resources;
use crate::routes::library::library_route::{LibraryRoute, LibraryRouteEvent};
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::query_observation::{Observed, observe};
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::resource_inspector::{ResourceInspectorEvent, ResourceInspectorView};
use crate::routes::resources::resource_presenters::{
    PluginCopyRemoval, PluginUninstall, resource_local_path, resource_row_local_path,
};
use crate::routes::resources::resource_route_view::ResourceRouteView;
use crate::routes::resources::selection::Selection;
use crate::routes::resources::version_history::{VersionHistory, VersionHistoryEvent};
use crate::routes::resources::version_picker::{VersionPicker, VersionPickerFact};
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
use engine::read_models::ResourceDetail;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EventEmitter, Focusable as _,
    Subscription, Window,
};
use gpui_component::WindowExt as _;

#[path = "resource_delete.rs"]
pub(crate) mod delete;
#[path = "resource_detail_view.rs"]
pub(crate) mod detail_view;
#[path = "resource_edit_controller.rs"]
mod edit_controller;
#[path = "resource_plugin_uninstall.rs"]
mod plugin_uninstall;
#[path = "resource_tags.rs"]
mod tags;
#[path = "resource_turn_off.rs"]
pub(crate) mod turn_off;
#[path = "resource_version_restore.rs"]
pub(crate) mod version_restore;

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
    AwaitingRename,
    Saving,
    SavingWithQueuedCommit,
    Discarding,
    Error,
    Conflict,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CommitHold {
    #[default]
    None,
    AwaitingRename {
        session_id: uuid::Uuid,
    },
    Queued,
    ConfirmingDiscard {
        session_id: uuid::Uuid,
    },
    Discarding {
        session_id: uuid::Uuid,
    },
}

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
    /// Kept beside the digest: a page change clears the shown detail before the edit is left.
    kind: Option<domain::resource::ResourceKind>,
    drafts: DraftTracker,
    hold: CommitHold,
    left: Vec<LeftEdit>,
    draft_write: Debounced,
    notice_window: Option<AnyWindowHandle>,
}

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

    const fn discard_pending(&self) -> bool {
        matches!(
            self.hold,
            CommitHold::ConfirmingDiscard { .. } | CommitHold::Discarding { .. }
        )
    }

    fn leaving_keeps(&self) -> (bool, bool) {
        match self.hold {
            CommitHold::Discarding { .. } => (false, false),
            // Moving on is not Save: the edit waits as a draft, offered when the item opens again.
            CommitHold::None => (
                true,
                // Typed while a save was running: it goes with that save, whose draft is cleared.
                self.session
                    .as_ref()
                    .is_some_and(ResourceEditSession::is_saving),
            ),
            CommitHold::ConfirmingDiscard { .. } => (true, false),
            // Save was pressed and is not done.
            CommitHold::AwaitingRename { .. } | CommitHold::Queued => (true, true),
        }
    }

    fn left_status(&self) -> (bool, bool) {
        let saving = self.left.iter().any(|left| left.session.is_saving());
        let waiting = self
            .left
            .iter()
            .any(|left| matches!(left.hold, CommitHold::AwaitingRename { .. }));
        (waiting, saving)
    }

    const fn await_rename(&mut self) {
        if let Some(session) = &self.session {
            self.hold = CommitHold::AwaitingRename {
                session_id: session.session_id(),
            };
        }
    }

    fn finish_rename(&mut self, session_id: uuid::Uuid) -> bool {
        if self.hold != (CommitHold::AwaitingRename { session_id }) {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

    fn take_left_rename(&mut self, session_id: uuid::Uuid) -> Option<LeftEdit> {
        let index = self
            .left
            .iter()
            .position(|left| left.hold == (CommitHold::AwaitingRename { session_id }))?;
        let mut left = self.left.swap_remove(index);
        left.hold = CommitHold::None;
        Some(left)
    }

    fn take_left_owner(&mut self, request: &SaveRequest) -> Option<LeftEdit> {
        let index = self
            .left
            .iter()
            .position(|left| left.session.owns(request))?;
        Some(self.left.swap_remove(index))
    }

    fn keep_left(&mut self, left: LeftEdit) {
        self.left.push(left);
    }

    const fn queue_commit(&mut self) {
        self.hold = CommitHold::Queued;
    }

    fn take_queued(&mut self) -> bool {
        if self.hold != CommitHold::Queued {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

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

    fn end_discard(&mut self, session_id: uuid::Uuid) -> bool {
        if self.hold != (CommitHold::Discarding { session_id }) {
            return false;
        }
        self.hold = CommitHold::None;
        true
    }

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

    fn reset_all(&mut self) {
        self.left.clear();
        self.reset();
    }

    fn reset(&mut self) {
        self.session = None;
        self.draft_id = None;
        self.base_bundle_digest = None;
        self.kind = None;
        self.drafts = DraftTracker::default();
        self.hold = CommitHold::None;
        self.draft_write.cancel();
    }
}

struct HeadOrigin {
    revision_id: RevisionId,
    origin: Option<RevisionOrigin>,
    first_version: bool,
    created_at: Result<chrono::DateTime<chrono::FixedOffset>, String>,
    /// Published revisions read, up to one read of the history.
    versions: usize,
    /// Versions among them, each counted once ([`super::version_picker::name_versions`]).
    distinct: usize,
    /// The version in use as the picker names it: its number, and when it was made.
    in_use_number: Option<usize>,
    in_use_created_at: Result<chrono::DateTime<chrono::FixedOffset>, String>,
}

struct InspectorWorkflow {
    inspector: ResourceInspectorSession,
    edit: ResourceInspectorEditRoute,
    head_origin: Option<HeadOrigin>,
    /// The current version whose `head_origin` couldn't be read, after every retry.
    head_origin_unread: Option<domain::identifiers::RevisionId>,
}

impl InspectorWorkflow {
    fn new(route: Route) -> Self {
        Self {
            inspector: ResourceInspectorSession::new(route),
            edit: ResourceInspectorEditRoute::default(),
            head_origin: None,
            head_origin_unread: None,
        }
    }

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
            self.edit.kind = Some(detail.resource.kind);
        }
        (sync_inputs, should_restore_draft)
    }

    fn clear_selection(&mut self) {
        self.inspector.clear_detail();
        self.edit.leave();
        self.head_origin = None;
        self.head_origin_unread = None;
    }

    fn move_to_next(&mut self) {
        self.inspector.move_to_next();
        self.edit.leave();
    }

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceRouteEvent {
    DetailLoaded,
    DetailFailed {
        resource_id: ResourceId,
    },
    CloseDetails,
    ShowVersionHistory {
        select: Option<RevisionId>,
    },
    ShowWaitingUpdate,
    LeaveVersionHistory,
    DeletionsEnded,
    ManageHarnesses,
    /// Settings → Sources, where a source is updated.
    ShowSources,
    ShowProject(String),
    OpenEvalSheet(ResourceId),
    SeeEvalCases(ResourceId),
    /// Version history's Open in Evals or Review in Evals: the skill on the Evals page.
    OpenInEvals(ResourceId),
    OpenResource(ResourceId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingRowOpen {
    Edit,
    VersionHistory,
}

pub(crate) struct ResourceRoute {
    workflow: InspectorWorkflow,
    active_route: Route,
    saves_suspended: bool,
    selection: Entity<Selection>,
    inspector_view: Option<Entity<ResourceInspectorView>>,
    version_history: Entity<VersionHistory>,
    /// The Versions fact's menu and the version previewed in the details.
    version_picker: Entity<VersionPicker>,
    collection_view: Entity<ResourceCollectionView>,
    view: Entity<ResourceRouteView>,
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    settings_route: Entity<SettingsRoute>,
    mutation_state: Entity<MutationState>,
    plugin_copy_removal: Option<PluginCopyRemoval>,
    plugin_uninstall: Option<PluginUninstall>,
    pub(crate) delete_sheet: Entity<delete::sheet::DeleteSheet>,
    awaiting_listing: Option<ResourceId>,
    pending_row_open: Option<(ResourceId, PendingRowOpen)>,
    detail_busy_retry: BusyRetry,
    head_origin_retry: BusyRetry,
    loading_delay: Debounced,
    subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceRouteEvent> for ResourceRoute {}

impl ResourceRoute {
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
        let version_picker = cx.new(|_| VersionPicker::new(library.clone()));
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
                |this, history, event, window, cx| match event {
                    VersionHistoryEvent::UseVersion => this.use_selected_version(window, cx),
                    VersionHistoryEvent::AllowPermissions => {
                        this.allow_permissions_from_history(window, cx);
                    }
                    VersionHistoryEvent::OpenInEvals => {
                        if let Some(resource_id) = history.read(cx).resource_id().cloned() {
                            cx.emit(ResourceRouteEvent::OpenInEvals(resource_id));
                        }
                    }
                },
            ),
        ];
        Self {
            workflow: InspectorWorkflow::new(Route::Skills),
            active_route: route,
            saves_suspended: false,
            selection,
            inspector_view: None,
            version_history,
            version_picker,
            collection_view,
            view,
            library,
            library_route,
            settings_route,
            mutation_state,
            plugin_copy_removal: None,
            plugin_uninstall: None,
            delete_sheet: cx.new(|_| delete::sheet::DeleteSheet::default()),
            awaiting_listing: None,
            pending_row_open: None,
            detail_busy_retry: BusyRetry::default(),
            head_origin_retry: BusyRetry::default(),
            loading_delay: Debounced::default(),
            subscriptions,
        }
    }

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
            LibrarySessionEvent::StatusUpdated => self.drop_vanished_tag_filter(cx),
            LibrarySessionEvent::Query(_) => {}
        }
    }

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
                self.turn_off_resources(
                    targets,
                    turn_off::Switch::turning_on(turn_on),
                    turn_off::Announce::Always,
                    window,
                    cx,
                );
            }
            ResourceCollectionEvent::TagFilter(filter) => {
                self.set_tag_filter(filter.clone(), cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::RemoveSourceFilter => {
                self.set_source_filter(None, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::NotSyncedFilter(only) => {
                self.set_not_synced(*only, cx);
                self.focus_collection(window, cx);
            }
            ResourceCollectionEvent::RowFix(fix) => self.fix_row(fix, window, cx),
            ResourceCollectionEvent::TagSelected { tag, add } => {
                self.tag_selected(tag, *add, window, cx);
            }
            ResourceCollectionEvent::RowAction(action) => {
                self.handle_row_action(action, window, cx);
            }
            ResourceCollectionEvent::Select { .. }
            | ResourceCollectionEvent::Navigate { .. }
            | ResourceCollectionEvent::KindFilter(_)
            | ResourceCollectionEvent::HarnessFilter(_)
            | ResourceCollectionEvent::Create(_) => {}
        }
    }

    fn fix_row(&self, fix: &RowFix, window: &mut Window, cx: &mut Context<Self>) {
        match fix {
            RowFix::Use { mutation, .. } => {
                self.submit_target_choices(vec![mutation.as_ref().clone()], window, cx);
            }
            RowFix::DeleteDuplicate {
                resource_id,
                name,
                kind,
            } => self.request_source_deletion(
                vec![delete::SourceMemberTarget {
                    resource_id: resource_id.clone(),
                    name: name.clone(),
                    kind: *kind,
                }],
                None,
                window,
                cx,
            ),
            // Opens the details, as the row itself does.
            RowFix::Review => {}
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
            ResourceRowAction::CopyInvocation { command } => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.clone()));
                window.push_notification(
                    gpui_component::notification::Notification::success(format!(
                        "Copied {command}"
                    )),
                    cx,
                );
            }
            ResourceRowAction::SetOff { target, turn_on } => {
                self.turn_off_resources(
                    vec![target.clone()],
                    turn_off::Switch::turning_on(*turn_on),
                    turn_off::Announce::Always,
                    window,
                    cx,
                );
            }
            ResourceRowAction::Tag { resource_id, name } => {
                self.open_row_tag_dialog(resource_id.clone(), name, window, cx);
            }
            ResourceRowAction::Share(skill) => {
                let library = self.library.clone();
                let skill = skill.clone();
                window.defer(cx, move |window, cx| {
                    let publish = library.read(cx).publish().clone();
                    publish.update(cx, |publish, cx| publish.open_share(skill, window, cx));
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

    pub(crate) fn focus_collection(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.library_route.focus_handle(cx).focus(window, cx);
    }

    pub(crate) const fn active_route(&self) -> Route {
        self.active_route
    }

    pub(crate) fn reset_query(&mut self, cx: &mut Context<Self>) {
        self.select(None, cx);
        self.set_inspector_visible(false, cx);
        self.clear_detail(cx);
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
    }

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

    pub(crate) fn set_kind_filter(&mut self, filter: KindFilter, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().kind_filter == filter {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_kind_filter(filter);
        });
        self.reset_query(cx);
    }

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

    pub(crate) fn set_only_off(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().only_off == value {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_only_off(value);
        });
        self.reset_query(cx);
    }

    pub(crate) fn set_source_filter(
        &mut self,
        filter: Option<crate::routes::library::library_route::SourceFilter>,
        cx: &mut Context<Self>,
    ) {
        if self.library_route.read(cx).model().source_filter == filter {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_source_filter(filter);
        });
        self.reset_query(cx);
    }

    fn set_not_synced(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.library_route.read(cx).model().not_synced == value {
            return;
        }
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_not_synced(value);
        });
        self.reset_query(cx);
    }

    pub(crate) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (unchanged, search) = {
            let model = self.library_route.read(cx).model();
            // The kind is the page (or a Project's tab), not a filter: it stays.
            (
                model.harness_filter.is_none()
                    && !model.only_off
                    && model.tag_filter.is_none()
                    && model.source_filter.is_none()
                    && !model.not_synced,
                model.search.clone(),
            )
        };
        let filters_changed = !unchanged || !search.read(cx).value().is_empty();
        if !unchanged {
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                route.set_harness_filter(None);
                route.set_only_off(false);
                route.set_tag_filter(None);
                route.set_source_filter(None);
                route.set_not_synced(false);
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

    /// Keeps the selection only while the accepted page still lists it. The Library page never
    /// lists a global instruction, so one selected on the Instructions or Harnesses page stays.
    fn reconcile_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected_id_cloned(cx);
        let shows_instructions = match self.active_route {
            Route::Instructions => true,
            Route::Settings => self.settings_route.read(cx).page() == SettingsPage::Harnesses,
            _ => false,
        };
        let mut revealed = None;
        let selected_resource_id = {
            let route = self.library_route.read(cx);
            let view = project_library_route_resources(route, cx);
            let selected_global_instruction = shows_instructions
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
            } else if let Some(page) = view.page.as_ref() {
                let listed = selected
                    .as_ref()
                    .is_some_and(|selected| page.entries.iter().any(|entry| &entry.id == selected));
                if listed {
                    revealed = self.awaiting_listing.take();
                }
                let inspected_off = self
                    .selection
                    .read(cx)
                    .inspector_visible()
                    .then(|| {
                        let selected = selected.as_ref()?;
                        match route.pending_changes().expected(selected, None) {
                            Some(desktop_app::pending_changes::Expected::Deleted) => None,
                            Some(desktop_app::pending_changes::Expected::Off(off)) => Some(off),
                            _ => self
                                .selected_detail()
                                .filter(|detail| &detail.resource.id == selected)
                                .map(|detail| detail.off),
                        }
                    })
                    .flatten();
                let filtered_by_off = matches!(
                    (page.off_filter, inspected_off),
                    (engine::queries::ResourceOffFilter::OnlyOn, Some(true))
                        | (engine::queries::ResourceOffFilter::OnlyOff, Some(false))
                );
                selected.filter(|selected| {
                    listed || self.awaiting_listing.as_ref() == Some(selected) || filtered_by_off
                })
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
            let shown = project_library_route_resources(self.library_route.read(cx), cx)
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

    #[cfg(test)]
    pub(crate) const fn version_picker(&self) -> &Entity<VersionPicker> {
        &self.version_picker
    }

    pub(crate) const fn view(&self) -> &Entity<ResourceRouteView> {
        &self.view
    }

    #[cfg(test)]
    pub(crate) const fn inspector_view(&self) -> Option<&Entity<ResourceInspectorView>> {
        self.inspector_view.as_ref()
    }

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

    pub(crate) const fn plugin_copy_removal(&self) -> Option<&PluginCopyRemoval> {
        self.plugin_copy_removal.as_ref()
    }

    pub(crate) const fn plugin_uninstall(&self) -> Option<&PluginUninstall> {
        self.plugin_uninstall.as_ref()
    }

    pub(crate) fn set_plugin_copy_removal(
        &mut self,
        removal: Option<PluginCopyRemoval>,
        cx: &mut Context<Self>,
    ) {
        self.plugin_copy_removal = removal;
        cx.notify();
    }

    pub(crate) fn selected_detail(&self) -> Option<&ResourceDetail> {
        self.workflow.inspector.detail()
    }

    pub(crate) const fn edit_session(&self) -> Option<&ResourceEditSession> {
        self.workflow.edit.session.as_ref()
    }

    pub(crate) fn inline_edit_status(&self) -> Option<InlineEditStatus> {
        self.workflow.edit.status()
    }

    pub(crate) fn left_edit_status(&self) -> (bool, bool) {
        self.workflow.edit.left_status()
    }

    pub(crate) fn draft_identity(&self) -> Option<(ResourceId, DraftId)> {
        Some((
            self.workflow.edit.session.as_ref()?.resource_id().clone(),
            self.workflow.edit.draft_id.clone()?,
        ))
    }

    pub(crate) const fn suspend_saves(&mut self) {
        self.saves_suspended = true;
    }

    pub(crate) fn resume_saves(&mut self, resume: bool, cx: &mut Context<Self>) {
        self.saves_suspended = false;
        if resume {
            self.resource_edit_state_changed(false, cx);
        }
    }

    pub(crate) fn cancel_draft_work(&mut self) {
        self.workflow.edit.draft_write.cancel();
    }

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

    pub(crate) fn select_saved(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        self.select(Some(resource_id.clone()), cx);
        self.awaiting_listing = Some(resource_id);
    }

    pub(crate) fn clear_detail(&mut self, cx: &mut Context<Self>) {
        self.workflow.inspector.clear_detail();
        let session = self.library.read(cx).session().clone();
        session.update(cx, |session, _| session.unbind_resource_detail_query());
        self.loading_delay.cancel();
        self.write_inspector_pending(cx);
        self.update_resource_inspector(cx, ResourceInspectorView::clear_detail);
    }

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

    pub(crate) fn reset_for_library_switch(&mut self, cx: &mut Context<Self>) {
        self.pending_row_open = None;
        self.end_selecting(cx);
        self.abandon_plugin_copy_removals(cx);
        self.set_plugin_uninstall(None, cx);
        self.workflow.clear_selection();
        self.loading_delay.cancel();
        self.workflow.edit.reset_all();
        self.close_sub_views(cx);
        self.set_selected_id(None, cx);
        self.write_inspector_pending(cx);
        cx.notify();
    }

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
        self.drop_settled_uninstall(cx);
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
            let publish = self.library.read(cx).publish().clone();
            publish.update(cx, |publish, cx| publish.load_publications(resource_id, cx));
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

    fn request_head_origin(&mut self, cx: &mut Context<Self>) {
        self.head_origin_retry.reset();
        self.read_head_origin(cx);
    }

    /// Asked again after each pause a busy Library gets; then the Versions fact only opens the
    /// history, without a count.
    fn head_origin_failed(
        &mut self,
        head: &domain::identifiers::RevisionId,
        cx: &mut Context<Self>,
    ) {
        if self
            .selected_detail()
            .is_none_or(|detail| detail.head_revision_id != *head)
        {
            return;
        }
        if !self.head_origin_retry.schedule(cx, Self::read_head_origin) {
            self.workflow.head_origin_unread = Some(head.clone());
            cx.notify();
        }
    }

    fn read_head_origin(&mut self, cx: &mut Context<Self>) {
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
        let Some(receiver) = self.library.read(cx).request_handle(cx).and_then(|handle| {
            handle.request_resource_revisions(
                detail.resource.id.clone(),
                super::version_history::VERSION_HISTORY_LIMIT,
            )
        }) else {
            self.head_origin_failed(&head, cx);
            return;
        };
        cx.spawn(async move |route, cx| {
            let Ok(revisions) = receiver.recv().await else {
                let _ = route.update(cx, |route, cx| route.head_origin_failed(&head, cx));
                return;
            };
            let versions = revisions.len();
            let published: Vec<&domain::revision::ResourceRevision> = revisions.iter().collect();
            let names = super::version_picker::name_versions(
                &published,
                super::version_picker::exact_count(versions).is_some(),
            );
            let (Some(revision), Some(in_use)) = (revisions.first(), names.first()) else {
                return;
            };
            let parse = |created_at: &str| {
                chrono::DateTime::parse_from_rfc3339(created_at).map_err(|_| created_at.to_owned())
            };
            let head_origin = HeadOrigin {
                revision_id: head.clone(),
                origin: revision.origin().cloned(),
                first_version: revision.parents.is_empty(),
                created_at: parse(&revision.content().created_at),
                versions,
                distinct: names
                    .iter()
                    .enumerate()
                    .filter(|(index, name)| name.shows_as == *index)
                    .count(),
                in_use_number: in_use.number,
                in_use_created_at: parse(&published[in_use.shows_as].created_at),
            };
            let _ = route.update(cx, |route, cx| {
                let current = route
                    .selected_detail()
                    .map(|detail| &detail.head_revision_id);
                if current != Some(&head) || head_origin.revision_id != *revision.revision_id() {
                    return;
                }
                route.workflow.head_origin = Some(head_origin);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn versions_fact(&self, cx: &App) -> Option<String> {
        let Some(head) = self.workflow.shown_head_origin() else {
            let unread = self.workflow.head_origin_unread.as_ref()?;
            return self
                .selected_detail()
                .is_some_and(|detail| detail.head_revision_id == *unread)
                .then(|| detail_view::VERSION_HISTORY_LABEL.to_owned());
        };
        let saved_copies = self
            .selected_detail()
            .map_or(0, |detail| detail.recent_saved_copies.len());
        let now = crate::features::relative_time::local_now(cx);
        let when = match &head.created_at {
            Ok(created) => super::version_history::parsed_version_date_label(*created, now),
            Err(raw) => super::version_history::version_date_label(raw, now),
        };
        Some(super::resource_presenters::versions_fact(
            head.distinct,
            head.versions >= super::version_history::VERSION_HISTORY_LIMIT,
            saved_copies,
            &when,
        ))
    }

    /// The Versions fact as a picker, once the shown Resource has two or more published
    /// versions: it names the version in use.
    pub(crate) fn version_picker_fact(&self, cx: &App) -> Option<VersionPickerFact> {
        let head = self.workflow.shown_head_origin()?;
        if head.distinct < 2 {
            return None;
        }
        let now = crate::features::relative_time::local_now(cx);
        let time = match &head.in_use_created_at {
            Ok(created) => super::version_history::parsed_version_time_label(*created, now),
            Err(raw) => super::version_history::version_time_label(raw, now),
        };
        let label = super::version_picker::trigger_label(head.in_use_number, &time);
        Some(VersionPickerFact {
            label: label.into(),
            picker: self.version_picker.clone(),
        })
    }

    /// The number of published versions the shown Resource has, when the count is whole.
    pub(crate) fn exact_version_count(&self) -> Option<usize> {
        self.workflow
            .shown_head_origin()
            .and_then(|head| super::version_picker::exact_count(head.versions))
    }

    pub(crate) fn head_origin(
        &self,
        now_ms: i64,
    ) -> Option<(&RevisionOrigin, bool, Option<String>)> {
        let head = self.workflow.shown_head_origin()?;
        let when = head.created_at.as_ref().ok().map(|created| {
            crate::features::relative_time::ago(
                created.timestamp_millis(),
                now_ms,
                crate::features::relative_time::AgoStyle::Short,
            )
        });
        Some((head.origin.as_ref()?, head.first_version, when))
    }

    pub(crate) fn request_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resource_id) = self.selection.read(cx).selected_id().cloned() else {
            self.clear_detail(cx);
            return;
        };
        self.ensure_inspector_view(window, cx);
        let session = self.library.read(cx).session().clone();
        session.update(cx, |session, _| {
            session.bind_resource_detail_query(&resource_id);
        });
        let detail_snapshot = self.selected_detail_snapshot(cx);
        let clean_cached_detail = detail_snapshot
            .as_ref()
            .is_some_and(desktop_app::query_state::QuerySnapshot::is_ready);
        if let Some(detail) =
            detail_snapshot.and_then(desktop_app::query_state::QuerySnapshot::into_data)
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
        self.detail_busy_retry.reset();
        let Some(resource_id) = request else {
            return;
        };
        if self.workflow.inspector.detail().is_none() {
            self.start_loading_delay(cx);
        }
        cx.notify();
        self.read_detail(resource_id, cx);
    }

    pub(crate) const fn detail_loading(&self) -> bool {
        self.workflow.inspector.loading()
    }

    /// Asks the Library for `resource_id`'s detail, which the inspector waits for; when it
    /// cannot be asked, the wait ends in a failure.
    fn read_detail(&mut self, resource_id: ResourceId, cx: &mut Context<Self>) {
        if self
            .library
            .read(cx)
            .session()
            .read(cx)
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

    fn retry_busy_detail(&mut self, id: &ResourceId, cx: &Context<Self>) -> bool {
        let id = id.clone();
        self.detail_busy_retry.schedule(cx, move |this, cx| {
            if this.selected_id(cx) == Some(&id) && this.workflow.inspector.loading() {
                this.read_detail(id, cx);
            }
        })
    }

    fn selected_detail_snapshot(
        &self,
        cx: &App,
    ) -> Option<desktop_app::query_state::QuerySnapshot<Arc<ResourceDetail>>> {
        self.library
            .read(cx)
            .session()
            .read(cx)
            .resource_detail_snapshot()
    }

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
        match observe(snapshot) {
            Observed::Ready(detail) => {
                if self.workflow.inspector.loading()
                    || self.workflow.inspector.detail() != Some(&*detail)
                    || self.workflow.inspector.error().is_some()
                {
                    self.workflow
                        .inspector
                        .begin_request(self.active_route, Some(id.as_str()));
                    self.write_inspector_pending(cx);
                    self.receive_detail(detail, window, cx);
                }
            }
            Observed::Busy { .. }
                if self.workflow.inspector.loading() && self.retry_busy_detail(id, cx) => {}
            Observed::Busy { error: message, .. } | Observed::Failed { error: message, .. } => {
                tracing::warn!(error = %message, "resource detail read failed");
                cx.emit(ResourceRouteEvent::DetailFailed {
                    resource_id: id.clone(),
                });
                self.finish_detail_error(crate::presenters::supervisor_error_message(&message), cx);
            }
            // No read is pending: a change retired the read the inspector waits for, and with
            // automatic work paused nothing reads it again. Ask again.
            Observed::NeedsRead(_) if self.workflow.inspector.loading() => {
                self.read_detail(id.clone(), cx);
            }
            Observed::NeedsRead(_) | Observed::Waiting(_) => {}
        }
    }
}

#[cfg(test)]
#[path = "resource_route_tests.rs"]
mod tests;
