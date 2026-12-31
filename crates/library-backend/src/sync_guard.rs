//! Per-Target fight guard for automatic backup-and-sync.
//!
//! If an external harness or tool keeps rewriting a Resource's copy after Kitling syncs over it,
//! Kitling stops overwriting that Target once it has overwritten it
//! [`MAX_AUTOMATIC_OVERWRITES_PER_HOUR`] times within [`SYNC_GUARD_WINDOW`]. The Target is left
//! alone with a residual `CouldntUpdate` reason naming the harness so Kitling never ping-pongs
//! with an external writer.
//!
//! Two tools that keep rewriting each other's copy would also add versions without end, as each
//! edit is taken in and delivered to the other. Once [`MAX_ANSWERED_EDITS`] edits in a row each
//! answered one from another harness right away, no further answer is taken in. That never holds
//! back delivery, nor a person, whose edits do not follow each other that fast.

use domain::{
    harness::HarnessId,
    identifiers::{ResourceId, TargetId},
};
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub(crate) const MAX_AUTOMATIC_OVERWRITES_PER_HOUR: usize = 3;

pub(crate) const SYNC_GUARD_WINDOW: Duration = Duration::from_secs(3_600);

/// How many edits in a row may each answer one from another harness.
pub(crate) const MAX_ANSWERED_EDITS: usize = 6;

/// How soon after another harness's edit was taken in one counts as its answer: a tool rewrites
/// what it was just sent at once, and that settles for the quiet period first.
const ANSWERED_WITHIN: Duration = Duration::from_secs(90);

/// The edits of one Resource that answered each other.
#[derive(Clone, Debug)]
struct Exchange {
    from: TargetId,
    at: Duration,
    answers: usize,
}

type OverwriteLog = HashMap<(ResourceId, TargetId), Vec<Duration>>;

#[derive(Clone, Debug, Default)]
pub(crate) struct SyncGuard {
    overwrites: Arc<Mutex<OverwriteLog>>,
    exchanges: Arc<Mutex<HashMap<ResourceId, Exchange>>>,
}

impl SyncGuard {
    pub(crate) fn is_blocked(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        now: Duration,
    ) -> bool {
        let mut overwrites = self
            .overwrites
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Entry::Occupied(mut entry) = overwrites.entry((resource_id.clone(), target_id.clone()))
        else {
            return false;
        };
        prune_expired(entry.get_mut(), now);
        let blocked = entry.get().len() >= MAX_AUTOMATIC_OVERWRITES_PER_HOUR;
        if entry.get().is_empty() {
            entry.remove();
        }
        drop(overwrites);
        blocked
    }

    pub(crate) fn record_overwrite(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        now: Duration,
    ) {
        let key = (resource_id.clone(), target_id.clone());
        let mut overwrites = self
            .overwrites
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let timestamps = overwrites.entry(key).or_default();
        prune_expired(timestamps, now);
        timestamps.push(now);
        drop(overwrites);
    }

    pub(crate) fn record_adoption(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        now: Duration,
    ) {
        let mut exchanges = self
            .exchanges
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let answers = exchanges
            .get(resource_id)
            .filter(|last| now.saturating_sub(last.at) < ANSWERED_WITHIN)
            .map_or(0, |last| {
                last.answers + usize::from(last.from != *target_id)
            });
        exchanges.insert(
            resource_id.clone(),
            Exchange {
                from: target_id.clone(),
                at: now,
                answers,
            },
        );
        drop(exchanges);
    }

    /// Whether an edit from `target_id` would only go on with an exchange between two harnesses.
    pub(crate) fn is_answering(
        &self,
        resource_id: &ResourceId,
        target_id: &TargetId,
        now: Duration,
    ) -> bool {
        self.exchanges
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(resource_id)
            .is_some_and(|last| {
                last.answers >= MAX_ANSWERED_EDITS
                    && last.from != *target_id
                    && now.saturating_sub(last.at) < SYNC_GUARD_WINDOW
            })
    }

    pub(crate) fn blocked_reason(harness: HarnessId) -> String {
        format!(
            "{} keeps changing its copy",
            harnesses::spec::spec(harness).name
        )
    }
}

fn prune_expired(timestamps: &mut Vec<Duration>, now: Duration) {
    timestamps.retain(|&recorded| now.saturating_sub(recorded) < SYNC_GUARD_WINDOW);
}
