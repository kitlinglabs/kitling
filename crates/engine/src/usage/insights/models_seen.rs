//! What Usage saw of each AI harness's models: the read model eval setup offers models from.

use std::collections::BTreeMap;

use domain::harness::HarnessId;

/// Most model ids [`HarnessModelsSeen`] keeps for one harness.
pub const MAX_MODELS_SEEN_PER_HARNESS: usize = 8;

/// What Usage saw of each AI harness: the models its sessions ran on, and which one is used most.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HarnessModelsSeen {
    /// Per harness, the distinct model ids its sessions ran on, most recent first, at most
    /// [`MAX_MODELS_SEEN_PER_HARNESS`].
    pub models: BTreeMap<HarnessId, Vec<String>>,
    /// The harness with the most top-level sessions started at or after `since_ms`; ties go to
    /// the one with the latest session; `None` when Usage recorded none.
    pub most_used: Option<HarnessId>,
}

impl HarnessModelsSeen {
    /// The model ids `harness`'s sessions ran on, most recent first; empty when Usage saw none.
    #[must_use]
    pub fn models_for(&self, harness: HarnessId) -> &[String] {
        self.models.get(&harness).map_or(&[], Vec::as_slice)
    }
}
