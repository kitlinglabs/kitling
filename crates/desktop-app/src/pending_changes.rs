//! Pending changes: each change to Resources a window asked for, from the click until the
//! Library and every read of it show the result.
//!
//! One per Library registration,
//! shared by every window on it: a Delete in one window hides the rows in another.
//!
//! A change is admitted all or nothing over its Resources, moves only through the methods below
//! (each returns `Err` for a move the state machine doesn't draw), and ends `Settled`, `Failed`
//! or `Abandoned`. While it is in flight its Resources are busy, and every view overlays its
//! expected result ([`PendingResources`]) on the Library it shows.
//!
//! ```text
//! Requested ─► Submitted ─► Committed ─────► Settled
//!     │            │    └─► PartlyApplied ─► Settled
//!     │            └──────► Failed
//!     └──────────────────► Failed
//! Requested, Submitted, Committed, PartlyApplied ─► Abandoned (the Library closed)
//! ```

use domain::identifiers::ResourceId;
use runtime::scheduling::ResourceMutationId;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

pub(crate) const OWN_WRITE_ECHO_WINDOW: Duration = Duration::from_secs(1);

const SETTLED_KEPT: usize = 1024;

/// Change identities are never reused in this process, so an answer for a change of a closed
/// registration matches no change of a later one.
static NEXT_CHANGE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expected {
    Deleted,
    Off(bool),
    Kept(bool),
    Written,
}

