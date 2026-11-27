//! The save lane shared by both Resource editors (the inline inspector and the editor sheet).
//!
//! It holds the saved baseline and latest local edit, the one admitted save in flight, and whether the last
//! save failed or found a conflict. The editors show the failure's message themselves.

/// Why no save can be admitted, whatever the edit is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SaveBlocked {
    /// A save ended in conflict; the edit needs review before another save.
    Conflict,
    /// A save is already in flight.
    Saving,
}

/// The save lane's phase. A conflict blocks every save until a reset, so it outranks the rest;
/// a save in flight leaves no error behind, and an error belongs to the save that just ended.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Lane<R> {
    Idle,
    Saving(R),
    /// The last save failed; a newer edit or an admitted save forgets it.
    Failed,
    /// The head moved under the edit.
    Conflicted,
}

/// One editor's baseline snapshot `S`, latest edit, and serialized save lane of requests `R`.
///
/// At most one request is in flight. Each admitted request is built with a fresh attempt
/// generation, so a retry never equals the request it replaces and a late completion of the
/// older request is dropped by [`Self::finish`].
#[derive(Clone, Debug)]
pub(crate) struct SaveAdmission<S, R> {
    base: S,
    current: S,
    next_attempt_generation: u64,
    lane: Lane<R>,
}

impl<S, R> SaveAdmission<S, R> {
    /// The last saved (or opened) snapshot.
    pub(crate) const fn base(&self) -> &S {
        &self.base
    }

    /// The latest local edit.
    pub(crate) const fn current(&self) -> &S {
        &self.current
    }

    /// The latest local edit, for in-place field edits. The caller records the edit.
    pub(crate) const fn current_mut(&mut self) -> &mut S {
        &mut self.current
    }

    pub(crate) const fn is_saving(&self) -> bool {
        matches!(self.lane, Lane::Saving(_))
    }

    pub(crate) const fn is_conflicted(&self) -> bool {
        matches!(self.lane, Lane::Conflicted)
    }

    /// Whether the last save failed and nothing has been edited or saved since.
    pub(crate) const fn has_failed(&self) -> bool {
        matches!(self.lane, Lane::Failed)
    }

    /// Forgets the last save failure, as a newer local edit does. A conflict still blocks saves.
    pub(crate) fn clear_error(&mut self) {
        if self.has_failed() {
            self.lane = Lane::Idle;
        }
    }

    /// Records a successful completion finished by [`Self::finish`]: `saved` becomes the base.
    pub(crate) fn commit(&mut self, saved: S) {
        self.base = saved;
        self.lane = Lane::Idle;
    }

    /// Records a failed completion finished by [`Self::finish`].
    pub(crate) fn fail(&mut self) {
        self.lane = Lane::Failed;
    }

    /// Records a completion finished by [`Self::finish`] that found the head moved.
    pub(crate) fn fail_with_conflict(&mut self) {
        self.lane = Lane::Conflicted;
    }

    /// Flags a conflict found outside the save lane, dropping the save in flight.
    pub(crate) fn abandon_for_conflict(&mut self) {
        self.lane = Lane::Conflicted;
    }

    /// Replaces the latest edit with a restored one, dropping the save in flight and its
    /// failure. A conflict still blocks saves.
    pub(crate) fn restore(&mut self, current: S) {
        self.current = current;
        if !self.is_conflicted() {
            self.lane = Lane::Idle;
        }
    }
}

impl<S: Clone + PartialEq, R: Clone + PartialEq> SaveAdmission<S, R> {
    pub(crate) fn new(snapshot: S) -> Self {
        Self {
            base: snapshot.clone(),
            current: snapshot,
            next_attempt_generation: 0,
            lane: Lane::Idle,
        }
    }

    /// Whether the latest edit differs from the base.
    pub(crate) fn is_dirty(&self) -> bool {
        self.current != self.base
    }

    /// Whether a completion for `request` would be admitted.
    pub(crate) fn accepts_completion(&self, request: &R) -> bool {
        matches!(&self.lane, Lane::Saving(in_flight) if in_flight == request)
    }

    /// Admits one save of the latest edit unless the lane is blocked. `build` receives the edit
    /// and the attempt generation; its error leaves the lane untouched.
    pub(crate) fn begin<E: From<SaveBlocked>>(
        &mut self,
        build: impl FnOnce(&S, u64) -> Result<R, E>,
    ) -> Result<R, E> {
        match self.lane {
            Lane::Conflicted => return Err(SaveBlocked::Conflict.into()),
            Lane::Saving(_) => return Err(SaveBlocked::Saving.into()),
            Lane::Idle | Lane::Failed => {}
        }
        let attempt_generation = self.next_attempt_generation.saturating_add(1);
        let request = build(&self.current, attempt_generation)?;
        self.next_attempt_generation = attempt_generation;
        self.lane = Lane::Saving(request.clone());
        Ok(request)
    }

