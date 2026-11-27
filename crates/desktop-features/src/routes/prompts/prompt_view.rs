use domain::{identifiers::PromptId, prompt_context::Prompt};
use engine::errors::FailureClass;
use engine::prompts::{PromptMutation, PromptMutationOutcome, PromptPage};
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable as _, SharedString, Subscription,
    Task, UniformListScrollHandle, Window, prelude::*,
};
use gpui_component::{
    WindowExt as _,
    input::{InputEvent, InputState, TextareaState},
};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::busy_backoff::{BusyRetry, is_busy};
use crate::features::collection_route::{
    AuthoredNoun, ListMove, PaneLayout, StackedPane, authoring_completion_message, move_list_focus,
};
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::paged_query_collection::{PageUpdate, PagedQueryCollection};
use crate::routes::resource_editor::controller::confirm_discard_changes;
use desktop_app::content_authoring::{
    AuthoringCompletion, PromptAuthoringSession, editable_description,
};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::paged_collection::PageAcceptance;
use desktop_app::query_state::QueryLoadState;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_ui::primitives::window_drag::WindowDrag;

/// The key context of the focused prompt list, which binds list navigation to the shared
/// selection actions.
pub(crate) const PROMPT_LIST_CONTEXT: &str = "PromptList";

/// The key context of the open prompt's editor, which binds Escape to leaving it.
pub(crate) const PROMPT_EDITOR_CONTEXT: &str = "PromptEditor";

const PROMPT_PAGE_SIZE: usize = 128;

/// How save messages name a prompt.
const PROMPT_NOUN: AuthoredNoun = AuthoredNoun {
    item: "prompt",
    access: "Prompt",
};

/// A row's Copy could not read its prompt, or the read stayed busy past every quiet retry.
pub(crate) const PROMPT_COPY_FAILED: &str = "Couldn’t copy this prompt.";

/// Claude Code's slash command for the saved prompt with `slug`, an MCP prompt of Kitling's.
pub(crate) fn prompt_command(slug: &str) -> String {
    format!("/mcp__kitling__{slug}")
}

/// The plain words that use the saved prompt named `name` in any harness connected to Kitling.
pub(crate) fn prompt_words(name: &str) -> String {
    format!("Use my Kitling prompt ‘{name}’")
}

/// A change the Prompts page made on its own that the shell follows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptViewEvent {
    /// The page changed which prompt it has open without a navigation: one deleted elsewhere
    /// (another window, an agent) closed, or the first listed opened beside an empty editor.
    /// The shell rewrites the current history entry to name what the page shows.
    OpenChanged,
    /// The person asked for Settings → Agent access to connect a harness.
    OpenAgentAccess,
}

/// What the editor side of the Prompts page shows.
#[derive(Debug, Default)]
enum PromptPane {
    /// Nothing is open.
    #[default]
    Empty,
    /// A prompt was chosen and its content has not arrived yet.
    Loading(PromptLoad),
    /// The chosen prompt could not be read; choosing it again reads it again.
    LoadFailed { id: PromptId },
    /// A new draft or a loaded prompt is in the editor; the authoring session holds which.
    Editing(PromptEdit),
}

#[derive(Debug)]
struct PromptLoad {
    id: PromptId,
    /// Put the cursor in the content once this prompt arrives.
    focus_content: bool,
}

#[derive(Debug, Default)]
struct PromptEdit {
    deleting: bool,
}

impl PromptPane {
    const fn loading(id: PromptId) -> Self {
        Self::Loading(PromptLoad {
            id,
            focus_content: false,
        })
    }

    /// The prompt being read or whose read failed.
    const fn chosen_id(&self) -> Option<&PromptId> {
        match self {
            Self::Loading(load) => Some(&load.id),
            Self::LoadFailed { id, .. } => Some(id),
            Self::Empty | Self::Editing(_) => None,
        }
    }

    fn is_loading(&self, id: &PromptId) -> bool {
        matches!(self, Self::Loading(load) if load.id == *id)
    }

    /// A prompt arrived in the editor: whether its own load asked for the cursor in the content.
    fn arrive(&mut self, id: &PromptId) -> bool {
        let previous = std::mem::replace(self, Self::Editing(PromptEdit::default()));
        matches!(previous, Self::Loading(load) if load.id == *id && load.focus_content)
    }

    /// The read of `id` failed.
    fn fail(&mut self, id: PromptId) {
        *self = Self::LoadFailed { id };
    }

