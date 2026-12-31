//! The Resources that took in an edit made in a harness and still have to be delivered.
//!
//! An observation takes such an edit in as the new version and commits it, so the other harnesses
//! have to get it even when what the observation returns is superseded. The runtime takes these
//! after each observation and queues their delivery.

use domain::identifiers::ResourceId;
use std::sync::{Arc, Mutex, PoisonError};

#[derive(Clone, Debug, Default)]
pub struct AdoptedEdits {
    resource_ids: Arc<Mutex<Vec<ResourceId>>>,
}

impl AdoptedEdits {
    pub(crate) fn record(&self, resource_id: ResourceId) {
        self.resource_ids
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(resource_id);
    }

    /// Those recorded since they were last taken.
    #[must_use]
    pub fn take(&self) -> Vec<ResourceId> {
        std::mem::take(
            &mut *self
                .resource_ids
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }
}
