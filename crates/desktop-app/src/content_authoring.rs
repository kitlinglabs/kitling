pub mod admission;

use admission::{
    ContentEditorSession, ContentLibrary, ContentOperationToken, ContentSaveCompletion,
    ContentSaveToken,
};
use domain::{
    inputs::{CreatePromptInput, UpdatePromptInput},
    prompt_context::{ContentFormat, ContextDocument, Prompt},
};
use engine::{
    content::ContentPrecondition,
    contexts::{ContextMutation, ContextMutationOutcome},
    prompts::{PromptMutation, PromptMutationOutcome},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthoringCompletion {
    Stale,
    Saved,
    NewerEdits,
    Conflict,
    UnexpectedOutcome,
}

/// The per-type hooks one authoring session needs from the content it edits.
pub trait AuthoredContent: Sized {
    /// The editable text. The content format is not editable, so a save keeps the baseline's.
    type Text;
    type Mutation;
    type Outcome;

    fn text(&self) -> Self::Text;
    /// Whether `draft` differs from `baseline`, or from a new item when there is none.
    fn is_dirty(draft: &Self::Text, baseline: Option<&Self>) -> bool;
    /// Whether `draft` holds enough to be saved at all.
    fn is_saveable(draft: &Self::Text) -> bool;
    fn save_mutation(draft: &Self::Text, baseline: Option<&Self>) -> Option<Self::Mutation>;
    /// The saved item and whether it is a conflict, or `None` for an unexpected outcome.
    fn saved(outcome: Self::Outcome) -> Option<(Self, bool)>;
    /// Whether `saved` answers a save of `baseline`.
    fn answers(baseline: Option<&Self>, saved: &Self) -> bool;
}

/// One editor's baseline, local draft, and save admission for a Prompt or Context document.
pub struct AuthoringSession<T: AuthoredContent> {
    baseline: Option<T>,
    draft: Option<T::Text>,
    admission: ContentEditorSession,
}

pub type PromptAuthoringSession = AuthoringSession<Prompt>;
pub type ContextAuthoringSession = AuthoringSession<ContextDocument>;

impl<T: AuthoredContent> Default for AuthoringSession<T> {
    fn default() -> Self {
        Self {
            baseline: None,
            draft: None,
            admission: ContentEditorSession::default(),
        }
    }
}

impl<T: AuthoredContent> AuthoringSession<T> {
    pub fn open(&mut self, baseline: T) {
        self.draft = Some(baseline.text());
        self.baseline = Some(baseline);
        self.admission.reset_editor();
    }

    pub fn close(&mut self) {
        self.baseline = None;
        self.draft = None;
        self.admission.reset_editor();
    }

    pub fn reset_for_library(&mut self) {
        self.close();
        self.admission.reset_for_library();
    }

    pub const fn baseline(&self) -> Option<&T> {
        self.baseline.as_ref()
    }

    pub const fn is_saving(&self) -> bool {
        self.admission.is_saving()
    }

    pub fn can_refresh(&self) -> bool {
        !self.is_saving() && !self.is_dirty()
    }

    pub fn is_dirty(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|draft| T::is_dirty(draft, self.baseline.as_ref()))
    }

    pub fn can_save(&self) -> bool {
        self.draft.as_ref().is_some_and(T::is_saveable)
            && !self.is_saving()
            && (self.baseline.is_none() || self.is_dirty())
    }

    pub fn begin_save(&mut self) -> Option<(ContentSaveToken, T::Mutation)> {
        if !self.can_save() {
            return None;
        }
        let mutation = T::save_mutation(self.draft.as_ref()?, self.baseline.as_ref())?;
        self.admission.begin_save().map(|token| (token, mutation))
    }

    pub fn complete_save(
        &mut self,
        token: ContentSaveToken,
        outcome: T::Outcome,
    ) -> AuthoringCompletion {
        if !self.admission.accepts_save(token) {
            return AuthoringCompletion::Stale;
        }
        let Some((saved, conflict)) =
            T::saved(outcome).filter(|(saved, _)| T::answers(self.baseline.as_ref(), saved))
        else {
            self.reject_save(token);
            return AuthoringCompletion::UnexpectedOutcome;
        };
        let completion = self.admission.complete_save(token);
        if !conflict && completion == ContentSaveCompletion::Current {
            self.draft = Some(saved.text());
        }
        self.baseline = Some(saved);
        if conflict {
            AuthoringCompletion::Conflict
        } else if self.is_dirty() {
            AuthoringCompletion::NewerEdits
        } else {
            AuthoringCompletion::Saved
        }
    }

    pub fn reject_save(&mut self, token: ContentSaveToken) -> bool {
        self.admission.reject_save(token)
    }

    pub fn accepts_save(&self, token: ContentSaveToken) -> bool {
        self.admission.accepts_save(token)
    }

    /// The Library this editor works on now; a switch replaces it.
    pub const fn library(&self) -> ContentLibrary {
        self.admission.library()
    }

    pub const fn is_library(&self, library: ContentLibrary) -> bool {
        self.admission.is_library(library)
    }

    pub const fn begin_mutation(&mut self) -> ContentOperationToken {
        self.admission.begin_mutation()
    }

    pub const fn accepts_mutation(&self, token: ContentOperationToken) -> bool {
        self.admission.accepts(token)
    }
}

