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
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Maximum automatic overwrites permitted for one `(Resource, Target)` within
/// [`SYNC_GUARD_WINDOW`].
pub const MAX_AUTOMATIC_OVERWRITES_PER_HOUR: usize = 3;

/// Sliding window over which automatic overwrites for one `(Resource, Target)` are counted.
pub const SYNC_GUARD_WINDOW: Duration = Duration::from_secs(3_600);

type OverwriteLog = HashMap<(ResourceId, TargetId), Vec<Duration>>;

/// In-memory per-`(Resource, Target)` automatic overwrite counter shared across execution lanes.
#[derive(Clone, Debug, Default)]
pub(crate) struct SyncGuard {
    overwrites: Arc<Mutex<OverwriteLog>>,
}

impl SyncGuard {
    /// Whether automatic overwrites for `(resource_id, target_id)` have reached the hourly limit
    /// as of `now`.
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
        let Some(timestamps) = overwrites.get_mut(&(resource_id.clone(), target_id.clone())) else {
            return false;
        };
        prune_expired(timestamps, now);
        let blocked = timestamps.len() >= MAX_AUTOMATIC_OVERWRITES_PER_HOUR;
        if timestamps.is_empty() {
            overwrites.remove(&(resource_id.clone(), target_id.clone()));
        }
        blocked
    }

    /// Records one completed automatic overwrite of `(resource_id, target_id)` at `now`.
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

    /// Residual reason surfaced in `TakenCopyReason::CouldntUpdate` when the fight guard holds a
    /// Target back.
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
