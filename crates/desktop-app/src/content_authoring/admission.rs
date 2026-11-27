/// A Context change (not a save) admitted for the active Library.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContentOperationToken {
    library: u64,
    request: u64,
}

/// The Library an editor is bound to, held by a step that outlives a modal question.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContentLibrary(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContentSaveToken {
    library: u64,
    request: u64,
    edit: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ContentSaveCompletion {
    Stale,
    Current,
    NewerEdits,
}

/// The editor's save lane: idle, or the one save in flight. Only that save's answer is
/// admitted; reopening the editor or a new Library returns the lane to `Idle`, so an older
/// save's answer is stale.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SaveLane {
    #[default]
    Idle,
    Saving(ContentSaveToken),
}

/// Admission state shared by content editors backed by one active Library.
#[derive(Default)]
pub(crate) struct ContentEditorSession {
    library_generation: u64,
    save_generation: u64,
    mutation_generation: u64,
    edit_generation: u64,
    save: SaveLane,
}

impl ContentEditorSession {
    pub(crate) const fn reset_for_library(&mut self) {
        self.library_generation = self.library_generation.wrapping_add(1);
        self.reset_editor();
    }

    pub(crate) const fn library(&self) -> ContentLibrary {
        ContentLibrary(self.library_generation)
    }

    pub(crate) const fn is_library(&self, library: ContentLibrary) -> bool {
        self.library_generation == library.0
    }

    pub(crate) const fn begin_mutation(&mut self) -> ContentOperationToken {
        self.mutation_generation = self.mutation_generation.wrapping_add(1);
        ContentOperationToken {
            library: self.library_generation,
            request: self.mutation_generation,
        }
    }

    pub(crate) const fn accepts(&self, token: ContentOperationToken) -> bool {
        token.library == self.library_generation && token.request == self.mutation_generation
    }

    /// A new edit begins: the save in flight, if any, is no longer this editor's.
    pub(crate) const fn reset_editor(&mut self) {
        self.save = SaveLane::Idle;
        self.edit_generation = 0;
    }

    pub(crate) const fn mark_edited(&mut self) {
        self.edit_generation = self.edit_generation.wrapping_add(1);
    }

    pub(crate) fn begin_save(&mut self) -> Option<ContentSaveToken> {
        if self.save != SaveLane::Idle {
            return None;
        }
        self.save_generation = self.save_generation.wrapping_add(1);
        let token = ContentSaveToken {
            library: self.library_generation,
            request: self.save_generation,
            edit: self.edit_generation,
        };
        self.save = SaveLane::Saving(token);
        Some(token)
    }

    pub(crate) fn complete_save(&mut self, token: ContentSaveToken) -> ContentSaveCompletion {
        if !self.reject_save(token) {
            return ContentSaveCompletion::Stale;
        }
        if self.edit_generation == token.edit {
            ContentSaveCompletion::Current
        } else {
            ContentSaveCompletion::NewerEdits
        }
    }

    /// Ends the save in flight when `token` is it.
    pub(crate) fn reject_save(&mut self, token: ContentSaveToken) -> bool {
        if !self.accepts_save(token) {
            return false;
        }
        self.save = SaveLane::Idle;
        true
    }

    pub(crate) const fn is_saving(&self) -> bool {
        matches!(self.save, SaveLane::Saving(_))
    }

    pub(crate) fn accepts_save(&self, token: ContentSaveToken) -> bool {
        self.save == SaveLane::Saving(token)
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentEditorSession, ContentSaveCompletion};

    #[test]
    fn a_new_library_rejects_every_operation_from_the_previous_one() {
        let mut session = ContentEditorSession::default();
        session.reset_editor();
        let save = session
            .begin_save()
            .unwrap_or_else(|| panic!("dirty editor saves"));
        let mutation = session.begin_mutation();

        session.reset_for_library();

        assert!(!session.accepts_save(save));
        assert!(!session.accepts(mutation));
    }

    #[test]
    fn save_completion_preserves_edits_made_while_saving() {
        let mut session = ContentEditorSession::default();
        session.reset_editor();
        let save = session.begin_save();
        assert!(save.is_some(), "dirty editor should save");
        let Some(save) = save else {
            return;
        };
        session.mark_edited();

        assert_eq!(
            session.complete_save(save),
            ContentSaveCompletion::NewerEdits
        );
        assert!(!session.is_saving());
    }

    #[test]
    fn reopening_the_editor_ends_the_save_and_its_answer_is_stale() {
        let mut session = ContentEditorSession::default();
        let save = session
            .begin_save()
            .unwrap_or_else(|| panic!("an idle editor saves"));
        assert!(session.begin_save().is_none(), "one save at a time");
        session.reset_editor();
        assert!(!session.is_saving());
        let next = session
            .begin_save()
            .unwrap_or_else(|| panic!("a reopened editor saves"));
        assert_eq!(session.complete_save(save), ContentSaveCompletion::Stale);
        assert!(session.is_saving());
        assert_eq!(session.complete_save(next), ContentSaveCompletion::Current);
    }
}