/// Copies `value` into `target`'s existing buffer when the text differs.
fn replace_if_changed(target: &mut String, value: &str) -> bool {
    if target == value {
        return false;
    }
    value.clone_into(target);
    true
}

const DERIVED_DESCRIPTION_CHARS: usize = 160;

/// The whitespace-collapsed opening of `content`, used when a Prompt has no description. It
/// stops reading `content` once it has enough, because the editor asks on every keystroke.
fn derived_description(content: &str) -> String {
    let mut description = String::new();
    let mut remaining = DERIVED_DESCRIPTION_CHARS;
    for word in content.split_whitespace() {
        let separator = if description.is_empty() { "" } else { " " };
        for character in separator.chars().chain(word.chars()) {
            if remaining == 0 {
                return description;
            }
            description.push(character);
            remaining -= 1;
        }
    }
    description
}

/// The description the editor shows for `prompt`.
///
/// It is blank when it was derived from the content,
/// so the editor does not repeat the content's opening above it and a later save derives it
/// again from the edited content.
#[must_use]
pub fn editable_description(prompt: &Prompt) -> &str {
    if prompt.description == derived_description(&prompt.content) {
        ""
    } else {
        &prompt.description
    }
}

pub struct PromptText {
    name: String,
    description: String,
    content: String,
}

impl PromptText {
    /// The trimmed description, or one derived from the current content when it is blank.
    fn saved_description(&self) -> String {
        match self.description.trim() {
            "" => derived_description(&self.content),
            description => description.to_owned(),
        }
    }
}

impl AuthoredContent for Prompt {
    type Text = PromptText;
    type Mutation = PromptMutation;
    type Outcome = PromptMutationOutcome;

    fn text(&self) -> PromptText {
        PromptText {
            name: self.name.to_string(),
            description: editable_description(self).to_owned(),
            content: self.content.clone(),
        }
    }

    fn is_dirty(draft: &PromptText, baseline: Option<&Self>) -> bool {
        baseline.map_or_else(
            || !draft.name.is_empty() || !draft.description.is_empty() || !draft.content.is_empty(),
            |baseline| {
                draft.name != baseline.name
                    || draft.content != baseline.content
                    || draft.description != editable_description(baseline)
            },
        )
    }

    fn is_saveable(draft: &PromptText) -> bool {
        !draft.name.trim().is_empty() && !draft.content.is_empty()
    }

    fn save_mutation(draft: &PromptText, baseline: Option<&Self>) -> Option<PromptMutation> {
        Some(baseline.map_or_else(
            || PromptMutation::Create {
                input: CreatePromptInput {
                    name: draft.name.clone(),
                    description: draft.saved_description(),
                    content: draft.content.clone(),
                    content_format: ContentFormat::Markdown,
                },
            },
            |prompt| PromptMutation::Update {
                input: UpdatePromptInput {
                    id: prompt.id.clone(),
                    name: draft.name.clone(),
                    description: draft.saved_description(),
                    content: draft.content.clone(),
                    content_format: prompt.content_format,
                },
                expected: ContentPrecondition::from_prompt(prompt),
            },
        ))
    }

