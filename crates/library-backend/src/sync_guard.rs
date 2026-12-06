//! Per-Target fight guard for automatic backup-and-sync.
//!
//! If an external harness or tool keeps rewriting a Resource's copy after Kitling syncs over it,
//! Kitling stops overwriting that Target once it has overwritten it
//! [`MAX_AUTOMATIC_OVERWRITES_PER_HOUR`] times within [`SYNC_GUARD_WINDOW`]. The Target is left
//! alone with a residual `CouldntUpdate` reason naming the harness so Kitling never ping-pongs
//! with an external writer.

use domain::{
    harness::HarnessId,
    identifiers::{ResourceId, TargetId},
};
use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub(crate) const MAX_AUTOMATIC_OVERWRITES_PER_HOUR: usize = 3;

pub(crate) const SYNC_GUARD_WINDOW: Duration = Duration::from_secs(3_600);

type OverwriteLog = HashMap<(ResourceId, TargetId), Vec<Duration>>;

#[derive(Clone, Debug, Default)]
pub(crate) struct SyncGuard {
    overwrites: Arc<Mutex<OverwriteLog>>,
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