    /// Puts the cursor in the content once the loading prompt arrives.
    const fn focus_content_on_arrival(&mut self) {
        if let Self::Loading(load) = self {
            load.focus_content = true;
        }
    }

    const fn edit(&self) -> Option<&PromptEdit> {
        match self {
            Self::Editing(edit) => Some(edit),
            _ => None,
        }
    }

    const fn edit_mut(&mut self) -> Option<&mut PromptEdit> {
        match self {
            Self::Editing(edit) => Some(edit),
            _ => None,
        }
    }

    const fn is_editing(&self) -> bool {
        matches!(self, Self::Editing(_))
    }

    fn deleting(&self) -> bool {
        self.edit().is_some_and(|edit| edit.deleting)
    }

    const fn set_deleting(&mut self, deleting: bool) {
        if let Some(edit) = self.edit_mut() {
            edit.deleting = deleting;
        }
    }
}

/// Native Prompt browser and editor: the prompt list beside the open prompt.
///
/// Prompts are stored in the local Kitling database and are deliberately kept outside the
/// Resource Library projection. Prompt content remains opaque text and is not treated as an
/// invocation.
pub struct PromptView {
    data_root: Option<PathBuf>,
    query: Entity<InputState>,
    title: Entity<InputState>,
    description: Entity<InputState>,
    body: Entity<TextareaState>,
    /// The widths of the list and editor columns, which the user can drag.
    panel_sizes: Entity<gpui_component::resizable::ResizableState>,
    list_scroll: UniformListScrollHandle,
    /// Lets the toolbar row, which takes the window titlebar's place, drag the window.
    pub(super) window_drag: WindowDrag,
    list_focus_handle: FocusHandle,
    list_focus_index: Option<usize>,
    prompts: PagedQueryCollection<PromptPage>,
    /// Row names, projected once per accepted page rather than every frame.
    prompt_rows: Vec<SharedString>,
    pane: PromptPane,
    /// Side by side, or one pane at a time in a narrow window; the shell sets it.
    pane_layout: PaneLayout,
    /// The pane a one-pane layout shows.
    stacked_pane: StackedPane,
    authoring: PromptAuthoringSession,
    /// Editor and mutation messages; the prompt collection keeps its own load error, and a
    /// failed read keeps its own in the pane.
    error: Option<SharedString>,
    save_task: Option<Task<()>>,
    /// The prompt copied from its row, whose content has not arrived yet.
    pending_copy: Option<PromptId>,
    /// The quiet retries of the chosen prompt's read and of a row Copy's read, each while
    /// the Library answers busy.
    detail_busy: BusyRetry,
    copy_busy: BusyRetry,
    /// The editor's Copy button shows a check until this timer clears it.
    copied_reset: Option<Task<()>>,
    /// Whether any AI harness is connected to Kitling, once read; the open prompt links to
    /// Agent access while none is.
    harness_connected: Option<bool>,
    harness_read: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PromptViewEvent> for PromptView {}

impl PromptView {
    /// Applies a query the Library published: the prompt collection, the prompt open in the
    /// editor, or a prompt waiting to be copied.
    fn receive_prompt_query(
        &mut self,
        key: &LibraryQueryKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let update = self.prompts.receive_update(key);
        self.prompts_changed(update, cx);
        self.open_first_prompt_if_none(window, cx);
        if !matches!(key, LibraryQueryKey::PromptDetail(_)) {
            return;
        }
        let Some(handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        if matches!(key, LibraryQueryKey::PromptDetail(id)
                if self.pending_copy.as_ref().is_some_and(|copy| copy.as_str() == id))
            && let Some(snapshot) = handle.snapshot::<Prompt>(key)
        {
            if let Some(error) = snapshot.error {
                if is_busy(&error) {
                    self.copy_busy_or_fail(cx);
                } else {
                    tracing::warn!(%error, "a copied prompt could not be read");
                    self.fail_copy(cx);
                }
            } else if snapshot.state == QueryLoadState::Ready
                && let Some(prompt) = snapshot.data
            {
                self.pending_copy = None;
                copy_prompt_from_list(&prompt, window, cx);
            }
        }
        let follows = match &self.pane {
            PromptPane::Loading(load) => Some(&load.id),
            PromptPane::Editing(_) => self.authoring.baseline().map(|prompt| &prompt.id),
            PromptPane::Empty | PromptPane::LoadFailed { .. } => None,
        };
        if let Some(id) = follows.cloned()
            && matches!(key, LibraryQueryKey::PromptDetail(key_id) if key_id == id.as_str())
            && !self.is_busy()
            && self.authoring.can_refresh()
        {
            let Some(snapshot) = handle.snapshot::<Prompt>(key) else {
                return;
            };
            if let Some(error) = snapshot.error {
                if is_busy(&error) {
                    self.detail_busy(&id, cx);
                } else if matches!(error.failure_class(), FailureClass::NotFound) {
                    // Deleted elsewhere, so this page never saw it go: it closes as a delete
                    // here closes it.
                    self.close_editor(cx);
                    cx.emit(PromptViewEvent::OpenChanged);
                } else {
                    tracing::warn!(%error, "the chosen prompt could not be read");
                    self.fail_detail(id);
                }
                cx.notify();
            } else if snapshot.state == QueryLoadState::Ready
                && let Some(prompt) = snapshot.data
            {
                self.detail_busy.reset();
                self.accept_prompt(Arc::unwrap_or_clone(prompt), window, cx);
                cx.notify();
            }
        }
    }

    /// Builds the view and its inputs over the window's Library session. The shell builds it on
    /// the first visit to Prompts, often after the Library attached, so it starts from the
    /// session's current data root and request handle; later changes arrive as
    /// [`LibrarySessionEvent`]s.
    pub(crate) fn new(
        library: &Entity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search prompts"));
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("Prompt name"));
        let description = cx.new(|cx| InputState::new(window, cx).placeholder("Add a description"));
        let body = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(18)
                .placeholder("Write the instructions you want to reuse")
        });
        let (data_root, request_handle) = {
            let library = library.read(cx);
            (
                library.data_root().map(Path::to_path_buf),
                library.request_handle(),
            )
        };
        // Follows the Library session: its request handle while one is attached, and the
        // queries it publishes.
        let library_subscription =
            cx.subscribe_in(library, window, |view, _, event, window, cx| match event {
                LibrarySessionEvent::Detached => view.reconnect_prompts(None, cx),
                LibrarySessionEvent::Attached(handle) => {
                    view.reconnect_prompts(Some(handle.clone()), cx);
                    // A save or delete that answered while detached could not refresh the list.
                    view.refresh(cx);
                }
                LibrarySessionEvent::Query(key) => view.receive_prompt_query(key, window, cx),
                LibrarySessionEvent::ResourcePageAccepted
                | LibrarySessionEvent::StatusUpdated
                | LibrarySessionEvent::ProjectAdded(_) => {}
            });
        let query_subscription = cx.subscribe(&query, |view, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.prompts.debounce_refresh(cx, Self::refresh);
            }
        });
        // Each input copies only its own text into the draft.
        let title_subscription = cx.subscribe(&title, |view, title, event, cx| {
            if matches!(event, InputEvent::Change) && view.pane.is_editing() {
                view.authoring.set_name_str(&title.read(cx).value());
                cx.notify();
            }
        });
        let description_subscription =
            cx.subscribe(&description, |view, description, event, cx| {
                if matches!(event, InputEvent::Change) && view.pane.is_editing() {
                    view.authoring
                        .set_description_str(&description.read(cx).value());
                    cx.notify();
                }
            });
        let body_subscription = cx.subscribe(&body, |view, body, event, cx| {
            if matches!(event, InputEvent::Change) && view.pane.is_editing() {
                view.authoring.set_content_str(&body.read(cx).value());
                cx.notify();
            }
        });
        let panel_sizes = cx.new(|_| gpui_component::resizable::ResizableState::default());
        // The shell caches this view, so a dragged divider must re-render it.
        let panel_subscription = cx.observe(&panel_sizes, |_, _, cx| cx.notify());
        let mut view = Self {
            data_root,
            query,
            title,
            description,
            body,
            panel_sizes,
            list_scroll: UniformListScrollHandle::new(),
            window_drag: WindowDrag::default(),
            list_focus_handle: cx.focus_handle(),
            list_focus_index: None,
            prompts: PagedQueryCollection::new(PROMPT_PAGE_SIZE, request_handle),
            prompt_rows: Vec::new(),
            pane: PromptPane::Empty,
            pane_layout: PaneLayout::default(),
            stacked_pane: StackedPane::default(),
            authoring: PromptAuthoringSession::default(),
            error: None,
            save_task: None,
            pending_copy: None,
            detail_busy: BusyRetry::default(),
            copy_busy: BusyRetry::default(),
            copied_reset: None,
            harness_connected: None,
            harness_read: None,
            _subscriptions: vec![
                library_subscription,
                query_subscription,
                title_subscription,
                description_subscription,
                body_subscription,
                panel_subscription,
            ],
        };
        view.refresh_harness_connection(cx);
        view
    }

    pub(crate) fn navigation_state(&self, cx: &App) -> (String, Option<String>) {
        (
            self.query.read(cx).value().to_string(),
            self.selected_prompt_id().map(|id| id.as_str().to_owned()),
        )
    }

    /// The prompt chosen in the list: the one loading, failed, or open in the editor.
    fn selected_prompt_id(&self) -> Option<&PromptId> {
        self.pane.chosen_id().or_else(|| {
            self.pane
                .is_editing()
                .then(|| self.authoring.baseline().map(|prompt| &prompt.id))
                .flatten()
        })
    }

    /// Restores a history entry. An editor holding unsaved edits or a save keeps them and the
    /// prompt it has open: Back and Forward keep a draft and leave, and the shell records what
    /// the view kept.
    pub(crate) fn restore_navigation_state(
        &mut self,
        query: &str,
        prompt_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let query_changed = self.query.read(cx).value() != query;
        if query_changed {
            self.query.update(cx, |state, cx| {
                state.set_value(query, window, cx);
            });
        }
        if !self.holds_edits() {
            if let Some(prompt_id) = prompt_id {
                if let Ok(prompt_id) = PromptId::try_new(prompt_id) {
                    // Still open from before, it is read again: it may have been deleted
                    // elsewhere since, which only its read can tell.
                    if self.shows_prompt(&prompt_id)
                        && let Some(handle) = self.prompts.request_handle().cloned()
                    {
                        self.detail_busy.reset();
                        self.request_detail(&prompt_id, &handle, cx);
                    }
                    self.edit_prompt(&prompt_id, window, cx);
                }
            } else if self.selected_prompt_id().is_some() {
                self.close_editor(cx);
            }
        }
        if !query_changed {
            self.refresh(cx);
        }
        // The view is cached by the shell; history restores must re-render it.
        cx.notify();
    }

    /// Reads again whether any AI harness is connected to Kitling, off the main thread.
    pub(crate) fn refresh_harness_connection(&mut self, cx: &Context<Self>) {
        let read = crate::features::agent_facts::read_facts(cx);
        self.harness_read = Some(cx.spawn(async move |view, cx| {
            let facts = read.await;
            let _ = view.update(cx, |view, cx| {
                view.harness_connected = Some(facts.any_connected());
                cx.notify();
            });
        }));
    }

    /// Asks the shell for Settings → Agent access.
    pub(super) fn open_agent_access(cx: &mut Context<Self>) {
        cx.emit(PromptViewEvent::OpenAgentAccess);
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.data_root.is_none() {
            self.prompts.clear();
            self.prompt_rows.clear();
            self.list_focus_index = None;
            self.close_editor(cx);
            return;
        }
        let query = self.query.read(cx).value().trim().to_owned();
        let update = self.prompts.refresh(query);
        self.prompts_changed(update, cx);
    }

    fn load_more_prompts(&mut self, cx: &mut Context<Self>) {
        let update = self.prompts.load_more();
        self.prompts_changed(update, cx);
    }

    /// Reads the prompt whose read failed again: the pane's Try again.
    pub(super) fn retry_failed_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let PromptPane::LoadFailed { id, .. } = &self.pane {
            let id = id.clone();
            self.open_prompt(&id, window, cx);
        }
    }

    /// Asks again for the prompts whose read failed: the error's Try again.
    pub(super) fn retry_prompts(&mut self, cx: &mut Context<Self>) {
        let update = self.prompts.retry();
        self.prompts_changed(update, cx);
    }

    /// Re-derives the rows and the active row from the prompts a paging call accepted, and
    /// waits out a busy Library before asking again.
    fn prompts_changed(&mut self, update: PageUpdate, cx: &mut Context<Self>) {
        self.prompts
            .follow_busy_retry(update, cx, |view| &mut view.prompts, Self::prompts_changed);
        if let Some(acceptance) = update.acceptance() {
            if update.changed() {
                self.project_prompt_rows();
            }
            self.sync_list_focus_index(acceptance);
        }
        if update.needs_render() {
            cx.notify();
        }
    }

    /// Whether the open prompt is saving, being deleted, or has unsaved edits.
    fn holds_edits(&self) -> bool {
        self.is_busy() || self.authoring.is_dirty()
    }

    /// Refuses to replace the open prompt while it is saving or has unsaved edits, and says why.
    fn block_for_pending_edits(&mut self, cx: &mut Context<Self>) -> bool {
        let message = if self.is_busy() {
            "Wait for this prompt to finish saving."
        } else if self.authoring.is_dirty() {
            "Save or discard this prompt’s changes first."
        } else {
            return false;
        };
        self.error = Some(message.into());
        cx.notify();
        true
    }

    /// Whether the editor pane shows a prompt draft.
    #[cfg(test)]
    pub(crate) const fn is_editing(&self) -> bool {
        self.pane.is_editing()
    }

    /// Opens a blank draft in the editor with the name field focused.
    pub(crate) fn new_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A refused draft leaves the open prompt, and the reason, in view.
        self.stacked_pane = StackedPane::Detail;
        if self.block_for_pending_edits(cx) {
            return;
        }
        self.authoring.new_prompt();
        self.set_editor_text("", "", "", window, cx);
        self.pane = PromptPane::Editing(PromptEdit::default());
        self.error = None;
        self.title.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn set_data_root(&mut self, data_root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.pending_copy = None;
        self.authoring.reset_for_library();
        self.save_task.take();
        self.data_root = data_root;
        self.prompts.set_request_handle(None);
        self.prompts.clear();
        self.prompt_rows.clear();
        self.list_focus_index = None;
        self.close_editor(cx);
    }

    fn sync_list_focus_index(&mut self, acceptance: PageAcceptance) {
        if acceptance == PageAcceptance::Replaced || self.list_focus_index.is_none() {
            self.list_focus_index = (!self.prompts.entries().is_empty()).then_some(0);
        } else {
            self.list_focus_index = self.list_focus_index.and_then(|index| {
                self.prompts
                    .entries()
                    .len()
                    .checked_sub(1)
                    .map(|last| index.min(last))
            });
        }
    }

    /// Follows the Library session's request handle. A save or delete in flight still answers
    /// after a re-open, and only its answer says what happened; a switch already dropped it in
    /// [`Self::set_data_root`].
    fn reconnect_prompts(
        &mut self,
        request_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        self.prompts.set_request_handle(request_handle.clone());
        // A row's copy waiting on its read: the read went with the old subscription, so the
        // attach reads it again and the copy still happens.
        if let (Some(id), Some(handle)) = (self.pending_copy.clone(), &request_handle)
            && !handle.request_prompt_detail(&id)
        {
            self.copy_busy_or_fail(cx);
        }
        // A read in flight went with the old subscription. Its row is selected, so a click would
        // do nothing: the pane reads it again.
        if let PromptPane::Loading(load) = &self.pane
            && let Some(handle) = request_handle
        {
            let id = load.id.clone();
            self.request_detail(&id, &handle, cx);
        }
        cx.notify();
    }

    /// Asks for `id`'s detail for the pane to take when it answers, waiting out a queue that
    /// refuses it.
    fn request_detail(&mut self, id: &PromptId, handle: &LibraryRequestHandle, cx: &Context<Self>) {
        if !handle.request_prompt_detail(id) {
            self.detail_busy(id, cx);
        }
    }

    /// The Library was busy for the chosen prompt `id`: it is asked again after the next pause
    /// of the backoff, the pane unchanged; past the last, the read failed.
    fn detail_busy(&mut self, id: &PromptId, cx: &Context<Self>) {
        let retry = id.clone();
        let retried = self.detail_busy.schedule(cx, move |view, cx| {
            if view.shows_prompt(&retry)
                && let Some(handle) = view.prompts.request_handle().cloned()
            {
                view.request_detail(&retry, &handle, cx);
                cx.notify();
            }
        });
        if !retried {
            tracing::warn!("the chosen prompt stayed busy past every retry");
            self.fail_detail(id.clone());
        }
    }

    /// The chosen prompt `id` could not be read: the pane says so, with Try again.
    fn fail_detail(&mut self, id: PromptId) {
        self.authoring.close();
        self.pane.fail(id);
    }

    /// A row Copy's read was answered busy, or refused: asked again after the next pause of
    /// the backoff while the copy waits; past the last, the copy failed.
    fn copy_busy_or_fail(&mut self, cx: &mut Context<Self>) {
        if self.pending_copy.is_none() {
            return;
        }
        let retried = self.copy_busy.schedule(cx, |view, cx| {
            let Some(id) = view.pending_copy.clone() else {
                return;
            };
            let requested = view
                .prompts
                .request_handle()
                .is_some_and(|handle| handle.request_prompt_detail(&id));
            if !requested {
                view.copy_busy_or_fail(cx);
            }
        });
        if !retried {
            tracing::warn!("a copied prompt stayed busy past every retry");
            self.fail_copy(cx);
        }
    }

    /// A row Copy's read failed: the copy ends, so no later read copies unasked, and says so.
    fn fail_copy(&mut self, cx: &mut Context<Self>) {
        self.pending_copy = None;
        self.error = Some(PROMPT_COPY_FAILED.into());
        cx.notify();
    }

    /// Whether `id` is the prompt being read or open in the editor.
    fn shows_prompt(&self, id: &PromptId) -> bool {
        self.pane.is_loading(id)
            || (self.pane.is_editing()
                && self.authoring.baseline().map(|prompt| &prompt.id) == Some(id))
    }

    /// Opens a prompt in the editor, and in a one-pane layout shows the editor.
    pub(crate) fn edit_prompt(
        &mut self,
        id: &PromptId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stacked_pane = StackedPane::Detail;
        self.show_prompt(id, window, cx);
        cx.notify();
    }

    /// Opens a prompt in the editor, straight from the cache when that copy is current.
    fn show_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_prompt(id) {
            return;
        }
        self.open_prompt(id, window, cx);
    }

    /// Reads `id` into the editor.
    fn open_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        if self.block_for_pending_edits(cx) {
            return;
        }
        let Some(request_handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        let key = LibraryQueryKey::PromptDetail(id.as_str().to_owned());
        let cached_snapshot = request_handle.snapshot::<Prompt>(&key);
        let cached_prompt = cached_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.data.clone());
        let can_reuse_clean_cache = cached_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.state == QueryLoadState::Ready)
            && cached_prompt.is_some();
        self.authoring.close();
        self.pane = PromptPane::loading(id.clone());
        self.error = None;
        if let Some(prompt) = cached_prompt {
            self.accept_prompt(Arc::unwrap_or_clone(prompt), window, cx);
        }
        if !can_reuse_clean_cache {
            self.detail_busy.reset();
            self.request_detail(id, &request_handle, cx);
        }
        cx.notify();
    }

    /// Copies a prompt's saved content from its row, loading it first when it is not cached.
    fn copy_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request_handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        let key = LibraryQueryKey::PromptDetail(id.as_str().to_owned());
        if let Some(prompt) = request_handle
            .snapshot::<Prompt>(&key)
            .filter(|snapshot| snapshot.state == QueryLoadState::Ready)
            .and_then(|snapshot| snapshot.data)
        {
            copy_prompt_from_list(&prompt, window, cx);
            return;
        }
        self.pending_copy = Some(id.clone());
        self.copy_busy.reset();
        if !request_handle.request_prompt_detail(id) {
            self.copy_busy_or_fail(cx);
        }
    }

    pub(crate) fn lifecycle_saving(&self) -> bool {
        self.is_busy()
    }

    fn is_busy(&self) -> bool {
        self.pane.deleting() || self.authoring.is_saving()
    }

    fn delete_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(prompt) = self.authoring.baseline().cloned() else {
            return;
        };
        let confirmation = window.prompt(
            gpui::PromptLevel::Critical,
            &format!("Delete “{}”?", prompt.name),
            Some("This prompt and any unsaved edits will be permanently deleted."),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok("Delete"),
            ],
            cx,
        );
        let generation = self.authoring.begin_mutation();
        cx.spawn_in(window, async move |view, cx| {
            if matches!(confirmation.await, Ok(1)) {
                let _ = view.update_in(cx, |this, window, cx| {
                    if this.is_busy()
                        || !this.authoring.accepts_mutation(generation)
                        || this.selected_prompt_id() != Some(&prompt.id)
                    {
                        return;
                    }
                    let Some(handle) = this.prompts.request_handle().cloned() else {
                        return;
                    };
                    let Some(receiver) = handle.mutate_prompt(PromptMutation::Delete {
                        id: prompt.id.clone(),
                        expected: engine::content::ContentPrecondition::from_prompt(&prompt),
                    }) else {
                        this.error = Some(
                            "The Prompt mutation queue is full. Try again in a moment.".into(),
                        );
                        cx.notify();
                        return;
                    };
                    this.pane.set_deleting(true);
                    this.save_task = Some(cx.spawn_in(window, async move |view, cx| {
                        let result = receiver
                            .recv()
                            .await
                            .map_err(|error| crate::presenters::supervisor_error_message(&error));
                        let _ = view.update(cx, |this, cx| {
                            if !this.authoring.accepts_mutation(generation) {
                                return;
                            }
                            this.pane.set_deleting(false);
                            match result {
                                Ok(PromptMutationOutcome::Deleted) => {
                                    this.close_editor(cx);
                                    this.refresh(cx);
                                }
                                Ok(_) => {
                                    this.error = Some(
                                        "The prompt could not be deleted. Reload and try again."
                                            .into(),
                                    );
                                }
                                Err(error) => {
                                    this.error =
                                        Some(format!("Couldn’t delete the prompt: {error}").into());
                                }
                            }
                            cx.notify();
                        });
                    }));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn save(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.sync_authoring_inputs(cx);
        if self.is_busy() {
            return;
        }
        let Some(request_handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        let Some((save, mutation)) = self.authoring.begin_save() else {
            return;
        };
        let Some(receiver) = request_handle.mutate_prompt(mutation) else {
            self.authoring.reject_save(save);
            self.error = Some("The Prompt mutation queue is full. Try again in a moment.".into());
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
            let _ = view.update_in(cx, |this, window, cx| {
                if !this.authoring.accepts_save(save) {
                    return;
                }
                match result {
                    // A re-open may leave the window detached when the answer arrives; this handle
                    // still reaches the save's Library, and a switch dropped this task.
                    Ok(outcome) => this.complete_save(save, outcome, window, cx),
                    Err(error) => {
                        this.authoring.reject_save(save);
                        this.error = Some(format!("Couldn’t save the prompt: {error}").into());
                    }
                }
                cx.notify();
            });
        }));
    }

    fn complete_save(
        &mut self,
        save: desktop_app::content_authoring::admission::ContentSaveToken,
        outcome: PromptMutationOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let completion = self.authoring.complete_save(save, outcome);
        match completion {
            AuthoringCompletion::Stale => return,
            AuthoringCompletion::Saved => {
                // Show the saved text, including a description derived from the content.
                if let Some(prompt) = self.authoring.baseline() {
                    self.set_editor_text(
                        &prompt.name,
                        editable_description(prompt),
                        &prompt.content,
                        window,
                        cx,
                    );
                }
                self.refresh(cx);
            }
            AuthoringCompletion::NewerEdits
            | AuthoringCompletion::Conflict
            | AuthoringCompletion::UnexpectedOutcome => {}
        }
        self.error = authoring_completion_message(completion, PROMPT_NOUN);
    }

    /// Escape in the editor: leaves it for the list, as Escape leaves the Resource editor.
    /// Unsaved edits are asked about first; a new prompt left
    /// unwritten, or discarded, closes. While a save or delete is in flight it does nothing.
    pub(super) fn leave_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        if self.authoring.is_dirty() {
            self.discard_changes(window, cx);
            return;
        }
        if self.authoring.baseline().is_none() {
            self.close_editor(cx);
            self.open_first_prompt_if_none(window, cx);
        }
        self.show_list(window, cx);
    }

    /// Cancel: throws away unsaved edits without asking, as the Resource editor's Cancel does. A
    /// loaded prompt returns to its saved text, and a new draft closes.
    pub(super) fn cancel_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || !self.authoring.is_dirty() {
            return;
        }
        self.discard_confirmed(window, cx);
    }

    /// Escape on unsaved edits: asks first, then throws them away as Cancel does and shows and
    /// focuses the list.
    fn discard_changes(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || !self.authoring.is_dirty() {
            return;
        }
        let discard =
            confirm_discard_changes("Your edits to this prompt will be lost.", window, cx);
        cx.spawn_in(window, async move |view, cx| {
            if discard.await {
                let _ = view.update_in(cx, |this, window, cx| {
                    this.discard_confirmed(window, cx);
                    this.show_list(window, cx);
                });
            }
        })
        .detach();
    }

    /// Throws away unsaved edits: returns the editor to the saved prompt, or closes a new draft.
    fn discard_confirmed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        if let Some(prompt) = self.authoring.baseline().cloned() {
            self.accept_prompt(prompt, window, cx);
        } else {
            self.close_editor(cx);
            self.open_first_prompt_if_none(window, cx);
        }
        cx.notify();
    }

    fn sync_authoring_inputs(&mut self, cx: &App) {
        self.authoring
            .set_text_str(&self.title.read(cx).value(), &self.body.read(cx).value());
        self.authoring
            .set_description_str(&self.description.read(cx).value());
    }

    pub(crate) fn has_unsaved_changes(&self, _cx: &App) -> bool {
        self.authoring.is_dirty()
    }

    fn set_editor_text(
        &self,
        name: &str,
        description: &str,
        content: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (name, description, content) =
            (name.to_owned(), description.to_owned(), content.to_owned());
        self.title
            .update(cx, |state, cx| state.set_value(name, window, cx));
        self.description
            .update(cx, |state, cx| state.set_value(description, window, cx));
        self.body
            .update(cx, |state, cx| state.set_value(content, window, cx));
    }

    fn accept_prompt(&mut self, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        self.set_editor_text(
            &prompt.name,
            editable_description(&prompt),
            &prompt.content,
            window,
            cx,
        );
        let focus_content = self.pane.arrive(&prompt.id);
        self.authoring.open(prompt);
        self.error = None;
        if focus_content {
            self.body.read(cx).focus_handle(cx).focus(window, cx);
        }
    }

    /// Opens the first listed prompt when nothing is open, so the editor pane is never empty
    /// beside a list of prompts. It leaves focus where it is, and a failed read stays shown.
    fn open_first_prompt_if_none(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // While a page is on its way, the list it replaces can still name a deleted prompt.
        if !matches!(self.pane, PromptPane::Empty) || self.prompts.is_loading() {
            return;
        }
        if let Some(id) = self
            .prompts
            .entries()
            .first()
            .map(|prompt| prompt.id.clone())
        {
            self.show_prompt(&id, window, cx);
            if self.selected_prompt_id().is_some() {
                cx.emit(PromptViewEvent::OpenChanged);
            }
        }
    }

    /// Opens a prompt chosen from the list and puts the cursor in its content, now or once it
    /// has loaded.
    fn choose_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_prompt(id, window, cx);
        if self.selected_prompt_id() != Some(id) {
            return;
        }
        match self.pane {
            PromptPane::Editing(_) => self.body.read(cx).focus_handle(cx).focus(window, cx),
            PromptPane::Loading(_) => self.pane.focus_content_on_arrival(),
            PromptPane::Empty | PromptPane::LoadFailed { .. } => {}
        }
    }

    fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.pane = PromptPane::Empty;
        self.stacked_pane = StackedPane::List;
        self.authoring.close();
        self.error = None;
        cx.notify();
    }
}

