//! The harnesses each Resource waits for because something else has its name there.
//!
//! Finding that out reads harness folders, so a list never does. Each detail read, the app's and
//! a delivery pass's alike, asks one rule about every user Target
//! (`SqliteLibraryBackend::names_taken`) and keeps the whole answer here, so the lists never mix
//! what two reads found.

use domain::harness::HarnessId;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The user Targets a name is taken at, with their harnesses.
pub(crate) type TakenAt = BTreeMap<String, HarnessId>;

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

    /// Replaces what is known of `resource_id`: every Target something else has its name at now.
    pub(crate) fn observed(&self, resource_id: &str, taken: TakenAt) {
        let mut by_resource = self.lock();
        let known = by_resource.get(resource_id);
        if known.map_or_else(|| taken.is_empty(), |known| *known == taken) {
            return;
        }
        if taken.is_empty() {
            by_resource.remove(resource_id);
        } else {
            by_resource.insert(resource_id.to_owned(), taken);
        }
        drop(by_resource);
        self.changed.store(true, Ordering::Release);
    }

    /// Whether the lists show something else now. Clears it.
    #[must_use]
    pub fn take_changed(&self) -> bool {
        self.changed.swap(false, Ordering::AcqRel)
    }

    /// The Resources [`Self::of`] names a harness for, in order.
    pub(crate) fn resource_ids(&self, active: &[HarnessId]) -> Vec<String> {
        let mut ids = self
            .lock()
            .iter()
            .filter(|(_, taken)| taken.values().any(|harness| active.contains(harness)))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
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
