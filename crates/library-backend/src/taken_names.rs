//! The harnesses each Resource waits for because something else has its name there.
//!
//! Finding that out reads harness folders, so a list never does. Each delivery plan and each
//! detail read keeps what it found here, and the lists read it as last observed.

use domain::harness::HarnessId;
use domain::resource::Scope;
use engine::read_models::{ResourceDetail, TakenCopyReason};
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The user Targets a name is taken at, with their harnesses.
type TakenAt = BTreeMap<String, HarnessId>;

#[derive(Clone, Debug, Default)]
pub struct TakenNames {
    by_resource: Arc<Mutex<HashMap<String, TakenAt>>>,
    changed: Arc<AtomicBool>,
}

impl TakenNames {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, TakenAt>> {
        self.by_resource
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, resource_id: &str, change: impl FnOnce(&mut TakenAt)) {
        let mut by_resource = self.lock();
        let before = by_resource.get(resource_id).cloned().unwrap_or_default();
        let mut after = before.clone();
        change(&mut after);
        if after == before {
            return;
        }
        if after.is_empty() {
            by_resource.remove(resource_id);
        } else {
            by_resource.insert(resource_id.to_owned(), after);
        }
        drop(by_resource);
        self.changed.store(true, Ordering::Release);
    }

    pub(crate) fn planned(
        &self,
        resource_id: &str,
        (target_id, harness, scope): (&str, HarnessId, Scope),
        taken: bool,
    ) {
        if scope != Scope::User {
            return;
        }
        self.update(resource_id, |at| {
            if taken {
                at.insert(target_id.to_owned(), harness);
            } else {
                at.remove(target_id);
            }
        });
    }

    /// Takes what `detail`, read with its copies reviewed, says of every Target.
    pub(crate) fn reviewed(&self, detail: &ResourceDetail) {
        let taken = detail
            .taken_copies
            .iter()
            .filter(|copy| {
                matches!(
                    copy.reason,
                    TakenCopyReason::NameInUse(_) | TakenCopyReason::NameTaken { .. }
                )
            })
            .flat_map(|copy| &copy.target_ids)
            .filter_map(|id| {
                detail
                    .targets
                    .iter()
                    .find(|target| target.id == id.as_str() && target.scope == Scope::User)
            })
            .map(|target| (target.id.to_string(), target.harness))
            .collect();
        self.update(detail.resource.id.as_str(), |at| *at = taken);
    }

    /// Forgets the Targets `detail` is no longer delivered to: no plan will say they are free.
    pub fn forget_excluded(&self, detail: &ResourceDetail) {
        self.update(detail.resource.id.as_str(), |at| {
            at.retain(|id, _| !detail.excluded_target_ids.contains(id));
        });
    }

    /// Whether the lists show something else now. Clears it.
    #[must_use]
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn of(&self, resource_id: &str, active: &[HarnessId]) -> Vec<HarnessId> {
        let mut harnesses = self
            .lock()
            .get(resource_id)
            .into_iter()
            .flat_map(BTreeMap::values)
            .copied()
            .filter(|harness| active.contains(harness))
            .collect::<Vec<_>>();
        harnesses.sort_unstable();
        harnesses.dedup();
        harnesses
    }
}