/// How long the editor's Copy button shows its check.
const COPIED_CHECK_DURATION: std::time::Duration = std::time::Duration::from_secs(2);

/// Copies a prompt chosen in the list. The row's hover button may be gone, and the context menu
/// has none, by the time the copy lands, so a notification names what was copied.
fn copy_prompt_from_list(prompt: &Prompt, window: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(prompt.content.clone()));
    window.push_notification(
        gpui_component::notification::Notification::success(format!("Copied “{}”", prompt.name)),
        cx,
    );
}

impl PromptView {
    /// Copies the open prompt's content. The Copy button confirms in place with a check, as
    /// copy buttons in Settings do, so no notification is shown.
    fn copy_open_prompt(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            self.body.read(cx).value().to_string(),
        ));
        self.copied_reset = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(COPIED_CHECK_DURATION).await;
            let _ = view.update(cx, |this, cx| {
                this.copied_reset = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    const fn shows_copied(&self) -> bool {
        self.copied_reset.is_some()
    }
}

impl PromptView {
    /// Follows the shell's layout for the content column.
    pub(crate) fn set_pane_layout(&mut self, layout: PaneLayout, cx: &mut Context<Self>) {
        if self.pane_layout != layout {
            self.pane_layout = layout;
            cx.notify();
        }
    }

    /// A one-pane layout's back control: shows the list with the open prompt kept, and puts
    /// keyboard focus in the list.
    fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stacked_pane = StackedPane::List;
        self.list_focus_handle.focus(window, cx);
        cx.notify();
    }
}

impl PromptView {
    /// Moves the active row and keeps it scrolled into view.
    fn move_list_focus(&mut self, movement: ListMove, cx: &mut Context<Self>) {
        let count = self.prompts.entries().len();
        move_list_focus(
            &mut self.list_focus_index,
            &self.list_scroll,
            movement,
            count,
            cx,
        );
    }

    fn open_focused_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self
            .list_focus_index
            .and_then(|index| self.prompts.entries().get(index))
            .map(|prompt| prompt.id.clone())
        else {
            cx.propagate();
            return;
        };
        self.choose_prompt(&id, window, cx);
    }

    /// Re-projects row text after the loaded prompts change.
    fn project_prompt_rows(&mut self) {
        self.prompt_rows = self
            .prompts
            .entries()
            .iter()
            .map(|prompt| prompt.name.clone().into())
            .collect();
    }
}

#[path = "prompt_view_render.rs"]
mod render;

#[cfg(test)]
#[path = "prompt_view_lifecycle_tests.rs"]
mod lifecycle_tests;