    fn saved(outcome: PromptMutationOutcome) -> Option<(Self, bool)> {
        match outcome {
            PromptMutationOutcome::Prompt(prompt) => Some((*prompt, false)),
            PromptMutationOutcome::Conflict(prompt) => Some((*prompt, true)),
            PromptMutationOutcome::Deleted | PromptMutationOutcome::Proposed(_) => None,
        }
    }

    fn answers(baseline: Option<&Self>, saved: &Self) -> bool {
        // A new Prompt has no identity until its first save.
        baseline.is_none_or(|baseline| baseline.id == saved.id)
    }
}

impl AuthoringSession<Prompt> {
    pub fn new_prompt(&mut self) {
        self.baseline = None;
        self.draft = Some(PromptText {
            name: String::new(),
            description: String::new(),
            content: String::new(),
        });
        self.admission.reset_editor();
    }

    /// Replaces the draft title and body. It compares before copying and reuses the draft's buffers, so
    /// an unchanged keystroke allocates nothing.
    pub fn set_text_str(&mut self, name: &str, content: &str) {
        self.set_name_str(name);
        self.set_content_str(content);
    }

    pub fn set_name_str(&mut self, name: &str) {
        self.set_field(|draft| &mut draft.name, name);
    }

    pub fn set_content_str(&mut self, content: &str) {
        self.set_field(|draft| &mut draft.content, content);
    }

    /// Replaces the draft description; a blank one is derived from the content on save.
    pub fn set_description_str(&mut self, description: &str) {
        self.set_field(|draft| &mut draft.description, description);
    }

    fn set_field(&mut self, field: fn(&mut PromptText) -> &mut String, value: &str) {
        if let Some(draft) = self.draft.as_mut()
            && replace_if_changed(field(draft), value)
        {
            self.admission.mark_edited();
        }
    }
}

impl AuthoredContent for ContextDocument {
    /// The document body.
    type Text = String;
    type Mutation = ContextMutation;
    type Outcome = ContextMutationOutcome;

    fn text(&self) -> String {
        self.body.clone()
    }

    fn is_dirty(draft: &String, baseline: Option<&Self>) -> bool {
        baseline.is_some_and(|baseline| *draft != baseline.body)
    }

    fn is_saveable(_draft: &String) -> bool {
        true
    }

    fn save_mutation(draft: &String, baseline: Option<&Self>) -> Option<ContextMutation> {
        let document = baseline?;
        Some(ContextMutation::UpdateDocument {
            id: document.id.to_string(),
            relative_path: document.relative_path.to_string(),
            name: document.name.to_string(),
            description: document.description.clone(),
            content_format: document.content_format,
            body: draft.clone(),
            expected: ContentPrecondition::from_document(document),
        })
    }

    fn saved(outcome: ContextMutationOutcome) -> Option<(Self, bool)> {
        match outcome {
            ContextMutationOutcome::Document(document) => Some((document, false)),
            ContextMutationOutcome::DocumentConflict(document) => Some((document, true)),
            _ => None,
        }
    }

    fn answers(baseline: Option<&Self>, saved: &Self) -> bool {
        baseline.is_some_and(|baseline| baseline.id == saved.id)
    }
}

impl AuthoringSession<ContextDocument> {
    /// Replaces the draft body. It compares before copying and reuses the draft's buffer, so an
    /// unchanged keystroke allocates nothing.
    pub fn set_body_str(&mut self, body: &str) {
        if let Some(draft) = self.draft.as_mut()
            && replace_if_changed(draft, body)
        {
            self.admission.mark_edited();
        }
    }