    /// Ends the save in flight when `request` is it. A `false` result is a stale completion the
    /// caller drops; on `true` the caller records the outcome with [`Self::commit`],
    /// [`Self::fail`], or [`Self::fail_with_conflict`].
    pub(crate) fn finish(&mut self, request: &R) -> bool {
        if !self.accepts_completion(request) {
            return false;
        }
        self.lane = Lane::Idle;
        true
    }

    /// Makes `snapshot` both the base and the latest edit, clearing every save state. The
    /// attempt generation keeps counting, so a completion from before the reset stays stale.
    pub(crate) fn reset_to(&mut self, snapshot: S) {
        *self = Self {
            next_attempt_generation: self.next_attempt_generation,
            ..Self::new(snapshot)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::{SaveAdmission, SaveBlocked};

    /// A request is the submitted text and its attempt generation.
    type Request = (String, u64);

    fn new_admission() -> SaveAdmission<String, Request> {
        SaveAdmission::new("base".to_owned())
    }

    fn edit(admission: &mut SaveAdmission<String, Request>, text: &str) {
        text.clone_into(admission.current_mut());
        admission.clear_error();
    }

    fn begin(admission: &mut SaveAdmission<String, Request>) -> Result<Request, SaveBlocked> {
        admission.begin(|text, attempt| Ok((text.clone(), attempt)))
    }

    #[test]
    fn one_save_is_in_flight_and_its_completion_is_admitted_once() {
        let mut admission = new_admission();
        edit(&mut admission, "edited");
        assert!(admission.is_dirty());
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(request, ("edited".to_owned(), 1));
        assert!(admission.is_saving());
        assert_eq!(begin(&mut admission), Err(SaveBlocked::Saving));

        assert!(admission.finish(&request));
        assert!(!admission.is_saving());
        assert!(!admission.finish(&request), "a second completion is stale");
    }

    #[test]
    fn retry_has_a_new_attempt_generation_and_drops_the_older_completion() {
        let mut admission = new_admission();
        edit(&mut admission, "edited");
        let first = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert!(admission.finish(&first));
        admission.fail();
        assert!(admission.has_failed());

        let retry = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert!(!admission.has_failed(), "an admitted save clears the error");
        assert_ne!(retry, first);
        assert!(!admission.finish(&first));
        assert!(admission.accepts_completion(&retry));
    }

    #[test]
    fn a_refused_build_neither_starts_a_save_nor_spends_an_attempt() {
        let mut admission = new_admission();
        admission.fail();
        assert_eq!(
            admission.begin(|_, _| Err::<Request, _>(SaveBlocked::Saving)),
            Err(SaveBlocked::Saving)
        );
        assert!(!admission.is_saving());
        assert!(admission.has_failed());
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(request.1, 1);
    }

    #[test]
    fn commit_advances_the_base_to_the_submitted_edit_only() {
        let mut admission = new_admission();
        edit(&mut admission, "submitted");
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        edit(&mut admission, "newer");
        assert!(admission.finish(&request));
        admission.commit(request.0);
        assert_eq!(admission.base(), "submitted");
        assert_eq!(admission.current(), "newer");
        assert!(admission.is_dirty());
        edit(&mut admission, "submitted");
        assert!(!admission.is_dirty());
    }

    #[test]
    fn conflicts_block_saves_until_reset() {
        let mut admission = new_admission();
        edit(&mut admission, "local");
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert!(admission.finish(&request));
        admission.fail_with_conflict();
        assert!(admission.is_conflicted());
        assert_eq!(begin(&mut admission), Err(SaveBlocked::Conflict));
        assert_eq!(admission.current(), "local", "a conflict keeps the edit");

        let mut external = new_admission();
        edit(&mut external, "local");
        let request = begin(&mut external).unwrap_or_else(|error| panic!("{error:?}"));
        external.abandon_for_conflict();
        assert!(external.is_conflicted());
        assert!(!external.is_saving());
        assert!(!external.finish(&request));

        external.reset_to("remote".to_owned());
        assert!(!external.is_conflicted());
        assert!(!external.is_dirty());
        edit(&mut external, "after");
        let next = begin(&mut external).unwrap_or_else(|error| panic!("{error:?}"));
        assert_eq!(next.1, 2, "the attempt generation survives a reset");
    }

    #[test]
    fn a_newer_edit_or_restore_keeps_the_conflict() {
        let mut admission = new_admission();
        edit(&mut admission, "local");
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        assert!(admission.finish(&request));
        admission.fail_with_conflict();
        edit(&mut admission, "newer");
        assert!(admission.is_conflicted());
        admission.restore("recovered".to_owned());
        assert!(admission.is_conflicted());
        assert_eq!(begin(&mut admission), Err(SaveBlocked::Conflict));
    }

    #[test]
    fn restore_replaces_the_edit_and_drops_the_save_in_flight() {
        let mut admission = new_admission();
        edit(&mut admission, "edited");
        let request = begin(&mut admission).unwrap_or_else(|error| panic!("{error:?}"));
        admission.restore("recovered".to_owned());
        assert_eq!(admission.current(), "recovered");
        assert!(!admission.is_saving());
        assert!(!admission.finish(&request));
        assert_eq!(admission.base(), "base");
    }
}
