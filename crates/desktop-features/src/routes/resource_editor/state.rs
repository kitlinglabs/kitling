//! Resource editor inputs and authoring state. The `drafts` module adds its local-draft work.

use crate::debounce::Debounced;
use crate::routes::library::library_session_controller::LibrarySessionController;
use desktop_app::resource_edit_session::drafts::{DraftFailure, DraftPersistence, DraftTracker};
use desktop_app::resource_edit_session::{
    DraftField, ResourceEditSnapshot, authoring::AuthoringEditIdentity,
    authoring::AuthoringRecoveryRequest, authoring::AuthoringSaveCompletion,
    authoring::AuthoringSaveOutcome, authoring::AuthoringSaveRequest,
    authoring::AuthoringSaveRequestError, authoring::ResourceAuthoringSession,
};
use desktop_ui::primitives::input_state::AnyInputStateExt as _;
use domain::{
    identifiers::{DraftId, ResourceId, ResourceSlug, RevisionId},
    resource::{InvocationPolicy, ResourceKind},
};
use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, SharedString, Subscription, Window,
};
use gpui_component::{
    input::{AnyInputState, InputEvent, InputState, TextareaState},
    text::TextViewState,
};

use super::drafts::clear_host_draft;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EditorSurface {
    Preview,
    #[default]
    Markdown,
}

const EDIT_DESCRIPTION_PLACEHOLDER: &str = "Describe its purpose and when it applies";
const EDIT_TAGS_PLACEHOLDER: &str = "e.g. security, frontend, code-review";
const EDIT_INSTRUCTIONS_PLACEHOLDER: &str = "Write the instructions in Markdown";

/// The name field's message for a name the domain refuses ([`ResourceName::for_authoring`]).
///
/// [`ResourceName::for_authoring`]: domain::identifiers::ResourceName::for_authoring
pub(crate) const NAME_TOO_SHORT: &str = "Enter a name of at least two characters, on one line.";
/// The name field's message, shown as the person types, for a new Resource's name without an
/// ASCII letter or digit to derive its identifier from.
pub(crate) const NAME_WITHOUT_ASCII_LETTER_OR_DIGIT: &str =
    "Use at least one letter (a–z) or number so AI harnesses can call it.";
/// The description field's message when a Skill that loads on its own has none.
pub(crate) const DESCRIPTION_REQUIRED: &str =
    "Describe when to use it. AI harnesses read this to decide when to load it on their own.";

/// What Claude Code calls a new `kind` named `name` through Kitling's plugin `plugin`, shown
/// under the create dialog's name as it is typed: `Claude Code calls it /kitling:review` for a
/// Skill or Command, `kitling:review` for an Agent. `None` for an Instruction, which keeps a
/// fixed file name, and for a name with no identifier to show yet.
pub(crate) fn invocation_line(plugin: &str, kind: ResourceKind, name: &str) -> Option<String> {
    if kind == ResourceKind::Instruction || !ResourceSlug::follows_name(name) {
        return None;
    }
    let slug = ResourceSlug::for_invocation(name, kind);
    let slash = if kind == ResourceKind::Agent { "" } else { "/" };
    Some(format!("Claude Code calls it {slash}{plugin}:{slug}"))
}

