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

use crate::busy_backoff::BusyRetry;
use crate::features::collection_route::{
    AuthoredNoun, ListMove, PaneLayout, StackedPane, authoring_completion_message, move_list_focus,
};
use crate::features::harness_uses::{HarnessUses, UseSubject};
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::routes::paged_query_collection::{PageUpdate, PagedQueryCollection};
use crate::routes::query_observation::{Observed, observe};
use crate::routes::resource_editor::controller::confirm_discard_changes;
use desktop_app::content_authoring::{
    AuthoringCompletion, PromptAuthoringSession, editable_description,
};
use desktop_app::library_queries::LibraryQueryKey;
use desktop_app::paged_collection::PageAcceptance;
use desktop_app::query_state::QuerySnapshot;
use desktop_app::supervisor::LibraryRequestHandle;
use desktop_ui::primitives::copy::CopiedFeedback;
use desktop_ui::primitives::window_drag::WindowDrag;

pub(crate) const PROMPT_LIST_CONTEXT: &str = "PromptList";

/// The key context of the open prompt's editor, which binds Escape to leaving it.
pub(crate) const PROMPT_EDITOR_CONTEXT: &str = "PromptEditor";

const PROMPT_PAGE_SIZE: usize = 128;

const PROMPT_NOUN: AuthoredNoun = AuthoredNoun {
    item: "prompt",
    access: "Prompt",
};

pub(crate) const PROMPT_COPY_FAILED: &str = "Couldn’t copy this prompt.";

/// How the prompt `slug` is used in each harness, served as a Kitling MCP prompt.
pub(crate) fn prompt_subject(slug: &str, name: &str) -> UseSubject {
    UseSubject {
        prompt: slug.to_owned(),
        words: prompt_words(name),
    }
}

