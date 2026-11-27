//! Process-owned Resource mutation journal: which Resources have a mutation in flight.

use domain::identifiers::ResourceId;
use runtime::scheduling::ResourceMutationId;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

/// How long after a mutation settles the watcher's report of its own write is still expected.
const OWN_WRITE_ECHO_WINDOW: Duration = Duration::from_secs(1);

/// Why the journal refused an admission or completion transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum ResourceMutationJournalError {
    /// The bounded journal already holds its maximum number of pending mutations.
    #[error("too many resource mutations are pending")]
    TooManyPending,
    /// Another mutation for the same Resource has not settled.
    #[error("another mutation for this resource is pending")]
    ResourceBusy,
    /// The mutation identity was never admitted or has already settled.
    #[error("resource mutation is no longer known")]
    Unknown,
}

/// A bounded admission journal of the pending mutations. Admission happens before a view changes
/// its projection.
pub(crate) struct ResourceMutationJournal {
    next_id: u64,
    max_pending: usize,
    /// Each pending mutation with the existing Resource it targets; create and import have none
    /// yet.
    records: HashMap<ResourceMutationId, Option<ResourceId>>,
    active_by_resource: HashMap<ResourceId, ResourceMutationId>,
    /// When this process last committed a mutation of each Resource; entries older than
    /// [`OWN_WRITE_ECHO_WINDOW`] are pruned.
    own_writes: HashMap<ResourceId, Instant>,
}

impl ResourceMutationJournal {
    pub(crate) fn new(max_pending: usize) -> Self {
        Self {
            next_id: 0,
            max_pending,
            records: HashMap::new(),
            active_by_resource: HashMap::new(),
            own_writes: HashMap::new(),
        }
    }

    /// Admits a mutation of `resource_id`, or of a Resource that does not exist yet when `None`.
    pub(crate) fn admit(
        &mut self,
        resource_id: Option<ResourceId>,
    ) -> Result<ResourceMutationId, ResourceMutationJournalError> {
        if self.pending_count() >= self.max_pending {
            return Err(ResourceMutationJournalError::TooManyPending);
        }
        if let Some(resource_id) = &resource_id
            && self.active_by_resource.contains_key(resource_id)
        {
            return Err(ResourceMutationJournalError::ResourceBusy);
        }
        self.next_id = self.next_id.wrapping_add(1);
        let id = ResourceMutationId::new(self.next_id);
        if let Some(resource_id) = &resource_id {
            self.active_by_resource.insert(resource_id.clone(), id);
        }
        self.records.insert(id, resource_id);
        Ok(id)
    }

    /// Settles a pending mutation and releases its Resource for the next one.
    pub(crate) fn complete(
        &mut self,
        id: ResourceMutationId,
    ) -> Result<(), ResourceMutationJournalError> {
        let resource_id = self
            .records
            .remove(&id)
            .ok_or(ResourceMutationJournalError::Unknown)?;
        if let Some(resource_id) = &resource_id {
            self.active_by_resource.remove(resource_id);
        }
        Ok(())
    }

    /// Records that this process committed a mutation of `resource_id` at `now`.
    pub(crate) fn record_own_write(&mut self, resource_id: ResourceId, now: Instant) {
        self.prune_own_writes(now);
        self.own_writes.insert(resource_id, now);
    }

    /// Whether this process committed a mutation of every one of `resource_ids` within the echo
    /// window before `now`: a filesystem change naming only these reports the app's own write.
    pub(crate) fn wrote_all_recently(&mut self, resource_ids: &[ResourceId], now: Instant) -> bool {
        self.prune_own_writes(now);
        !resource_ids.is_empty()
            && resource_ids
                .iter()
                .all(|id| self.own_writes.contains_key(id))
    }

    fn prune_own_writes(&mut self, now: Instant) {
        self.own_writes
            .retain(|_, written| now.saturating_duration_since(*written) <= OWN_WRITE_ECHO_WINDOW);
    }

