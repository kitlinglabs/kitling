//! The save lane shared by both Resource editors (the inline inspector and the editor sheet).

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SaveBlocked {
    Conflict,
    Saving,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum Lane<R> {
    Idle,
    Saving(R),
    Failed,
    Conflicted,
}

/// At most one request is in flight. Each has a fresh attempt generation, so a late completion
/// of the request a retry replaced is dropped by [`Self::finish`].
#[derive(Clone, Debug)]
pub(crate) struct SaveAdmission<S, R> {
    base: S,
    current: S,
    next_attempt_generation: u64,
    lane: Lane<R>,
}

impl<S, R> SaveAdmission<S, R> {
    pub(crate) const fn base(&self) -> &S {
        &self.base
    }

    pub(crate) const fn current(&self) -> &S {
        &self.current
    }

    pub(crate) const fn current_mut(&mut self) -> &mut S {
        &mut self.current
    }

    pub(crate) const fn is_saving(&self) -> bool {
        matches!(self.lane, Lane::Saving(_))
    }

    pub(crate) const fn is_conflicted(&self) -> bool {
        matches!(self.lane, Lane::Conflicted)
    }

    pub(crate) const fn has_failed(&self) -> bool {
        matches!(self.lane, Lane::Failed)
    }

    pub(crate) fn clear_error(&mut self) {
        if self.has_failed() {
            self.lane = Lane::Idle;
        }
    }

    /// The person gave up the edit that conflicted.
    pub(crate) fn abandon_conflict(&mut self) {
        if self.is_conflicted() {
            self.lane = Lane::Idle;
        }
    }

    /// The person keeps their edit over the version it conflicted with, `saved`.
    pub(crate) fn rebase(&mut self, saved: S) {
        self.abandon_conflict();
        self.base = saved;
    }

    pub(crate) fn commit(&mut self, saved: S) {
        self.base = saved;
        self.lane = Lane::Idle;
    }

    pub(crate) fn fail(&mut self) {
        self.lane = Lane::Failed;
    }

    pub(crate) fn fail_with_conflict(&mut self) {
        self.lane = Lane::Conflicted;
    }

    pub(crate) fn abandon_for_conflict(&mut self) {
        self.lane = Lane::Conflicted;
    }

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

    pub(crate) fn is_dirty(&self) -> bool {
        self.current != self.base
    }

    pub(crate) fn accepts_completion(&self, request: &R) -> bool {
        matches!(&self.lane, Lane::Saving(in_flight) if in_flight == request)
    }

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

    pub(crate) fn finish(&mut self, request: &R) -> bool {
        if !self.accepts_completion(request) {
            return false;
        }
        self.lane = Lane::Idle;
        true
    }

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