pub(crate) fn prompt_words(name: &str) -> String {
    format!("Use my Kitling prompt ‘{name}’")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PromptViewEvent {
    OpenChanged,
}

#[derive(Debug, Default)]
enum PromptPane {
    #[default]
    Empty,
    Loading(PromptLoad),
    LoadFailed {
        id: PromptId,
    },
    Editing(PromptEdit),
}

#[derive(Debug)]
struct PromptLoad {
    id: PromptId,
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

    fn arrive(&mut self, id: &PromptId) -> bool {
        let previous = std::mem::replace(self, Self::Editing(PromptEdit::default()));
        matches!(previous, Self::Loading(load) if load.id == *id && load.focus_content)
    }

    fn fail(&mut self, id: PromptId) {
        *self = Self::LoadFailed { id };
    }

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
    panel_sizes: Entity<gpui_component::resizable::ResizableState>,
    list_scroll: UniformListScrollHandle,
    pub(super) window_drag: WindowDrag,
    list_focus_handle: FocusHandle,
    empty_action_focus: FocusHandle,
    list_focus_index: Option<usize>,
    prompts: PagedQueryCollection<PromptPage>,
    /// Row names, projected once per accepted page rather than every frame.
    prompt_rows: Vec<SharedString>,
    pane: PromptPane,
    pane_layout: PaneLayout,
    stacked_pane: StackedPane,
    authoring: PromptAuthoringSession,
    error: Option<SharedString>,
    save_task: Option<Task<()>>,
    pending_copy: Option<PromptId>,
    detail_busy: BusyRetry,
    copy_busy: BusyRetry,
    copied: CopiedFeedback,
    /// The harnesses the page shows this prompt's command for.
    pub(super) harness_uses: Entity<HarnessUses>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PromptViewEvent> for PromptView {}

impl PromptView {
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
        if let LibraryQueryKey::PromptDetail(id) = key
            && let Some(copy_id) = self
                .pending_copy
                .as_ref()
                .filter(|copy| copy.as_str() == id)
                .cloned()
            && let Some(snapshot) = handle.snapshot::<Prompt>(key)
        {
            match observe(snapshot) {
                Observed::Busy { .. } => self.copy_busy_or_fail(cx),
                Observed::Failed { error, .. } => {
                    tracing::warn!(%error, "a copied prompt could not be read");
                    self.fail_copy(cx);
                }
                Observed::Ready(prompt) => {
                    self.pending_copy = None;
                    copy_prompt_from_list(&prompt, window, cx);
                }
                Observed::NeedsRead(_) => {
                    if !handle.request_prompt_detail(&copy_id) {
                        self.copy_busy_or_fail(cx);
                    }
                }
                Observed::Waiting(_) => {}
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
            match observe(snapshot) {
                Observed::Busy { .. } => {
                    self.detail_busy(&id, cx);
                    cx.notify();
                }
                Observed::Failed { error, .. } => {
                    if matches!(error.failure_class(), FailureClass::NotFound) {
                        // Deleted elsewhere, so this page never saw it go: it closes as a delete
                        // here closes it.
                        self.close_editor(cx);
                        cx.emit(PromptViewEvent::OpenChanged);
                    } else {
                        tracing::warn!(%error, "the chosen prompt could not be read");
                        self.fail_detail(id);
                    }
                    cx.notify();
                }
                Observed::Ready(prompt) => {
                    self.detail_busy.reset();
                    self.accept_prompt(Arc::unwrap_or_clone(prompt), window, cx);
                    cx.notify();
                }
                Observed::NeedsRead(_) => self.request_detail(&id, &handle, cx),
                Observed::Waiting(_) => {}
            }
        }
    }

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
                library.request_handle(cx),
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
        let harness_uses = cx.new(HarnessUses::new);
        let uses_subscription = cx.observe(&harness_uses, |_, _, cx| cx.notify());
        Self {
            data_root,
            query,
            title,
            description,
            body,
            panel_sizes,
            list_scroll: UniformListScrollHandle::new(),
            window_drag: WindowDrag::default(),
            list_focus_handle: cx.focus_handle(),
            empty_action_focus: cx.focus_handle(),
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
            copied: CopiedFeedback::default(),
            harness_uses,
            _subscriptions: vec![
                library_subscription,
                query_subscription,
                title_subscription,
                description_subscription,
                body_subscription,
                panel_subscription,
                uses_subscription,
            ],
        }
    }

    pub(crate) fn navigation_state(&self, cx: &App) -> (String, Option<String>) {
        (
            self.query.read(cx).value().to_string(),
            self.selected_prompt_id().map(|id| id.as_str().to_owned()),
        )
    }

    fn selected_prompt_id(&self) -> Option<&PromptId> {
        self.pane.chosen_id().or_else(|| {
            self.pane
                .is_editing()
                .then(|| self.authoring.baseline().map(|prompt| &prompt.id))
                .flatten()
        })
    }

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

    pub(crate) fn refresh_harness_connection(&self, cx: &mut Context<Self>) {
        self.harness_uses.update(cx, |uses, cx| uses.refresh(cx));
    }

    pub(crate) const fn harness_uses(&self) -> &Entity<HarnessUses> {
        &self.harness_uses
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

    pub(super) fn retry_failed_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let PromptPane::LoadFailed { id, .. } = &self.pane {
            let id = id.clone();
            self.open_prompt(&id, window, cx);
        }
    }

    pub(super) fn retry_prompts(&mut self, cx: &mut Context<Self>) {
        let update = self.prompts.retry();
        self.prompts_changed(update, cx);
    }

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

    fn holds_edits(&self) -> bool {
        self.is_busy() || self.authoring.is_dirty()
    }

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

    #[cfg(test)]
    pub(crate) const fn is_editing(&self) -> bool {
        self.pane.is_editing()
    }

    pub(crate) fn new_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A refused draft leaves the open prompt, and the reason, in view.
        self.stacked_pane = StackedPane::Detail;
        if self.block_for_pending_edits(cx) {
            return;
        }
        self.authoring.new_prompt();
        self.set_editor_text(("", "", ""), false, window, cx);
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

    fn request_detail(&mut self, id: &PromptId, handle: &LibraryRequestHandle, cx: &Context<Self>) {
        if !handle.request_prompt_detail(id) {
            self.detail_busy(id, cx);
        }
    }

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

    fn fail_detail(&mut self, id: PromptId) {
        self.authoring.close();
        self.pane.fail(id);
    }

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

    fn fail_copy(&mut self, cx: &mut Context<Self>) {
        self.pending_copy = None;
        self.error = Some(PROMPT_COPY_FAILED.into());
        cx.notify();
    }

    fn shows_prompt(&self, id: &PromptId) -> bool {
        self.pane.is_loading(id)
            || (self.pane.is_editing()
                && self.authoring.baseline().map(|prompt| &prompt.id) == Some(id))
    }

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

    fn show_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_prompt(id) {
            return;
        }
        self.open_prompt(id, window, cx);
    }

    fn open_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        if self.block_for_pending_edits(cx) {
            return;
        }
        let Some(request_handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        let key = LibraryQueryKey::PromptDetail(id.as_str().to_owned());
        let cached_snapshot = request_handle.snapshot::<Prompt>(&key);
        let can_reuse_clean_cache = cached_snapshot
            .as_ref()
            .is_some_and(QuerySnapshot::is_ready);
        let cached_prompt = cached_snapshot.and_then(QuerySnapshot::into_data);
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

    fn copy_prompt(&mut self, id: &PromptId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(request_handle) = self.prompts.request_handle().cloned() else {
            return;
        };
        let key = LibraryQueryKey::PromptDetail(id.as_str().to_owned());
        if let Some(prompt) = request_handle
            .snapshot::<Prompt>(&key)
            .and_then(QuerySnapshot::ready_data)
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
                        this.error = Some(crate::presenters::LIBRARY_REOPENING.into());
                        cx.notify();
                        return;
                    };
                    let Some(receiver) = handle.mutate_prompt(PromptMutation::Delete {
                        id: prompt.id.clone(),
                        expected: engine::content::ContentPrecondition::from_prompt(&prompt),
                    }) else {
                        this.error = Some(crate::presenters::LIBRARY_BUSY.into());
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
            if self.authoring.is_dirty() {
                self.error = Some(crate::presenters::LIBRARY_REOPENING.into());
                cx.notify();
            }
            return;
        };
        let Some((save, mutation)) = self.authoring.begin_save() else {
            return;
        };
        let Some(receiver) = request_handle.mutate_prompt(mutation) else {
            self.authoring.reject_save(save);
            self.error = Some(crate::presenters::LIBRARY_BUSY.into());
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
                        (&prompt.name, editable_description(prompt), &prompt.content),
                        true,
                        window,
                        cx,
                    );
                }
                self.refresh(cx);
                // Keep keyboard focus in the editor after Save (clicking Save removes that button).
                let in_editor = self.title.read(cx).focus_handle(cx).is_focused(window)
                    || self
                        .description
                        .read(cx)
                        .focus_handle(cx)
                        .is_focused(window)
                    || self.body.read(cx).focus_handle(cx).is_focused(window);
                if !in_editor {
                    self.body.read(cx).focus_handle(cx).focus(window, cx);
                }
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

    pub(super) fn cancel_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || !self.authoring.is_dirty() {
            return;
        }
        self.discard_confirmed(window, cx);
        if self.pane.is_editing() {
            self.body.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.show_list(window, cx);
        }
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

    /// Shows `name`, `description` and `content`. With `same_prompt`, a field that already holds
    /// its text is left alone: setting it would move the caret to the start and drop its undo
    /// history under someone still typing.
    fn set_editor_text(
        &self,
        (name, description, content): (&str, &str, &str),
        same_prompt: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        for (field, text) in [(&self.title, name), (&self.description, description)] {
            if !same_prompt || *field.read(cx).text() != *text {
                field.update(cx, |state, cx| state.set_value(text.to_owned(), window, cx));
            }
        }
        if !same_prompt || *self.body.read(cx).text() != *content {
            self.body.update(cx, |state, cx| {
                state.set_value(content.to_owned(), window, cx);
            });
        }
    }

    fn accept_prompt(&mut self, prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) {
        let same_prompt = self
            .authoring
            .baseline()
            .is_some_and(|open| open.id == prompt.id);
        self.set_editor_text(
            (&prompt.name, editable_description(&prompt), &prompt.content),
            same_prompt,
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

fn copy_prompt_from_list(prompt: &Prompt, window: &mut Window, cx: &mut App) {
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(prompt.content.clone()));
    window.push_notification(
        gpui_component::notification::Notification::success(format!("Copied “{}”", prompt.name)),
        cx,
    );
}

impl PromptView {
    fn copy_open_prompt(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            self.body.read(cx).value().to_string(),
        ));
        self.copied.show((), |view: &mut Self| &mut view.copied, cx);
    }

    fn shows_copied(&self) -> bool {
        self.copied.shows(&())
    }
}

impl PromptView {
    pub(crate) fn set_pane_layout(&mut self, layout: PaneLayout, cx: &mut Context<Self>) {
        if self.pane_layout != layout {
            self.pane_layout = layout;
            cx.notify();
        }
    }

    fn show_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stacked_pane = StackedPane::List;
        if self.prompts.entries().is_empty()
            && matches!(self.pane, PromptPane::Empty)
            && self.query.read(cx).value().trim().is_empty()
        {
            self.empty_action_focus.focus(window, cx);
        } else {
            self.list_focus_handle.focus(window, cx);
        }
        cx.notify();
    }
}

impl PromptView {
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
