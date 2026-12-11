use domain::identifiers::ProjectId;
use domain::library::Project;
use domain::prompt_context::{ContextCollection, ContextDocument};
use engine::contexts::{ContextCollectionPage, ContextMutation, ProjectChange, RenderedContext};
use engine::errors::FailureClass;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::busy_backoff::{BusyRetry, is_busy};
use crate::features::collection_route::{
    AuthoredNoun, PaneLayout, StackedPane, authoring_completion_message,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::paged_query_collection::{PageUpdate, PagedQueryCollection};
use crate::routes::resource_editor::controller::confirm_discard_changes;
use desktop_app::agent_setup::McpClient;
use desktop_app::content_authoring::{AuthoringCompletion, ContextAuthoringSession};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::paged_collection::PageAcceptance;
use desktop_app::query_state::QuerySnapshot;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_app::workspace_selection::WorkspaceSelection;
use desktop_ui::primitives::copy::CopiedFeedback;
use desktop_ui::primitives::window_drag::WindowDrag;

pub(crate) const CONTEXT_LIST_CONTEXT: &str = "ContextList";

const CONTEXT_PAGE_SIZE: usize = 128;

const NOTE_NOUN: AuthoredNoun = AuthoredNoun {
    item: "note",
    access: "Context",
};

pub(crate) const NOTE_OPEN_FAILED: &str = "Couldn’t open this note.";
pub(crate) const NOTE_REFRESH_FAILED: &str = "Couldn’t refresh this note.";
pub(crate) const CONTEXT_COPY_FAILED: &str = "Couldn’t copy this context.";

/// What a person types in `client` to load the Context `slug`, served as a Kitling MCP prompt.
pub(crate) fn load_command(client: McpClient, slug: &str) -> Option<String> {
    client.prompt_command(&format!(
        "{}{slug}",
        domain::prompt_context::CONTEXT_PROMPT_PREFIX
    ))
}

pub(crate) fn load_words(title: &str) -> String {
    format!("Load my Kitling context ‘{title}’")
}

pub(crate) const SAVE_CONTEXT_REQUEST: &str = "Save this session as a Kitling context";

pub(crate) const SAVE_CONTEXT_LEAD: &str = "End a good AI session by asking";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NoteRow {
    pub(crate) path: String,
    pub(crate) name: String,
    pub(crate) document_id: Option<String>,
    pub(crate) token_count: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FileRow {
    pub(crate) path: String,
    pub(crate) file_id: Option<String>,
    pub(crate) token_count: u64,
    pub(crate) status: Option<domain::prompt_context::ContextFileStatus>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DetailFailure {
    Load,
    Refresh,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Copied {
    Context,
    Command,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContextViewEvent {
    OpenChanged,
}

/// Contexts: the list of Contexts beside the open one, whose notes and files load into a
/// session, and the note being edited.
///
/// The view owns only presentation state. Library commands run through process-owned coordination
/// and are admitted back into the entity on the foreground GPUI lane.
pub struct ContextView {
    data_root: Option<PathBuf>,
    query: Entity<InputState>,
    document_body: Entity<TextareaState>,
    panel_sizes: Entity<gpui_component::resizable::ResizableState>,
    list_scroll: UniformListScrollHandle,
    pub(super) window_drag: WindowDrag,
    list_focus_handle: FocusHandle,
    detail_title_focus: FocusHandle,
    empty_action_focus: FocusHandle,
    list_focus_index: Option<usize>,
    collections: PagedQueryCollection<ContextCollectionPage>,
    visible: Vec<usize>,
    workspace: WorkspaceSelection,
    projects: Vec<Project>,
    selected_collection_id: Option<String>,
    /// The Contexts deleted from this Library, here or (once a read answered not found)
    /// elsewhere. A re-read that fails keeps rows naming them, so they are left out of the list
    /// rather than listed or opened again.
    deleted_collections: HashSet<String>,
    pane_layout: PaneLayout,
    stacked_pane: StackedPane,
    detail: Option<Arc<ContextCollection>>,
    detail_failure: Option<DetailFailure>,
    detail_busy: BusyRetry,
    copy_busy: BusyRetry,
    document_busy: BusyRetry,
    rendered: Option<Arc<RenderedContext>>,
    /// The open Context's note rows, sorted by path; rebuilt only when `detail` changes, so a
    /// render (one per keystroke in the note editor) reads them as they are.
    note_rows: Vec<NoteRow>,
    /// The open Context's file rows with their render status, sorted by path; rebuilt only when
    /// `detail` or `rendered` changes.
    file_rows: Vec<FileRow>,
    selected_document_id: Option<String>,
    authoring: ContextAuthoringSession,
    mutating: bool,
    error: Option<SharedString>,
    save_task: Option<Task<()>>,
    mutation_task: Option<Task<()>>,
    document_key: Option<LibraryQueryKey>,
    pending_copy: bool,
    copied: CopiedFeedback<Copied>,
    import_task: Option<Task<()>>,
    /// The harnesses whose load command the page offers, the first on the toolbar.
    prompt_clients: Vec<McpClient>,
    harness_read: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl ContextView {
    fn receive_context_query(
        &mut self,
        key: &LibraryQueryKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let update = self.collections.receive_update(key);
        self.collections_changed(update, window, cx);
        let Some(handle) = self.collections.request_handle().cloned() else {
            return;
        };
        match key {
            LibraryQueryKey::ContextCollectionDetail(id)
                if self.selected_collection_id.as_deref() == Some(id.as_str()) =>
            {
                if let Some(snapshot) = handle.snapshot::<ContextCollection>(key) {
                    self.receive_collection_detail_snapshot(id, &handle, snapshot, cx);
                }
            }
            LibraryQueryKey::ContextRendered(id)
                if self.selected_collection_id.as_deref() == Some(id.as_str()) =>
            {
                if let Some(snapshot) = handle.snapshot::<RenderedContext>(key) {
                    self.receive_rendered_snapshot(id, &handle, snapshot, cx);
                }
            }
            LibraryQueryKey::ContextDocument(id)
                if self.document_key.as_ref() == Some(key)
                    && self.selected_document_id.as_deref() == Some(id.as_str())
                    && self.authoring.can_refresh() =>
            {
                if let Some(snapshot) = handle.snapshot::<ContextDocument>(key) {
                    self.receive_document_snapshot(id, snapshot, window, cx);
                }
            }
            _ => {}
        }
    }

    fn receive_collection_detail_snapshot(
        &mut self,
        id: &str,
        handle: &LibraryRequestHandle,
        snapshot: QuerySnapshot<Arc<ContextCollection>>,
        cx: &mut Context<Self>,
    ) {
        if snapshot.needs_read() {
            self.read_detail(id, handle, cx);
        }
        match snapshot {
            QuerySnapshot::Failed { error, .. } => {
                if is_busy(&error) {
                    self.detail_busy(id, cx);
                } else if matches!(error.failure_class(), FailureClass::NotFound)
                    && self.pending_edits_message().is_none()
                {
                    // Deleted elsewhere, so this page never saw it go: it closes as a
                    // delete here closes it. A note with edits stays open instead.
                    self.forget_deleted_collection(id.to_owned());
                    cx.emit(ContextViewEvent::OpenChanged);
                } else {
                    tracing::warn!(%error, "the chosen Context could not be read");
                    self.fail_detail();
                }
            }
            QuerySnapshot::Ready(detail)
            | QuerySnapshot::Loading {
                retained: Some(detail),
            }
            | QuerySnapshot::Stale {
                retained: Some(detail),
            } => {
                self.detail_failure = None;
                self.detail_busy.reset();
                self.set_detail(Some(detail));
            }
            QuerySnapshot::Unrequested
            | QuerySnapshot::Loading { retained: None }
            | QuerySnapshot::Stale { retained: None } => {}
        }
        cx.notify();
    }

    fn receive_rendered_snapshot(
        &mut self,
        id: &str,
        handle: &LibraryRequestHandle,
        snapshot: QuerySnapshot<Arc<RenderedContext>>,
        cx: &mut Context<Self>,
    ) {
        if snapshot.needs_read() && !handle.request_context_render(id.to_owned()) {
            self.copy_busy_or_fail(cx);
        }
        match snapshot {
            QuerySnapshot::Failed { retained, error } => {
                // A copy whose render failed ends here, so no later render copies unasked.
                if self.pending_copy {
                    if is_busy(&error) {
                        self.copy_busy_or_fail(cx);
                    } else {
                        tracing::warn!(%error, "the Context could not be rendered to copy");
                        self.fail_copy(cx);
                    }
                }
                if let Some(rendered) = retained {
                    self.set_rendered(Some(rendered));
                }
            }
            QuerySnapshot::Ready(rendered) => {
                if self.pending_copy {
                    self.pending_copy = false;
                    self.copy_text(rendered.text.clone(), Some(Copied::Context), cx);
                }
                self.set_rendered(Some(rendered));
            }
            QuerySnapshot::Loading {
                retained: Some(rendered),
            }
            | QuerySnapshot::Stale {
                retained: Some(rendered),
            } => {
                self.set_rendered(Some(rendered));
            }
            QuerySnapshot::Unrequested
            | QuerySnapshot::Loading { retained: None }
            | QuerySnapshot::Stale { retained: None } => {}
        }
        cx.notify();
    }

    fn receive_document_snapshot(
        &mut self,
        id: &str,
        snapshot: QuerySnapshot<Arc<ContextDocument>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match snapshot {
            QuerySnapshot::Failed { error, .. } => {
                if is_busy(&error) {
                    self.document_busy(id, cx);
                } else {
                    tracing::warn!(%error, "the chosen note could not be read");
                    self.fail_document(id);
                }
                cx.notify();
            }
            QuerySnapshot::Ready(document) => {
                self.accept_document(Arc::unwrap_or_clone(document), window, cx);
                cx.notify();
            }
            QuerySnapshot::Unrequested | QuerySnapshot::Stale { .. } => {
                self.read_document(id, cx);
            }
            QuerySnapshot::Loading { .. } => {}
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one constructor naming every piece of the view's state"
    )]
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        library_route: &Entity<LibraryRoute>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search contexts"));
        let document_body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(18)
                .placeholder("Write what a session needs to know")
        });
        let (data_root, request_handle) = {
            let library = library.read(cx);
            (
                library.data_root().map(Path::to_path_buf),
                library.request_handle(),
            )
        };
        let library_subscription =
            cx.subscribe_in(library, window, |view, _, event, window, cx| match event {
                LibrarySessionEvent::Detached => view.reconnect_contexts(None, cx),
                LibrarySessionEvent::Attached(handle) => {
                    view.reconnect_contexts(Some(handle.clone()), cx);
                    // A save or change that answered while detached could not refresh the list.
                    view.refresh(cx);
                }
                LibrarySessionEvent::Query(key) => view.receive_context_query(key, window, cx),
                LibrarySessionEvent::ResourcePageAccepted
                | LibrarySessionEvent::StatusUpdated
                | LibrarySessionEvent::ProjectAdded(_) => {}
            });
        // Follows the window's workspace and the project catalogue the Library route holds.
        let route_subscription = cx.observe(library_route, |view, route, cx| {
            let model = route.read(cx).model();
            let (workspace, projects) = (model.workspace_selection.clone(), &model.projects);
            if view.workspace != workspace || view.projects != *projects {
                view.workspace = workspace;
                view.projects = projects.clone();
                view.project_rows();
                cx.notify();
            }
        });
        let query_subscription = cx.subscribe(&query, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.collections.debounce_refresh(cx, Self::refresh);
            }
        });
        let body_subscription = cx.subscribe(&document_body, |view, _, event, cx| {
            if !matches!(event, InputEvent::Change) {
                return;
            }
            let body = view.document_body.read(cx).value();
            if view.authoring.baseline().is_some() {
                view.authoring.set_body_str(&body);
                cx.notify();
            }
        });
        let panel_sizes = cx.new(|_| gpui_component::resizable::ResizableState::default());
        // The shell caches this view, so a dragged divider must re-render it.
        let panel_subscription = cx.observe(&panel_sizes, |_, _, cx| cx.notify());
        let (workspace, projects) = {
            let model = library_route.read(cx).model();
            (model.workspace_selection.clone(), model.projects.clone())
        };
        Self {
            data_root,
            query,
            document_body,
            panel_sizes,
            list_scroll: UniformListScrollHandle::new(),
            window_drag: WindowDrag::default(),
            list_focus_handle: cx.focus_handle(),
            detail_title_focus: cx.focus_handle(),
            empty_action_focus: cx.focus_handle(),
            list_focus_index: None,
            collections: PagedQueryCollection::new(CONTEXT_PAGE_SIZE, request_handle),
            visible: Vec::new(),
            workspace,
            projects,
            selected_collection_id: None,
            deleted_collections: HashSet::new(),
            pane_layout: PaneLayout::default(),
            stacked_pane: StackedPane::default(),
            detail: None,
            detail_failure: None,
            detail_busy: BusyRetry::default(),
            copy_busy: BusyRetry::default(),
            document_busy: BusyRetry::default(),
            rendered: None,
            note_rows: Vec::new(),
            file_rows: Vec::new(),
            selected_document_id: None,
            authoring: ContextAuthoringSession::default(),
            mutating: false,
            error: None,
            save_task: None,
            mutation_task: None,
            document_key: None,
            pending_copy: false,
            copied: CopiedFeedback::default(),
            import_task: None,
            prompt_clients: crate::features::agent_facts::prompt_clients(None),
            harness_read: None,
            _subscriptions: vec![
                library_subscription,
                route_subscription,
                query_subscription,
                body_subscription,
                panel_subscription,
            ],
        }
    }

    pub(crate) fn set_data_root(&mut self, data_root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.authoring.reset_for_library();
        self.save_task.take();
        self.mutation_task.take();
        self.import_task.take();
        self.data_root = data_root;
        self.collections.set_request_handle(None);
        self.collections.clear();
        self.visible.clear();
        self.deleted_collections.clear();
        self.list_focus_index = None;
        self.close_collection();
        self.mutating = false;
        self.error = None;
        cx.notify();
    }

    fn reconnect_contexts(
        &mut self,
        request_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        self.document_key = None;
        self.collections.set_request_handle(request_handle);
        if let Some(id) = self.selected_collection_id.clone() {
            self.request_detail(&id, cx);
        }
        // A note's read in flight went with the old subscription. Its row is selected, so a click
        // would do nothing: read it again.
        let unread = self.selected_document_id.clone().filter(|id| {
            self.authoring
                .baseline()
                .is_none_or(|document| document.id != id.as_str())
        });
        if let Some(id) = unread {
            self.document_key = Some(LibraryQueryKey::ContextDocument(id.clone()));
            self.read_document(&id, cx);
        }
        cx.notify();
    }

    pub(crate) fn navigation_state(&self, cx: &App) -> (String, Option<String>, Option<String>) {
        (
            self.query.read(cx).value().to_string(),
            self.selected_collection_id.clone(),
            self.selected_document_id.clone(),
        )
    }

    pub(crate) fn restore_navigation_state(
        &mut self,
        query: &str,
        collection_id: Option<&str>,
        document_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query_changed = self.query.read(cx).value() != query;
        if query_changed {
            self.query.update(cx, |state, cx| {
                state.set_value(query, window, cx);
            });
        }
        // An entry naming a Context deleted since restores as one naming none.
        let collection_id = collection_id.filter(|id| !self.deleted_collections.contains(*id));
        if self.pending_edits_message().is_none() {
            if let Some(collection_id) = collection_id {
                // Still open from before, it is read again: it may have been deleted elsewhere
                // since, which only its read can tell.
                if self.selected_collection_id.as_deref() == Some(collection_id) {
                    self.detail_busy.reset();
                    self.request_detail(collection_id, cx);
                }
                self.open_collection(collection_id, window, cx);
                if let Some(document_id) = document_id {
                    self.select_document(document_id, window, cx);
                }
            } else {
                self.close_collection();
            }
        }
        if !query_changed {
            self.refresh(cx);
        }
        // The view is cached by the shell; history restores must re-render it.
        cx.notify();
    }

    pub(crate) fn refresh_harness_connection(&mut self, cx: &Context<Self>) {
        let read = crate::features::agent_facts::read_facts(cx);
        self.harness_read = Some(cx.spawn(async move |view, cx| {
            let facts = read.await;
            let _ = view.update(cx, |view, cx| {
                view.prompt_clients = crate::features::agent_facts::prompt_clients(Some(&facts));
                cx.notify();
            });
        }));
    }

    /// The harness the toolbar's load command is for: the first connected one that runs MCP
    /// prompts, else the first that can.
    pub(super) fn load_client(&self) -> McpClient {
        self.prompt_clients
            .first()
            .copied()
            .unwrap_or(McpClient::ClaudeCode)
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.data_root.is_none() {
            self.collections.clear();
            self.visible.clear();
            self.error = None;
            cx.notify();
            return;
        }
        let query = self.query.read(cx).value().trim().to_owned();
        let update = self.collections.refresh(query);
        self.apply_collection_update(update, cx);
    }

    fn load_more_collections(&mut self, cx: &mut Context<Self>) {
        let update = self.collections.load_more();
        self.apply_collection_update(update, cx);
    }

    pub(super) fn retry_collections(&mut self, cx: &mut Context<Self>) {
        let update = self.collections.retry();
        self.apply_collection_update(update, cx);
    }

    pub(super) fn retry_detail(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_collection_id.clone() {
            self.detail_failure = None;
            self.detail_busy.reset();
            self.request_detail(&id, cx);
            cx.notify();
        }
    }

    const fn fail_detail(&mut self) {
        self.detail_failure = Some(if self.detail.is_none() {
            DetailFailure::Load
        } else {
            DetailFailure::Refresh
        });
    }

    fn read_detail(&mut self, id: &str, handle: &LibraryRequestHandle, cx: &Context<Self>) {
        if !handle.request_context_collection(id.to_owned()) {
            self.detail_busy(id, cx);
        }
    }

    fn detail_busy(&mut self, id: &str, cx: &Context<Self>) {
        let id = id.to_owned();
        let retried = self.detail_busy.schedule(cx, move |view, cx| {
            if view.selected_collection_id.as_deref() == Some(id.as_str())
                && let Some(handle) = view.collections.request_handle().cloned()
            {
                view.read_detail(&id, &handle, cx);
                cx.notify();
            }
        });
        if !retried {
            tracing::warn!("the chosen Context stayed busy past every retry");
            self.fail_detail();
        }
    }

    fn read_document(&mut self, id: &str, cx: &Context<Self>) {
        let Some(handle) = self.collections.request_handle() else {
            return;
        };
        if !handle.request_context_document(id.to_owned()) {
            self.document_busy(id, cx);
        }
    }

    fn document_busy(&mut self, id: &str, cx: &Context<Self>) {
        let id = id.to_owned();
        let retried = self.document_busy.schedule(cx, {
            let id = id.clone();
            move |view, cx| {
                if view.selected_document_id.as_deref() == Some(id.as_str()) {
                    view.read_document(&id, cx);
                    cx.notify();
                }
            }
        });
        if !retried {
            tracing::warn!("the chosen note stayed busy past every retry");
            self.fail_document(&id);
        }
    }

    fn fail_document(&mut self, id: &str) {
        let open = self
            .authoring
            .baseline()
            .is_some_and(|document| document.id == id);
        self.error = Some(
            if open {
                NOTE_REFRESH_FAILED
            } else {
                NOTE_OPEN_FAILED
            }
            .into(),
        );
    }

    pub(super) fn copy_busy_or_fail(&mut self, cx: &mut Context<Self>) {
        if !self.pending_copy {
            return;
        }
        let retried = self.copy_busy.schedule(cx, |view, cx| {
            if !view.pending_copy {
                return;
            }
            let requested = match (
                view.selected_collection_id.clone(),
                view.collections.request_handle(),
            ) {
                (Some(id), Some(handle)) => handle.request_context_render(id),
                _ => false,
            };
            if !requested {
                view.copy_busy_or_fail(cx);
            }
        });
        if !retried {
            tracing::warn!("Copy's render stayed busy past every retry");
            self.fail_copy(cx);
        }
    }

    fn fail_copy(&mut self, cx: &mut Context<Self>) {
        self.pending_copy = false;
        self.error = Some(CONTEXT_COPY_FAILED.into());
        cx.notify();
    }

    fn collections_changed(&mut self, update: PageUpdate, window: &Window, cx: &mut Context<Self>) {
        self.apply_collection_update(update, cx);
        self.open_first_collection_if_none(window, cx);
    }

    fn apply_collection_update(&mut self, update: PageUpdate, cx: &mut Context<Self>) {
        self.collections.follow_busy_retry(
            update,
            cx,
            |view| &mut view.collections,
            Self::apply_collection_update,
        );
        if let Some(acceptance) = update.acceptance() {
            if update.changed() {
                self.project_rows();
            }
            if acceptance == PageAcceptance::Replaced {
                self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
            }
        }
        if update.needs_render() {
            cx.notify();
        }
    }

    fn project_rows(&mut self) {
        let project = match &self.workspace {
            WorkspaceSelection::GlobalVault => None,
            WorkspaceSelection::Project(id) => Some(id.as_str()),
        };
        self.visible = self
            .collections
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, context)| !self.deleted_collections.contains(context.id.as_str()))
            .filter(|(_, context)| {
                project.is_none_or(|project| {
                    context
                        .project_id
                        .as_ref()
                        .is_none_or(|own| own.as_str() == project)
                })
            })
            .map(|(index, _)| index)
            .collect();
        self.list_focus_index = self.list_focus_index.and_then(|index| {
            self.visible
                .len()
                .checked_sub(1)
                .map(|last| index.min(last))
        });
        if self.list_focus_index.is_none() && !self.visible.is_empty() {
            self.list_focus_index = Some(0);
        }
    }

    pub(crate) fn visible_collections(
        &self,
    ) -> impl Iterator<Item = &domain::prompt_context::ContextCollectionSummary> {
        self.visible
            .iter()
            .filter_map(|index| self.collections.entries().get(*index))
    }

    pub(crate) fn visible_collection(
        &self,
        index: usize,
    ) -> Option<&domain::prompt_context::ContextCollectionSummary> {
        self.visible
            .get(index)
            .and_then(|&entry| self.collections.entries().get(entry))
    }

    /// Opens the first listed Context when none is open, so the detail is never empty beside a
    /// list of Contexts.
    fn open_first_collection_if_none(&mut self, window: &Window, cx: &mut Context<Self>) {
        // Until a page answers, detached or with one on its way, the list can still name a deleted
        // Context.
        if self.selected_collection_id.is_some()
            || self.collections.is_loading()
            || self.collections.request_handle().is_none()
        {
            return;
        }
        let first = self
            .visible_collections()
            .next()
            .map(|context| context.id.to_string());
        if let Some(id) = first {
            self.select_collection(&id, window, cx);
            if self.selected_collection_id.is_some() {
                cx.emit(ContextViewEvent::OpenChanged);
            }
        }
    }

    const fn is_loading(&self) -> bool {
        self.mutating || self.collections.is_loading() || self.import_task.is_some()
    }

    fn request_detail(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(handle) = self.collections.request_handle().cloned() else {
            return;
        };
        self.read_detail(id, &handle, cx);
        if !handle.request_context_render(id.to_owned()) {
            self.copy_busy_or_fail(cx);
        }
    }

    pub(crate) fn open_collection(&mut self, id: &str, window: &Window, cx: &mut Context<Self>) {
        self.select_collection(id, window, cx);
        // After the select, whose close of the previous Context returns to the list.
        self.stacked_pane = StackedPane::Detail;
        cx.notify();
    }

    pub(crate) fn select_collection(&mut self, id: &str, _window: &Window, cx: &mut Context<Self>) {
        if self.selected_collection_id.as_deref() == Some(id) {
            return;
        }
        if self.block_navigation_for_pending_edits(cx) {
            return;
        }
        self.close_collection();
        self.selected_collection_id = Some(id.to_owned());
        if let Some(handle) = self.collections.request_handle() {
            let detail_key = LibraryQueryKey::ContextCollectionDetail(id.to_owned());
            let detail = handle
                .snapshot::<ContextCollection>(&detail_key)
                .and_then(QuerySnapshot::into_data);
            let render_key = LibraryQueryKey::ContextRendered(id.to_owned());
            let rendered = handle
                .snapshot::<RenderedContext>(&render_key)
                .and_then(QuerySnapshot::into_data);
            self.detail = detail;
            self.rendered = rendered;
            self.rebuild_rows();
        }
        self.request_detail(id, cx);
        let position = self
            .visible_collections()
            .position(|context| context.id.as_str() == id);
        if let Some(index) = position {
            self.list_focus_index = Some(index);
        }
        cx.notify();
    }

    fn forget_deleted_collection(&mut self, id: String) {
        self.close_collection();
        self.deleted_collections.insert(id);
        self.project_rows();
    }

    fn close_collection(&mut self) {
        self.stacked_pane = StackedPane::List;
        self.selected_collection_id = None;
        self.detail = None;
        self.detail_failure = None;
        self.detail_busy.reset();
        self.copy_busy.reset();
        self.document_busy.reset();
        self.rendered = None;
        self.rebuild_rows();
        self.selected_document_id = None;
        self.document_key = None;
        self.authoring.close();
        self.pending_copy = false;
    }

    pub(crate) fn select_document(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_document_id.as_deref() == Some(id)
            || self.block_navigation_for_pending_edits(cx)
        {
            return;
        }
        self.show_document(id, window, cx);
    }

    fn show_document(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request_handle) = self.collections.request_handle().cloned() else {
            return;
        };
        let key = LibraryQueryKey::ContextDocument(id.to_owned());
        let cached_snapshot = request_handle.snapshot::<ContextDocument>(&key);
        self.document_key = Some(key);
        let can_reuse_clean_cache = cached_snapshot
            .as_ref()
            .is_some_and(QuerySnapshot::is_ready);
        let cached_document = cached_snapshot.and_then(QuerySnapshot::into_data);
        self.selected_document_id = Some(id.to_owned());
        if let Some(document) = cached_document {
            self.accept_document(Arc::unwrap_or_clone(document), window, cx);
        } else if self
            .authoring
            .baseline()
            .is_none_or(|document| document.id != id)
        {
            self.authoring.close();
        }
        if can_reuse_clean_cache {
            cx.notify();
            return;
        }
        self.document_busy.reset();
        self.read_document(id, cx);
        cx.notify();
    }

    fn accept_document(
        &mut self,
        document: ContextDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_collection_id = Some(document.collection_id.to_string());
        self.selected_document_id = Some(document.id.to_string());
        self.document_body.update(cx, |state, cx| {
            state.set_value(document.body.clone(), window, cx);
        });
        self.authoring.open(document);
        self.error = None;
    }

    pub(crate) fn set_pane_layout(&mut self, layout: PaneLayout, cx: &mut Context<Self>) {
        if self.pane_layout != layout {
            self.pane_layout = layout;
            cx.notify();
        }
    }

    fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stacked_pane = StackedPane::List;
        if self.collections.entries().is_empty()
            && self.detail.is_none()
            && self.query.read(cx).value().trim().is_empty()
        {
            self.empty_action_focus.focus(window, cx);
        } else {
            self.list_focus_handle.focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn lifecycle_state(&self) -> (bool, bool) {
        (
            self.has_unsaved_changes(),
            self.authoring.is_saving() || self.mutating,
        )
    }

    pub(crate) fn has_unsaved_changes(&self) -> bool {
        self.authoring.is_dirty()
    }

    pub(crate) fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.save_document(window, cx);
    }

    pub(crate) fn save_document(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.authoring
            .set_body_str(&self.document_body.read(cx).value());
        let Some(request_handle) = self.collections.request_handle().cloned() else {
            return;
        };
        let Some((save, mutation)) = self.authoring.begin_save() else {
            return;
        };
        let Some(receiver) = request_handle.mutate_context(mutation) else {
            self.authoring.reject_save(save);
            self.error = Some("The Context mutation queue is full. Try again in a moment.".into());
            cx.notify();
            return;
        };
        self.error = None;
        self.save_task.take();
        cx.notify();
        self.save_task = Some(cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|error| crate::presenters::supervisor_error_message(&error));
            let _ = view.update_in(cx, |this, _, cx| {
                if !this.authoring.accepts_save(save) {
                    return;
                }
                match result {
                    Ok(outcome) => {
                        let completion = this.authoring.complete_save(save, outcome);
                        match completion {
                            AuthoringCompletion::Stale => return,
                            AuthoringCompletion::Saved => this.refresh_open_collection(cx),
                            AuthoringCompletion::NewerEdits
                            | AuthoringCompletion::Conflict
                            | AuthoringCompletion::UnexpectedOutcome => {}
                        }
                        this.error = authoring_completion_message(completion, NOTE_NOUN);
                    }
                    Err(error) => {
                        this.authoring.reject_save(save);
                        this.error = Some(format!("Couldn’t save the note: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn refresh_open_collection(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_collection_id.clone() {
            self.request_detail(&id, cx);
        }
        self.refresh(cx);
    }

    /// Why the open Context cannot be replaced yet, if it cannot.
    fn pending_edits_message(&self) -> Option<&'static str> {
        if self.mutating {
            Some("Wait for the current Context change to finish.")
        } else if self.authoring.is_saving() {
            Some("Wait for this note to finish saving before switching.")
        } else if self.authoring.is_dirty() {
            Some("Save or discard this note’s changes first.")
        } else {
            None
        }
    }

    fn block_navigation_for_pending_edits(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(message) = self.pending_edits_message() else {
            return false;
        };
        self.error = Some(message.into());
        cx.notify();
        true
    }

    fn discard_note_changes(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.authoring.is_saving() || !self.authoring.is_dirty() {
            return;
        }
        let discard = confirm_discard_changes("Your edits to this note will be lost.", window, cx);
        cx.spawn_in(window, async move |view, cx| {
            if discard.await {
                let _ = view.update_in(cx, |this, window, cx| {
                    if let Some(document) = this.authoring.baseline().cloned() {
                        this.document_body.update(cx, |state, cx| {
                            state.set_value(document.body.clone(), window, cx);
                        });
                        this.authoring.open(document);
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn create_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project_id = match &self.workspace {
            WorkspaceSelection::GlobalVault => None,
            WorkspaceSelection::Project(id) => Some(id.clone()),
        };
        self.open_name_dialog("New context", "", window, cx, move |title| {
            ContextMutation::CreateCollection {
                title,
                description: String::new(),
                project_id: project_id.clone(),
            }
        });
    }

    pub(crate) fn create_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(collection_id) = self.selected_collection_id.clone() else {
            return;
        };
        self.open_name_dialog("New note", "", window, cx, move |name| {
            ContextMutation::CreateDocumentFromName {
                collection_id: collection_id.clone(),
                name,
            }
        });
    }

    fn rename_collection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(collection) = self.detail.clone() else {
            return;
        };
        let initial = collection.title.clone();
        self.open_name_dialog("Rename context", &initial, window, cx, move |title| {
            ContextMutation::UpdateCollection {
                id: collection.id.to_string(),
                title,
                description: collection.description.clone(),
                project_id: ProjectChange::Keep,
                expected_updated_at: collection.updated_at.clone(),
            }
        });
    }

    fn edit_description(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(collection) = self.detail.clone() else {
            return;
        };
        let initial = collection.description.clone();
        self.open_text_dialog(
            "Describe this context",
            "Description",
            "What a session uses it for",
            &initial,
            false,
            window,
            cx,
            move |description| ContextMutation::UpdateCollection {
                id: collection.id.to_string(),
                title: collection.title.clone(),
                description,
                project_id: ProjectChange::Keep,
                expected_updated_at: collection.updated_at.clone(),
            },
        );
    }

    fn rename_document(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(document) = self.authoring.baseline().cloned() else {
            return;
        };
        let initial = document.name.clone();
        self.open_name_dialog("Rename note", &initial, window, cx, move |name| {
            ContextAuthoringSession::rename_document(&document, name)
        });
    }

    fn set_project(&mut self, project: Option<String>, window: &Window, cx: &mut Context<Self>) {
        let Some(collection) = self.detail.clone() else {
            return;
        };
        if collection.project_id.as_ref().map(ProjectId::as_str) == project.as_deref() {
            return;
        }
        self.submit_mutation(
            ContextMutation::UpdateCollection {
                id: collection.id.to_string(),
                title: collection.title.clone(),
                description: collection.description.clone(),
                project_id: project.map_or(ProjectChange::Clear, ProjectChange::Set),
                expected_updated_at: collection.updated_at.clone(),
            },
            window,
            cx,
        );
    }

    fn project_root(&self) -> Option<PathBuf> {
        let project = self.detail.as_ref()?.project_id.as_ref()?;
        self.projects
            .iter()
            .find(|candidate| candidate.id == project.as_str())
            .map(|project| PathBuf::from(&project.path))
    }

    fn project_label(&self) -> Option<String> {
        let project = self.detail.as_ref()?.project_id.as_ref()?;
        Some(
            self.projects
                .iter()
                .find(|candidate| candidate.id == project.as_str())
                .map_or_else(
                    || "Project removed".to_owned(),
                    |project| project.name.clone(),
                ),
        )
    }
}

impl EventEmitter<ContextViewEvent> for ContextView {}

impl ContextView {
    pub(super) fn set_detail(&mut self, detail: Option<Arc<ContextCollection>>) {
        self.detail = detail;
        self.rebuild_rows();
    }

    pub(super) fn set_rendered(&mut self, rendered: Option<Arc<RenderedContext>>) {
        self.rendered = rendered;
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        let (documents, files) = self.detail.as_ref().map_or((&[][..], &[][..]), |detail| {
            (detail.documents.as_slice(), detail.files.as_slice())
        });
        self.note_rows = documents
            .iter()
            .map(|document| NoteRow {
                path: document.relative_path.clone(),
                name: document.name.clone(),
                document_id: Some(document.id.to_string()),
                token_count: document.token_count,
            })
            .collect();
        self.note_rows
            .sort_by(|left, right| left.path.cmp(&right.path));
        let status = self.rendered.as_ref().map_or_default(|rendered| {
            rendered
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.status))
                .collect::<HashMap<_, _>>()
        });
        self.file_rows = files
            .iter()
            .map(|file| FileRow {
                path: file.path.to_string(),
                file_id: Some(file.id.to_string()),
                token_count: file.token_count,
                status: status.get(file.path.as_str()).copied(),
            })
            .collect();
        self.file_rows
            .sort_by(|left, right| left.path.cmp(&right.path));
    }

    pub(crate) fn note_rows(&self) -> &[NoteRow] {
        &self.note_rows
    }

    pub(crate) fn file_rows(&self) -> &[FileRow] {
        &self.file_rows
    }
}

#[path = "context_view_mutations.rs"]
mod mutations;
#[path = "context_view_render.rs"]
mod render;

#[cfg(test)]
#[path = "context_view_tests.rs"]
mod tests;