    #[must_use]
    pub fn rename_document(document: &ContextDocument, name: String) -> ContextMutation {
        ContextMutation::UpdateDocument {
            id: document.id.to_string(),
            relative_path: document.relative_path.to_string(),
            name,
            description: document.description.clone(),
            content_format: document.content_format,
            body: document.body.clone(),
            expected: ContentPrecondition::from_document(document),
        }
    }
}

/// Prompts and Context documents for tests here and in other crates.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::{ContentFormat, ContextDocument, Prompt};

    /// # Panics
    ///
    /// Never: the fixture id is valid.
    #[must_use]
    pub fn prompt(content: &str) -> Prompt {
        Prompt {
            id: domain::identifiers::PromptId::try_new("prompt-1")
                .unwrap_or_else(|error| panic!("valid id : {error}")),
            name: crate::test_id("Prompt"),
            slug: crate::test_id("prompt"),
            description: "Description".into(),
            content_format: ContentFormat::Markdown,
            content: content.into(),
            digest: crate::test_id(content),
            created_at: "created".into(),
            updated_at: content.into(),
        }
    }

    #[must_use]
    pub fn document(body: &str) -> ContextDocument {
        ContextDocument {
            id: crate::test_id("document-1"),
            collection_id: crate::test_id("collection-1"),
            relative_path: crate::test_id("document.md"),
            name: crate::test_id("Document"),
            description: String::new(),
            content_format: ContentFormat::Markdown,
            body: body.into(),
            digest: crate::test_id(body),
            token_count: 0,
            created_at: "created".into(),
            updated_at: body.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{document, prompt};
    use super::*;

    #[test]
    fn borrowed_text_updates_mark_edits_only_when_the_text_changes() {
        let mut context = ContextAuthoringSession::default();
        context.open(document("original"));
        context.set_body_str("submitted");
        let (token, _) = context.begin_save().unwrap_or_else(|| panic!("save"));
        context.set_body_str("submitted");
        assert_eq!(
            context.complete_save(
                token,
                ContextMutationOutcome::Document(document("submitted"))
            ),
            AuthoringCompletion::Saved
        );

        let mut prompt_session = PromptAuthoringSession::default();
        prompt_session.open(prompt("original"));
        prompt_session.set_text_str(&prompt("original").name, "original");
        assert!(!prompt_session.is_dirty());
        prompt_session.set_text_str(&prompt("original").name, "edited");
        assert!(prompt_session.is_dirty());
    }

    #[test]
    fn new_prompt_starts_blank_and_is_saveable_only_once_named_and_written() {
        let mut session = PromptAuthoringSession::default();
        assert!(!session.can_save());
        session.new_prompt();
        assert!(
            !session.is_dirty(),
            "an untouched draft needs no exit warning"
        );
        assert!(
            !session.can_save(),
            "an untouched draft is not a prompt yet"
        );
        assert!(session.begin_save().is_none());

        session.set_text_str("Review", "");
        assert!(session.is_dirty());
        assert!(!session.can_save(), "a prompt needs content");
        session.set_text_str("  ", "Review the change.");
        assert!(!session.can_save(), "a prompt needs a name");

        session.set_text_str("Review", "Review the change.");
        assert!(session.can_save());
        let (save, mutation) = session
            .begin_save()
            .unwrap_or_else(|| panic!("named, written prompt is saveable"));
        let PromptMutation::Create { input, .. } = mutation else {
            panic!("create");
        };
        assert_eq!(input.name, "Review");
        assert_eq!(input.content, "Review the change.");
        let result = prompt("Review the change.");
        assert_eq!(
            session.complete_save(
                save,
                PromptMutationOutcome::Prompt(Box::new(result.clone()))
            ),
            AuthoringCompletion::Saved
        );
        assert_eq!(session.baseline(), Some(&result));
        assert!(!session.can_save());
    }

    #[test]
    fn edited_description_is_saved_and_marks_the_draft_dirty() {
        let mut session = PromptAuthoringSession::default();
        session.open(prompt("Body"));
        session.set_description_str("Description");
        assert!(!session.is_dirty());
        session.set_description_str("Reviews a diff for correctness");
        assert!(session.is_dirty());
        let (_, mutation) = session.begin_save().unwrap_or_else(|| panic!("save"));
        let PromptMutation::Update { input, .. } = mutation else {
            panic!("update");
        };
        assert_eq!(input.description, "Reviews a diff for correctness");
    }

    #[test]
    fn blank_description_follows_the_current_content_on_every_save() {
        let mut created = PromptAuthoringSession::default();
        created.new_prompt();
        created.set_text_str("Review", "  Review\n\nthe   change.  ");
        let (_, mutation) = created.begin_save().unwrap_or_else(|| panic!("create"));
        let PromptMutation::Create { input, .. } = mutation else {
            panic!("create");
        };
        assert_eq!(input.description, "Review the change.");

        let mut updated = PromptAuthoringSession::default();
        updated.open(prompt("Old body"));
        updated.set_description_str("");
        updated.set_text_str("Prompt", "New body");
        let (_, mutation) = updated.begin_save().unwrap_or_else(|| panic!("update"));
        let PromptMutation::Update { input, .. } = mutation else {
            panic!("update");
        };
        assert_eq!(input.description, "New body");
    }

    /// The description is the first 160 characters of the content with every run of whitespace
    /// collapsed to one space, whatever the content's length.
    #[test]
    fn derived_description_is_the_collapsed_opening_of_the_content() {
        fn collapse_everything(content: &str) -> String {
            content
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect()
        }
        let mut inputs = vec![
            String::new(),
            "   \n\t ".to_owned(),
            "  Review\n\nthe   change.  ".to_owned(),
            "word ".repeat(400),
            "x".repeat(500),
            "é\u{3000}日本語 \r\n 🦀\t".repeat(60),
        ];
        // The cut falls before, on and after the space that follows a word.
        for word_len in 157..=162 {
            inputs.push(format!("{}  \n next word", "a".repeat(word_len)));
            inputs.push(format!("{}\u{a0}ü ü", "ü".repeat(word_len)));
        }
        for input in inputs {
            assert_eq!(
                derived_description(&input),
                collapse_everything(&input),
                "{input:?}"
            );
        }
        assert_eq!(
            derived_description(&"a b ".repeat(200)).chars().count(),
            160
        );
    }

    /// A saved description that was derived from the content is not shown again above that
    /// content, and keeps following the content after the prompt is reopened.
    #[test]
    fn a_derived_description_stays_derived_after_the_prompt_reopens() {
        let mut saved = prompt("Write the prompt your model should receive.");
        saved.description = "Write the prompt your model should receive.".into();
        assert_eq!(editable_description(&saved), "");
        assert_eq!(editable_description(&prompt("Body")), "Description");

        let mut session = PromptAuthoringSession::default();
        session.open(saved.clone());
        session.set_description_str(editable_description(&saved));
        assert!(!session.is_dirty(), "opening a prompt is not an edit");
        session.set_text_str("Prompt", "Write the prompt your model should rece");
        let (_, mutation) = session.begin_save().unwrap_or_else(|| panic!("update"));
        let PromptMutation::Update { input, .. } = mutation else {
            panic!("update");
        };
        assert_eq!(input.description, "Write the prompt your model should rece");
    }

    #[test]
    fn reverting_text_cleans_both_editors() {
        let mut prompt_session = PromptAuthoringSession::default();
        prompt_session.open(prompt("original"));
        prompt_session.set_text_str("Changed", "edited");
        assert!(prompt_session.is_dirty());
        prompt_session.set_text_str("Prompt", "original");
        assert!(!prompt_session.is_dirty());
        assert!(prompt_session.begin_save().is_none());
        let mut context = ContextAuthoringSession::default();
        context.open(document("original"));
        context.set_body_str("edited");
        assert_eq!(
            context
                .baseline()
                .unwrap_or_else(|| panic!("baseline"))
                .body,
            "original"
        );
        context.set_body_str("original");
        assert!(!context.is_dirty());
        assert!(context.begin_save().is_none());
    }

    #[test]
    fn reverted_edit_during_save_remains_a_draft_against_the_new_baseline() {
        let mut session = PromptAuthoringSession::default();
        session.open(prompt("original"));
        session.set_text_str("Prompt", "submitted");
        let (token, _) = session.begin_save().unwrap_or_else(|| panic!("save"));
        session.set_text_str("Prompt", "original");
        assert!(!session.is_dirty());
        assert!(session.is_saving());
        assert!(!session.can_refresh());
        assert_eq!(
            session.complete_save(
                token,
                PromptMutationOutcome::Prompt(Box::new(prompt("submitted")))
            ),
            AuthoringCompletion::NewerEdits
        );
        let (_, retry) = session
            .begin_save()
            .unwrap_or_else(|| panic!("reverted draft must save against new baseline"));
        let PromptMutation::Update {
            input, expected, ..
        } = retry
        else {
            panic!("update");
        };
        assert_eq!(input.content, "original");
        assert_eq!(expected.digest, "submitted");
    }

    #[test]
    fn context_conflict_advances_only_baseline_and_retry_keeps_the_draft() {
        let mut session = ContextAuthoringSession::default();
        session.open(document("original"));
        session.set_body_str("draft");
        let (token, _) = session.begin_save().unwrap_or_else(|| panic!("save"));
        let remote = document("remote");
        assert_eq!(
            session.complete_save(
                token,
                ContextMutationOutcome::DocumentConflict(remote.clone())
            ),
            AuthoringCompletion::Conflict
        );
        assert_eq!(session.baseline(), Some(&remote));
        let (_, mutation) = session.begin_save().unwrap_or_else(|| panic!("retry"));
        let ContextMutation::UpdateDocument { body, expected, .. } = mutation else {
            panic!("update");
        };
        assert_eq!(body, "draft");
        assert_eq!(expected.digest, "remote");
    }

    #[test]
    fn queue_rejection_preserves_edits_and_a_new_library_rejects_old_completions() {
        let mut session = PromptAuthoringSession::default();
        session.new_prompt();
        session.set_text_str("Draft", "Keep");
        let (token, _) = session.begin_save().unwrap_or_else(|| panic!("save"));
        assert!(session.reject_save(token));
        assert!(session.is_dirty());
        let (token, _) = session.begin_save().unwrap_or_else(|| panic!("retry"));
        session.reset_for_library();
        assert_eq!(
            session.complete_save(
                token,
                PromptMutationOutcome::Prompt(Box::new(prompt("late")))
            ),
            AuthoringCompletion::Stale
        );
        assert!(session.baseline().is_none());
        let mut context = ContextAuthoringSession::default();
        context.open(document("original"));
        context.set_body_str("keep");
        let (token, _) = context.begin_save().unwrap_or_else(|| panic!("save"));
        assert!(context.reject_save(token));
        let (token, _) = context.begin_save().unwrap_or_else(|| panic!("retry"));
        context.open(document("replacement"));
        assert_eq!(
            context.complete_save(token, ContextMutationOutcome::Document(document("late"))),
            AuthoringCompletion::Stale
        );
        assert!(!context.is_dirty());
    }

    #[test]
    fn context_save_preserves_newer_body_and_rejects_wrong_identity() {
        let mut context = ContextAuthoringSession::default();
        context.open(document("original"));
        context.set_body_str("submitted");
        let (token, _) = context.begin_save().unwrap_or_else(|| panic!("save"));
        context.set_body_str("newer");
        assert_eq!(
            context.complete_save(
                token,
                ContextMutationOutcome::Document(document("submitted"))
            ),
            AuthoringCompletion::NewerEdits
        );
        let (token, mutation) = context.begin_save().unwrap_or_else(|| panic!("retry"));
        assert!(
            matches!(mutation, ContextMutation::UpdateDocument { body, .. } if body == "newer")
        );
        let mut wrong = document("wrong");
        wrong.id = crate::test_id("other");
        assert_eq!(
            context.complete_save(token, ContextMutationOutcome::Document(wrong)),
            AuthoringCompletion::UnexpectedOutcome
        );
        assert!(context.is_dirty());
        assert!(!context.is_saving());
    }
}
