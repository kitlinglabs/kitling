//! The Resources automatic Harness delivery is about to update.
//!
//! The runtime's scheduler knows which deliveries are queued or running and keeps this current;
//! every execution lane reads it when it counts what needs attention, so an `Outdated` copy that
//! delivery is about to bring to the new version is not reported as something to fix.

use std::sync::{Arc, Mutex, PoisonError};
use storage::library_store::AwaitedDelivery;

#[derive(Clone, Debug, Default)]
pub struct SharedAwaitedDelivery {
    awaited: Arc<Mutex<AwaitedDelivery>>,
}

impl SharedAwaitedDelivery {
    pub fn set(&self, awaited: AwaitedDelivery) {
        *self.awaited.lock().unwrap_or_else(PoisonError::into_inner) = awaited;
    }

    #[must_use]
    pub fn current(&self) -> AwaitedDelivery {
        self.awaited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