/// Whether a new Resource's typed `name` can give no identifier: something is typed, but no
/// ASCII letter or digit.
fn lacks_identifier(name: &str) -> bool {
    !name.trim().is_empty() && !ResourceSlug::follows_name(name)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditorDraft {
    pub(crate) kind: ResourceKind,
    pub(crate) name: String,
    pub(crate) description: String,
    pub(crate) tags: String,
    pub(crate) content: String,
}

impl EditorDraft {
    pub(crate) const fn empty(kind: ResourceKind) -> Self {
        Self {
            kind,
            name: String::new(),
            description: String::new(),
            tags: String::new(),
            content: String::new(),
        }
    }

    pub(crate) fn snapshot(&self) -> ResourceEditSnapshot {
        ResourceEditSnapshot::new(
            self.name.clone(),
            self.description.clone(),
            desktop_app::resource_edit_session::parse_tags(&self.tags),
            self.content.clone(),
        )
    }
}

/// What an admitted edit does to the stored recovery draft.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EditorDraftTransition {
    None,
    Persist(AuthoringEditIdentity),
    Clear {
        resource_id: ResourceId,
        draft_id: DraftId,
        session_generation: u64,
        draft_generation: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EditorDraftWriteIdentity {
    pub(crate) resource_id: ResourceId,
    pub(crate) base_revision_id: RevisionId,
    pub(crate) base_bundle_digest: String,
    pub(crate) draft_id: DraftId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EditorSaveCompletionAdmission {
    pub(crate) draft_to_clear: Option<DraftId>,
}

#[derive(Clone, Debug)]
pub(crate) struct InstructionEditorContext {
    pub(crate) harness: domain::harness::HarnessId,
    pub(crate) shared_with: Vec<domain::harness::HarnessId>,
    /// The native file, "AGENTS.md"; `None` for instructions not saved yet.
    pub(crate) file_name: Option<String>,
}

impl InstructionEditorContext {
    /// Every harness that reads these instructions, this one first.
    pub(crate) fn used_by(&self) -> Vec<domain::harness::HarnessId> {
        std::iter::once(self.harness)
            .chain(self.shared_with.iter().copied())
            .collect()
    }
}

/// Forwards an edit in one editor input to the editor state.
fn on_input_event(
    state: &mut ResourceEditorState,
    field: DraftField,
    event: &InputEvent,
    cx: &mut Context<ResourceEditorState>,
) {
    if matches!(event, InputEvent::Change) {
        state.field_changed(field, cx);
        if field == DraftField::Content && state.instruction_context.is_some() {
            // The instruction editor shows the length as you type; redraw only when it changes.
            let lines = state.content.read(cx).value().lines().count();
            if lines != state.instruction_lines {
                state.instruction_lines = lines;
                cx.notify();
            }
        }
    }
}

pub struct ResourceEditorState {
    /// The window's Library session, which takes the editor's draft requests.
    pub(super) library: Entity<LibrarySessionController>,
    pub(crate) instruction_context: Option<InstructionEditorContext>,
    /// The instruction text's line count at the last redraw.
    instruction_lines: usize,
    /// The instruction editor shows its version history in place of the text.
    pub(crate) instruction_history_open: bool,
    pub(super) authoring: ResourceAuthoringSession,
    pub(super) surface: EditorSurface,
    pub(super) name: Entity<InputState>,
    pub(super) description: Entity<TextareaState>,
    pub(super) tags: Entity<InputState>,
    pub(super) content: Entity<TextareaState>,
    pub(super) preview: Entity<TextViewState>,
    /// The content `preview` was built from, for the preview's accessibility tree.
    pub(super) preview_source: SharedString,
    pub(super) preview_truncated: bool,
    pub(super) drafts: DraftTracker,
    pub(super) name_error: Option<SharedString>,
    /// The description field's message: a Skill that loads on its own was saved without one.
    pub(super) description_error: Option<SharedString>,
    pub(super) track_input_changes: bool,
    pub(super) draft_write: Debounced,
    _subscriptions: Vec<Subscription>,
    pub(crate) error: Option<SharedString>,
}

impl ResourceEditorState {
    pub(crate) fn set_values(&self, draft: &EditorDraft, window: &mut Window, cx: &mut App) {
        for (input, value) in [
            (AnyInputState::from(self.name.clone()), &draft.name),
            (self.description.clone().into(), &draft.description),
            (self.tags.clone().into(), &draft.tags),
            (self.content.clone().into(), &draft.content),
        ] {
            input.set_value(value, window, cx);
        }
    }

    pub(crate) fn for_window(
        library: Entity<LibrarySessionController>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let description = cx.new(|cx| TextareaState::new(window, cx).rows(3));
        let tags = cx.new(|cx| InputState::new(window, cx));
        let content = cx.new(|cx| TextareaState::new(window, cx).rows(12));
        let preview = cx.new(|cx| TextViewState::markdown("_No content yet._", cx));
        let subscriptions = vec![
            cx.subscribe(&name, |state, _, event, cx| {
                on_input_event(state, DraftField::Name, event, cx);
            }),
            cx.subscribe(&description, |state, _, event, cx| {
                on_input_event(state, DraftField::Description, event, cx);
            }),
            cx.subscribe(&tags, |state, _, event, cx| {
                on_input_event(state, DraftField::Tags, event, cx);
            }),
            cx.subscribe(&content, |state, _, event, cx| {
                on_input_event(state, DraftField::Content, event, cx);
            }),
        ];
        Self {
            library,
            authoring: ResourceAuthoringSession::default(),
            instruction_context: None,
            instruction_lines: 0,
            instruction_history_open: false,
            surface: EditorSurface::Markdown,
            name,
            description,
            tags,
            content,
            preview,
            preview_source: SharedString::default(),
            preview_truncated: false,
            drafts: DraftTracker::default(),
            name_error: None,
            description_error: None,
            track_input_changes: false,
            draft_write: Debounced::default(),
            _subscriptions: subscriptions,
            error: None,
        }
    }

    pub(crate) fn begin_save(
        &mut self,
        draft: &EditorDraft,
        create_invocation_policy: InvocationPolicy,
        project_id: Option<String>,
    ) -> Result<AuthoringSaveRequest, AuthoringSaveRequestError> {
        // An edit is refused only when no session is open or draft generations ran out; the
        // latter is already reported as the draft error.
        self.edit(draft)
            .map_err(|_| AuthoringSaveRequestError::Inactive)?;
        let result = self
            .authoring
            .begin_save(create_invocation_policy, project_id);
        match result {
            Ok(request) => {
                self.name_error = None;
                self.description_error = None;
                Ok(request)
            }
            Err(AuthoringSaveRequestError::InvalidName) => {
                self.name_error = Some(NAME_TOO_SHORT.into());
                Err(AuthoringSaveRequestError::InvalidName)
            }
            Err(AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit) => {
                self.name_error = Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT.into());
                Err(AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit)
            }
            Err(AuthoringSaveRequestError::MissingDescription) => {
                self.name_error = None;
                self.description_error = Some(DESCRIPTION_REQUIRED.into());
                Err(AuthoringSaveRequestError::MissingDescription)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) fn begin(
        &mut self,
        intent: ResourceAuthoringIntent,
        draft: &EditorDraft,
    ) -> Result<u64, &'static str> {
        let session_generation = self.authoring.begin(intent, draft.kind, draft.snapshot())?;
        self.reset_editing();
        Ok(session_generation)
    }

    /// Starts an editor session for `draft` and loads it into the inputs; a refusal is surfaced
    /// as the editor error.
    pub(crate) fn start_editor(
        &mut self,
        intent: ResourceAuthoringIntent,
        draft: &EditorDraft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        cx.notify();
        if let Err(error) = self.begin(intent, draft) {
            self.set_error(error);
            return false;
        }
        self.clear_error();
        self.set_values(draft, window, cx);
        self.track_input_changes = true;
        true
    }

    fn reset_editing(&mut self) {
        self.instruction_context = None;
        self.instruction_history_open = false;
        self.surface = EditorSurface::Markdown;
        self.preview_truncated = false;
        self.drafts = DraftTracker::default();
        self.name_error = None;
        self.description_error = None;
        self.track_input_changes = false;
        self.draft_write.cancel();
    }

    /// Applies an edit to one input. Only that field is read and copied into the session.
    pub(crate) fn field_changed(&mut self, field: DraftField, cx: &mut Context<Self>) {
        let value = match field {
            DraftField::Name => self.name.read(cx).value(),
            DraftField::Description => self.description.read(cx).value(),
            DraftField::Tags => self.tags.read(cx).value(),
            DraftField::Content => self.content.read(cx).value(),
        };

        let transition = self.apply_field(field, &value);
        self.settle_edit(transition, cx);
    }

    /// Re-reads every input, as tests do after setting them all at once.
    #[cfg(test)]
    pub(crate) fn input_changed(&mut self, cx: &mut Context<Self>) {
        let draft = self.current_draft(cx);
        let transition = self.apply_input(&draft);
        self.settle_edit(transition, cx);
    }

    fn settle_edit(&mut self, transition: EditorDraftTransition, cx: &mut Context<Self>) {
        match transition {
            EditorDraftTransition::None => {}
            EditorDraftTransition::Persist(edit) => self.schedule_draft_write(edit, cx),
            EditorDraftTransition::Clear {
                resource_id,
                draft_id,
                session_generation,
                draft_generation,
            } => {
                let edit = AuthoringEditIdentity {
                    session_generation,
                    draft_generation,
                };
                let handle = self.library.read(cx).request_handle();
                clear_host_draft(self, Some(edit), resource_id, draft_id, handle, cx);
            }
        }
        cx.notify();
    }

    fn accepts_input(&self) -> bool {
        self.track_input_changes && self.intent().is_some()
    }

    fn apply_field(&mut self, field: DraftField, value: &str) -> EditorDraftTransition {
        if !self.accepts_input() {
            return EditorDraftTransition::None;
        }
        self.revise_field_message(field, value);
        let edited = self.authoring.edit_field(field, value);
        self.after_edit(edited)
    }

    fn apply_input(&mut self, draft: &EditorDraft) -> EditorDraftTransition {
        if !self.accepts_input() {
            return EditorDraftTransition::None;
        }
        self.revise_field_message(DraftField::Name, &draft.name);
        self.revise_field_message(DraftField::Description, &draft.description);
        let edited = self.authoring.edit(draft.kind, draft.snapshot());
        self.after_edit(edited)
    }

    /// Updates a field's message for its typed `value`: in the create dialog a name with no
    /// identifier to derive is said at once; a typed name or description clears its own message.
    fn revise_field_message(&mut self, field: DraftField, value: &str) {
        let creates = matches!(self.intent(), Some(ResourceAuthoringIntent::Create));
        match field {
            DraftField::Name if creates && lacks_identifier(value) => {
                self.name_error = Some(NAME_WITHOUT_ASCII_LETTER_OR_DIGIT.into());
            }
            DraftField::Name if !value.trim().is_empty() => self.name_error = None,
            DraftField::Description if !value.trim().is_empty() => self.description_error = None,
            DraftField::Name | DraftField::Description | DraftField::Tags | DraftField::Content => {
            }
        }
    }

    /// Drops the description's message once it no longer applies: the Resource stopped being a
    /// Skill that loads on its own.
    pub(crate) fn clear_description_error(&mut self) {
        self.description_error = None;
    }

    /// Records the draft state an admitted edit leaves and says what to do with the stored draft.
    fn after_edit(
        &mut self,
        edited: Result<AuthoringEditIdentity, &'static str>,
    ) -> EditorDraftTransition {
        let identity = match edited {
            Ok(identity) => identity,
            Err(error) => {
                self.draft_write.cancel();
                self.set_draft_error(error);
                return EditorDraftTransition::None;
            }
        };
        let update_identity = self.authoring.update_identity().and_then(|update| {
            ResourceId::try_new(update.resource_id)
                .ok()
                .map(|resource_id| (resource_id, update.draft_id))
        });
        if self.authoring.is_dirty() {
            self.drafts.set(DraftPersistence::Dirty);
            return update_identity.map_or(EditorDraftTransition::None, |_| {
                EditorDraftTransition::Persist(identity)
            });
        }
        self.draft_write.cancel();
        let Some((resource_id, draft_id)) = update_identity else {
            self.drafts.set(DraftPersistence::Clean);
            return EditorDraftTransition::None;
        };
        self.drafts.set(DraftPersistence::Saving);
        draft_id.map_or(EditorDraftTransition::None, |draft_id| {
            EditorDraftTransition::Clear {
                resource_id,
                draft_id,
                session_generation: identity.session_generation,
                draft_generation: identity.draft_generation,
            }
        })
    }

    pub(crate) fn draft_write_identity(
        &self,
        session_generation: u64,
        draft_generation: u64,
    ) -> Option<EditorDraftWriteIdentity> {
        if !self.accepts_completion(session_generation, draft_generation) {
            return None;
        }
        let identity = self.authoring.update_identity()?;
        Some(EditorDraftWriteIdentity {
            resource_id: ResourceId::try_new(identity.resource_id).ok()?,
            base_revision_id: identity.expected_head_revision_id,
            base_bundle_digest: identity.base_bundle_digest,
            draft_id: identity.draft_id?,
        })
    }

    /// The Markdown input, for tests outside the editor.
    #[cfg(test)]
    pub(crate) const fn content_input(&self) -> &Entity<TextareaState> {
        &self.content
    }

    pub(crate) fn clear(&mut self) {
        self.authoring.clear();
        self.reset_editing();
    }

    pub(crate) fn accepts_completion(
        &self,
        session_generation: u64,
        draft_generation: u64,
    ) -> bool {
        self.authoring
            .accepts_generation(session_generation, draft_generation)
    }

    pub(crate) fn intent(&self) -> Option<&ResourceAuthoringIntent> {
        self.authoring.intent()
    }

    pub(crate) fn kind(&self) -> ResourceKind {
        self.authoring.kind().unwrap_or(ResourceKind::Skill)
    }

    pub(crate) fn draft_id(&self) -> Option<&DraftId> {
        self.authoring.draft_id()
    }

    pub(crate) fn set_draft_id(&mut self, draft_id: DraftId) {
        self.authoring.set_draft_id(draft_id);
    }

    pub(crate) fn current_draft(&self, cx: &App) -> EditorDraft {
        EditorDraft {
            kind: self.kind(),
            name: self.name.read(cx).value().to_string(),
            description: self.description.read(cx).value().to_string(),
            tags: self.tags.read(cx).value().to_string(),
            content: self.content.read(cx).value().to_string(),
        }
    }

    pub(crate) fn edit(
        &mut self,
        draft: &EditorDraft,
    ) -> Result<AuthoringEditIdentity, &'static str> {
        match self.authoring.edit(draft.kind, draft.snapshot()) {
            Ok(identity) => Ok(identity),
            Err(error) => {
                self.set_draft_error(error);
                Err(error)
            }
        }
    }

    /// Whether the inputs differ from the saved baseline. Compares the inputs' ropes in place, so
    /// a render can ask without copying the document; only the short tag text is materialized,
    /// to parse it.
    pub(crate) fn is_dirty(&self, cx: &App) -> bool {
        self.authoring.would_be_dirty_inputs(
            self.kind(),
            self.name.read(cx).text(),
            self.description.read(cx).text(),
            &self.tags.read(cx).value(),
            self.content.read(cx).text(),
        )
    }

    pub(crate) fn admit_save_completion(
        &self,
        request: &AuthoringSaveRequest,
    ) -> Option<EditorSaveCompletionAdmission> {
        if !self.authoring.accepts_save_completion(request) {
            return None;
        }
        let draft_to_clear = if self.authoring.save_matches_latest_edit(request) {
            request.draft_id().cloned()
        } else {
            None
        };
        Some(EditorSaveCompletionAdmission { draft_to_clear })
    }

    pub(crate) fn complete_save(
        &mut self,
        request: AuthoringSaveRequest,
        outcome: AuthoringSaveOutcome,
    ) -> AuthoringSaveCompletion {
        let completion = self.authoring.complete_save(request, outcome);
        match completion {
            AuthoringSaveCompletion::Committed {
                has_newer_edits: true,
            } => self.drafts.set(DraftPersistence::Dirty),
            AuthoringSaveCompletion::Committed {
                has_newer_edits: false,
            } => self.drafts.set(DraftPersistence::Clean),
            AuthoringSaveCompletion::Conflict
            | AuthoringSaveCompletion::Stale
            | AuthoringSaveCompletion::Failed => {}
        }
        completion
    }

    pub(crate) fn recovery_request(
        &self,
        resource_id: &ResourceId,
    ) -> Option<AuthoringRecoveryRequest> {
        self.authoring.recovery_request(resource_id)
    }

    pub(crate) fn accepts_recovery(&self, request: &AuthoringRecoveryRequest) -> bool {
        self.authoring.accepts_recovery(request)
    }

    pub(crate) fn begin_recovery_application(
        &mut self,
        request: &AuthoringRecoveryRequest,
    ) -> bool {
        if !self.accepts_recovery(request) {
            return false;
        }
        self.track_input_changes = false;
        self.draft_write.cancel();
        true
    }

    pub(crate) fn apply_recovered_draft(
        &mut self,
        request: &AuthoringRecoveryRequest,
        draft: &EditorDraft,
        draft_id: DraftId,
        draft_generation: u64,
        compatible: bool,
    ) -> bool {
        if !self.accepts_recovery(request) {
            return false;
        }
        self.authoring
            .restore_draft(draft.kind, draft.snapshot(), draft_id, draft_generation);
        self.drafts.set(if compatible {
            DraftPersistence::Clean
        } else {
            DraftPersistence::Dirty
        });
        self.surface = EditorSurface::Markdown;
        self.track_input_changes = true;
        true
    }

    pub(crate) fn transition_surface(
        &mut self,
        surface: EditorSurface,
        preview: Option<(Entity<TextViewState>, bool)>,
    ) {
        if let Some((preview, truncated)) = preview {
            self.preview = preview;
            self.preview_truncated = truncated;
        }
        self.surface = surface;
    }

    pub(crate) fn pause_autosave(&mut self) {
        self.draft_write.cancel();
    }

    /// Restarts the draft write [`Self::pause_autosave`] cancelled, for an edit still unsaved.
    pub(crate) fn resume_autosave(&mut self, cx: &Context<Self>) {
        if self.authoring.is_dirty() && self.authoring.update_identity().is_some() {
            let edit = AuthoringEditIdentity {
                session_generation: self.authoring.session_generation(),
                draft_generation: self.authoring.draft_generation(),
            };
            self.schedule_draft_write(edit, cx);
        }
    }

    pub(crate) const fn is_saving(&self) -> bool {
        self.authoring.is_saving()
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
    }

    pub(crate) fn set_error(&mut self, error: impl Into<SharedString>) {
        self.error = Some(error.into());
    }

    pub(crate) fn reset_for_library_switch(&mut self) {
        self.error = None;
        self.clear();
    }

    pub(crate) const fn drafts(&self) -> &DraftTracker {
        &self.drafts
    }

    /// The local-draft failure the editor shows, if any.
    pub(crate) fn draft_error(&self) -> Option<SharedString> {
        self.drafts
            .failure()
            .map(|failure| crate::presenters::draft_failure_message(failure).into())
    }

    /// The local-draft state and the failure the editor shows, if any.
    #[cfg(test)]
    pub(crate) fn draft_status(&self) -> (DraftPersistence, Option<SharedString>) {
        (self.drafts.persistence(), self.draft_error())
    }

    pub(crate) fn set_draft_error(&mut self, error: impl Into<String>) {
        self.drafts.fail(DraftFailure::Message(error.into()));
    }

    /// Changes the draft kind; returns whether it changed.
    pub(crate) fn set_kind(&mut self, kind: ResourceKind, cx: &mut Context<Self>) -> bool {
        if self.kind() == kind {
            return false;
        }
        // Only a Skill needs a description, so another kind drops the message.
        self.description_error = None;
        let mut draft = self.current_draft(cx);
        draft.kind = kind;
        let transition = self.apply_input(&draft);
        self.settle_edit(transition, cx);
        self.kind() == kind
    }

    pub(crate) fn set_surface(
        &mut self,
        surface: EditorSurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if surface == EditorSurface::Preview {
            let content = self.content.read(cx).value();
            let preview = build_editor_preview(&content, cx);
            self.preview_source = content;
            self.transition_surface(surface, Some(preview));
        } else {
            self.transition_surface(surface, None);
            self.content.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn inputs(&self) -> [AnyInputState; 4] {
        [
            self.name.clone().into(),
            self.description.clone().into(),
            self.tags.clone().into(),
            self.content.clone().into(),
        ]
    }

    /// Placeholders for editing an existing Resource (the name never has one).
    pub(crate) fn set_edit_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        let [_, description, tags, content] = self.inputs();
        for (input, placeholder) in [
            (description, EDIT_DESCRIPTION_PLACEHOLDER),
            (tags, EDIT_TAGS_PLACEHOLDER),
            (content, EDIT_INSTRUCTIONS_PLACEHOLDER),
        ] {
            input.set_placeholder(placeholder, window, cx);
        }
    }

    pub(crate) fn clear_placeholders(&self, window: &mut Window, cx: &mut Context<Self>) {
        for input in self.inputs() {
            input.set_placeholder("", window, cx);
        }
    }
}

pub(crate) fn build_editor_preview(
    content: &str,
    cx: &mut App,
) -> (Entity<gpui_component::text::TextViewState>, bool) {
    let (preview, truncated) =
        crate::routes::resources::resource_presenters::detail_content_preview(
            crate::routes::resources::resource_presenters::resource_content_body(content),
        );
    let preview = if preview.trim().is_empty() {
        "_No content yet._".to_owned()
    } else {
        preview
    };
    (
        cx.new(|cx| gpui_component::text::TextViewState::markdown(&preview, cx)),
        truncated,
    )
}

#[cfg(test)]
mod tests;