/// How many changes the Library had committed at some moment: the order of commits.
///
/// It dates a read so a view shows a settled change only on data read before it. (A Library
/// generation moves only when the Library is read afresh, not with each write, so data read
/// just before and just after a commit carry the same one.)
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub struct Commits(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeState {
    Requested,
    Submitted,
    Committed { commit: Commits },
    PartlyApplied { commit: Commits },
}

impl ChangeState {
    const fn name(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Submitted => "submitted",
            Self::Committed { .. } => "committed",
            Self::PartlyApplied { .. } => "partly applied",
        }
    }

    const fn committed_at(self) -> Option<Commits> {
        match self {
            Self::Requested | Self::Submitted => None,
            Self::Committed { commit } | Self::PartlyApplied { commit } => Some(commit),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeEnd {
    Settled,
    Failed,
    Abandoned,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PendingChangeError {
    #[error("too many resource changes are pending")]
    TooManyPending,
    #[error("another change for this resource is pending")]
    ResourceBusy,
    /// The change was never admitted, or has ended.
    #[error("resource change is no longer known")]
    Unknown,
    /// A move the state machine doesn't draw.
    #[error("a {from} change cannot become {to}")]
    Disallowed {
        from: &'static str,
        to: &'static str,
    },
    #[error("a change cannot commit before the generation it was requested at")]
    GenerationWentBack,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingChange {
    id: ResourceMutationId,
    generation_seen: u64,
    resources: BTreeSet<ResourceId>,
    expected: Expected,
    state: ChangeState,
}

impl PendingChange {
    #[must_use]
    pub const fn id(&self) -> ResourceMutationId {
        self.id
    }

    #[must_use]
    pub const fn resources(&self) -> &BTreeSet<ResourceId> {
        &self.resources
    }

    #[must_use]
    pub const fn expected(&self) -> Expected {
        self.expected
    }

    #[must_use]
    pub const fn state(&self) -> ChangeState {
        self.state
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PendingResource {
    pub expected: Expected,
    committed_at: Option<Commits>,
    settled: bool,
}

/// What every view overlays on the Library it shows.
///
/// Each Resource with a change in flight, and the Resources of recently settled changes, for
/// views whose data was read before their commit. Shared by every window; a new one replaces
/// it on every move.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PendingResources {
    revision: u64,
    commits: Commits,
    entries: HashMap<ResourceId, PendingResource>,
}

impl PendingResources {
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// The Library's commits as this snapshot knows them, to date a read starting now. A
    /// window's snapshot may trail the Library, which only dates a read earlier than it is, and
    /// a change it already shows is then overlaid once more, to the same result.
    #[must_use]
    pub const fn commits(&self) -> Commits {
        self.commits
    }

    #[must_use]
    pub fn is_busy(&self, resource_id: &ResourceId) -> bool {
        self.entries
            .get(resource_id)
            .is_some_and(|entry| !entry.settled)
    }

    #[must_use]
    pub fn any_writing(&self) -> bool {
        self.entries
            .values()
            .any(|entry| entry.committed_at.is_none())
    }

    /// The result to show for `resource_id` on data read at `read_at`: always until its change
    /// settles, which waits for the reads that carry no date (the page each window shows, the
    /// details, the sources) to come back after the commit. Once settled, a deletion still shows
    /// everywhere (a deleted Resource never comes back), and any other result only on data read
    /// before its commit (`read_at`: Usage's overview).
    #[must_use]
    pub fn expected(&self, resource_id: &ResourceId, read_at: Option<Commits>) -> Option<Expected> {
        let entry = self.entries.get(resource_id)?;
        let shown = !entry.settled
            || entry.expected == Expected::Deleted
            || read_at
                .zip(entry.committed_at)
                .is_some_and(|(read, committed)| read < committed);
        shown.then_some(entry.expected)
    }

    #[must_use]
    pub fn deleted(&self, resource_id: &ResourceId, read_at: Option<Commits>) -> bool {
        self.expected(resource_id, read_at) == Some(Expected::Deleted)
    }

    pub fn shown(
        &self,
        read_at: Option<Commits>,
    ) -> impl Iterator<Item = (&ResourceId, Expected)> + '_ {
        self.entries
            .keys()
            .filter_map(move |id| Some((id, self.expected(id, read_at)?)))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

pub struct PendingChanges {
    max_pending: usize,
    changes: HashMap<ResourceMutationId, PendingChange>,
    busy: HashMap<ResourceId, ResourceMutationId>,
    commits: Commits,
    settled: HashMap<ResourceId, (Expected, Commits)>,
    snapshot: Arc<PendingResources>,
    own_writes: HashMap<ResourceId, Instant>,
}

impl PendingChanges {
    #[must_use]
    pub fn new(max_pending: usize) -> Self {
        Self {
            max_pending,
            changes: HashMap::new(),
            busy: HashMap::new(),
            commits: Commits::default(),
            settled: HashMap::new(),
            snapshot: Arc::new(PendingResources::default()),
            own_writes: HashMap::new(),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> Arc<PendingResources> {
        Arc::clone(&self.snapshot)
    }

    /// Admits a change of every one of `resources`, all or nothing (none for a create or an
    /// import), at the Library generation `generation_seen`: `Requested`. Refused whole when any
    /// of them has a change in flight, except that a write may follow a write of the same
    /// Resource that already committed (a save queued behind the save in flight): it takes the
    /// Resource over, and the earlier write, left with no Resources, ends settled.
    pub fn request(
        &mut self,
        resources: impl IntoIterator<Item = ResourceId>,
        expected: Expected,
        generation_seen: u64,
    ) -> Result<ResourceMutationId, PendingChangeError> {
        if self.changes.len() >= self.max_pending {
            return Err(PendingChangeError::TooManyPending);
        }
        let resources = resources.into_iter().collect::<BTreeSet<_>>();
        let mut followed = Vec::new();
        for resource in &resources {
            let Some(holder) = self.busy.get(resource).copied() else {
                continue;
            };
            if !self.follows_committed_write(holder, expected) {
                return Err(PendingChangeError::ResourceBusy);
            }
            if !followed.contains(&holder) {
                followed.push(holder);
            }
        }
        let id = ResourceMutationId::new(NEXT_CHANGE.fetch_add(1, Ordering::Relaxed));
        for resource in &resources {
            if let Some(holder) = self.busy.insert(resource.clone(), id)
                && let Some(change) = self.changes.get_mut(&holder)
            {
                change.resources.remove(resource);
            }
            self.settled.remove(resource);
        }
        for holder in followed {
            if self
                .changes
                .get(&holder)
                .is_some_and(|change| change.resources.is_empty())
            {
                self.end(holder, ChangeEnd::Settled);
            }
        }
        self.changes.insert(
            id,
            PendingChange {
                id,
                generation_seen,
                resources,
                expected,
                state: ChangeState::Requested,
            },
        );
        self.publish();
        Ok(id)
    }

    fn follows_committed_write(&self, holder: ResourceMutationId, expected: Expected) -> bool {
        expected == Expected::Written
            && self.changes.get(&holder).is_some_and(|change| {
                change.expected == Expected::Written && change.state.committed_at().is_some()
            })
    }

    pub fn submitted(&mut self, id: ResourceMutationId) -> Result<(), PendingChangeError> {
        let change = self.change_mut(id)?;
        match change.state {
            ChangeState::Requested => change.state = ChangeState::Submitted,
            state @ (ChangeState::Submitted
            | ChangeState::Committed { .. }
            | ChangeState::PartlyApplied { .. }) => {
                return Err(disallowed(state, "submitted"));
            }
        }
        self.publish();
        Ok(())
    }

    /// Change `id`'s write committed (the Library at `generation`) and did `done` of its
    /// Resources: all of them `Committed`; some `PartlyApplied`, the rest released at once;
    /// none `Failed`. Returns its end when that ends it.
    pub fn committed(
        &mut self,
        id: ResourceMutationId,
        generation: u64,
        done: &BTreeSet<ResourceId>,
    ) -> Result<Option<ChangeEnd>, PendingChangeError> {
        let change = self.change_mut(id)?;
        match change.state {
            ChangeState::Submitted => {}
            state @ (ChangeState::Requested
            | ChangeState::Committed { .. }
            | ChangeState::PartlyApplied { .. }) => {
                return Err(disallowed(state, "committed"));
            }
        }
        if generation < change.generation_seen {
            return Err(PendingChangeError::GenerationWentBack);
        }
        let all = change
            .resources
            .iter()
            .all(|resource| done.contains(resource));
        let any = change
            .resources
            .iter()
            .any(|resource| done.contains(resource));
        if !all && !any {
            return self.failed(id).map(Some);
        }
        self.commits = Commits(self.commits.0.saturating_add(1));
        let commit = self.commits;
        let change = self.change_mut(id)?;
        let released = if all {
            change.state = ChangeState::Committed { commit };
            Vec::new()
        } else {
            change.state = ChangeState::PartlyApplied { commit };
            let (kept, released) = std::mem::take(&mut change.resources)
                .into_iter()
                .partition::<BTreeSet<_>, _>(|resource| done.contains(resource));
            change.resources = kept;
            released.into_iter().collect()
        };
        for resource in released {
            self.busy.remove(&resource);
        }
        self.publish();
        Ok(None)
    }

    pub fn failed(&mut self, id: ResourceMutationId) -> Result<ChangeEnd, PendingChangeError> {
        let state = self.change_mut(id)?.state;
        match state {
            ChangeState::Requested | ChangeState::Submitted => {}
            ChangeState::Committed { .. } | ChangeState::PartlyApplied { .. } => {
                return Err(disallowed(state, "failed"));
            }
        }
        self.end(id, ChangeEnd::Failed);
        Ok(ChangeEnd::Failed)
    }

    /// Settles every committed change `caught_up` says every read it waits for shows: their
    /// Resources are released, and views whose data predates the commit keep its result.
    /// Returns the changes it ended.
    pub fn settle(
        &mut self,
        caught_up: impl Fn(&PendingChange) -> bool,
    ) -> Vec<ResourceMutationId> {
        let settled = self
            .changes
            .values()
            .filter(|change| change.state.committed_at().is_some() && caught_up(change))
            .map(PendingChange::id)
            .collect::<Vec<_>>();
        for id in &settled {
            self.end(*id, ChangeEnd::Settled);
        }
        settled
    }

    pub fn abandon_all(&mut self) -> Vec<ResourceMutationId> {
        let ids = self.changes.keys().copied().collect::<Vec<_>>();
        for id in &ids {
            self.end(*id, ChangeEnd::Abandoned);
        }
        ids
    }

    #[must_use]
    pub fn any_committed(&self) -> bool {
        self.changes
            .values()
            .any(|change| change.state.committed_at().is_some())
    }

    #[must_use]
    pub fn get(&self, id: ResourceMutationId) -> Option<&PendingChange> {
        self.changes.get(&id)
    }

    #[must_use]
    pub fn is_busy(&self, resource_id: &ResourceId) -> bool {
        self.busy.contains_key(resource_id)
    }

    #[must_use]
    pub fn is_writing(&self, resource_id: &ResourceId) -> bool {
        self.busy
            .get(resource_id)
            .and_then(|id| self.changes.get(id))
            .is_some_and(|change| change.state.committed_at().is_none())
    }

    #[cfg(test)]
    #[must_use]
    pub fn pending_count(&self) -> usize {
        self.changes.len()
    }

    pub fn record_own_writes<'a>(
        &mut self,
        resource_ids: impl IntoIterator<Item = &'a ResourceId>,
        now: Instant,
    ) {
        self.prune_own_writes(now);
        self.own_writes
            .extend(resource_ids.into_iter().map(|id| (id.clone(), now)));
    }

    pub fn wrote_all_recently(&mut self, resource_ids: &[ResourceId], now: Instant) -> bool {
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

    fn change_mut(
        &mut self,
        id: ResourceMutationId,
    ) -> Result<&mut PendingChange, PendingChangeError> {
        self.changes.get_mut(&id).ok_or(PendingChangeError::Unknown)
    }

    fn end(&mut self, id: ResourceMutationId, end: ChangeEnd) {
        let Some(change) = self.changes.remove(&id) else {
            return;
        };
        tracing::debug!(change = id.get(), ?end, "resource change ended");
        let committed_at = change.state.committed_at();
        for resource in change.resources {
            self.busy.remove(&resource);
            if let (ChangeEnd::Settled, Some(commit)) = (end, committed_at) {
                self.settled.insert(resource, (change.expected, commit));
            }
        }
        self.prune_settled();
        self.publish();
    }

    fn prune_settled(&mut self) {
        if self.settled.len() <= SETTLED_KEPT {
            return;
        }
        let mut commits = self
            .settled
            .values()
            .map(|(_, commit)| *commit)
            .collect::<Vec<_>>();
        commits.sort_unstable();
        let oldest_kept = commits[commits.len() - SETTLED_KEPT];
        self.settled.retain(|_, (_, commit)| *commit >= oldest_kept);
    }

    fn publish(&mut self) {
        let mut entries = self
            .settled
            .iter()
            .map(|(id, (expected, commit))| {
                (
                    id.clone(),
                    PendingResource {
                        expected: *expected,
                        committed_at: Some(*commit),
                        settled: true,
                    },
                )
            })
            .collect::<HashMap<_, _>>();
        for change in self.changes.values() {
            for resource in &change.resources {
                entries.insert(
                    resource.clone(),
                    PendingResource {
                        expected: change.expected,
                        committed_at: change.state.committed_at(),
                        settled: false,
                    },
                );
            }
        }
        self.snapshot = Arc::new(PendingResources {
            revision: self.snapshot.revision.wrapping_add(1),
            commits: self.commits,
            entries,
        });
    }
}

const fn disallowed(from: ChangeState, to: &'static str) -> PendingChangeError {
    PendingChangeError::Disallowed {
        from: from.name(),
        to,
    }
}

#[cfg(test)]
#[path = "pending_changes_tests.rs"]
mod tests;