    /// The existing Resource a pending mutation targets.
    pub(crate) fn resource_id(&self, id: ResourceMutationId) -> Option<&ResourceId> {
        self.records.get(&id)?.as_ref()
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.records.len()
    }

    pub(crate) fn has_pending(&self) -> bool {
        self.pending_count() != 0
    }

    pub(crate) fn has_pending_for(&self, resource_id: &ResourceId) -> bool {
        self.active_by_resource.contains_key(resource_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admit_delete(journal: &mut ResourceMutationJournal, id: &str) -> ResourceMutationId {
        match journal.admit(Some(crate::test_id::<ResourceId>(id))) {
            Ok(id) => id,
            Err(error) => panic!("expected mutation admission, got {error:?}"),
        }
    }

    #[test]
    fn admission_reserves_one_resource_and_settling_releases_it_for_retry() {
        let mut journal = ResourceMutationJournal::new(4);
        let first = admit_delete(&mut journal, "a");
        assert!(journal.has_pending_for(&crate::test_id::<ResourceId>("a")));
        assert_eq!(
            journal.admit(Some(crate::test_id::<ResourceId>("a"))),
            Err(ResourceMutationJournalError::ResourceBusy)
        );
        assert_eq!(journal.complete(first), Ok(()));
        assert!(!journal.has_pending_for(&crate::test_id::<ResourceId>("a")));
        let retry = admit_delete(&mut journal, "a");
        assert_ne!(first.get(), retry.get());
    }

    #[test]
    fn own_writes_are_recent_only_within_the_echo_window() {
        let mut journal = ResourceMutationJournal::new(4);
        let (own, foreign) = (
            crate::test_id::<ResourceId>("own"),
            crate::test_id::<ResourceId>("foreign"),
        );
        let written = Instant::now();
        journal.record_own_write(own.clone(), written);

        assert!(journal.wrote_all_recently(std::slice::from_ref(&own), written));
        assert!(!journal.wrote_all_recently(&[own.clone(), foreign], written));
        assert!(!journal.wrote_all_recently(&[], written));
        let later = written + OWN_WRITE_ECHO_WINDOW + Duration::from_millis(1);
        assert!(!journal.wrote_all_recently(std::slice::from_ref(&own), later));
        assert!(journal.own_writes.is_empty(), "the stale entry was kept");
    }

    #[test]
    fn independent_resources_and_creates_can_be_pending_together() {
        let mut journal = ResourceMutationJournal::new(4);
        admit_delete(&mut journal, "a");
        admit_delete(&mut journal, "b");
        let create = journal
            .admit(None)
            .unwrap_or_else(|error| panic!("create admission: {error:?}"));
        assert_eq!(journal.resource_id(create), None);
        assert_eq!(journal.pending_count(), 3);
    }

    #[test]
    fn a_mutation_settles_once() {
        let mut journal = ResourceMutationJournal::new(4);
        let id = admit_delete(&mut journal, "a");
        assert_eq!(journal.complete(id), Ok(()));
        assert_eq!(
            journal.complete(id),
            Err(ResourceMutationJournalError::Unknown)
        );
        assert!(!journal.has_pending());
    }

    #[test]
    fn settling_frees_a_place_for_the_next_admission() {
        let mut journal = ResourceMutationJournal::new(2);
        let first = admit_delete(&mut journal, "first");
        let pending = admit_delete(&mut journal, "pending");
        assert_eq!(
            journal.admit(None),
            Err(ResourceMutationJournalError::TooManyPending)
        );
        assert_eq!(journal.complete(first), Ok(()));

        let replacement = admit_delete(&mut journal, "replacement");
        assert_eq!(
            journal.complete(first),
            Err(ResourceMutationJournalError::Unknown)
        );
        assert_eq!(
            journal.resource_id(pending),
            Some(&crate::test_id::<ResourceId>("pending"))
        );
        assert_eq!(
            journal.resource_id(replacement),
            Some(&crate::test_id::<ResourceId>("replacement"))
        );
    }
}
