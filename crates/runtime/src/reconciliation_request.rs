//! Harness reconciliation cursor admitted by the scheduler and advanced by execution.

use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use std::{collections::VecDeque, sync::Arc};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HarnessReconciliationScope {
    Harness(HarnessId),
    Resource(ResourceId),
    SelectedResources(Arc<[ResourceId]>),
    AllActive,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessReconciliationRequest {
    pub scope: HarnessReconciliationScope,
    // Assigned by scheduler admission and retained across automatic writes.
    pub scheduler_generation: Option<u64>,
    pub after_resource_id: Option<ResourceId>,
    pub pending_resource_ids: VecDeque<ResourceId>,
    pub scan_exhausted: bool,
    pub processed_target_ids: Vec<String>,
    // Consecutive transient read failures at the current position.
    pub transient_failures: u8,
    // Consecutive stale reads at the current position (a write overlapped each).
    pub stale_reads: u8,
    /// The Targets the pass's first Resource read discovered: the rest of the pass reads with
    /// them instead of discovering them for every Resource. A change to a Project or a harness
    /// queues its own pass, which discovers again.
    pub discovered_targets: Option<Arc<[domain::installation::HarnessTarget]>>,
}

impl HarnessReconciliationRequest {
    #[must_use]
    pub fn harness(harness: HarnessId) -> Self {
        Self {
            scope: HarnessReconciliationScope::Harness(harness),
            ..Self::all_active()
        }
    }

    #[must_use]
    pub fn resource(resource_id: ResourceId) -> Self {
        Self {
            scope: HarnessReconciliationScope::Resource(resource_id),
            ..Self::all_active()
        }
    }

    #[must_use]
    pub const fn all_active() -> Self {
        Self {
            scope: HarnessReconciliationScope::AllActive,
            scheduler_generation: None,
            after_resource_id: None,
            pending_resource_ids: VecDeque::new(),
            scan_exhausted: false,
            processed_target_ids: Vec::new(),
            transient_failures: 0,
            stale_reads: 0,
            discovered_targets: None,
        }
    }

    #[must_use]
    pub fn resources(mut resource_ids: Vec<ResourceId>) -> Option<Self> {
        resource_ids.sort();
        resource_ids.dedup();
        if resource_ids.is_empty() {
            return None;
        }
        Some(Self {
            scope: HarnessReconciliationScope::SelectedResources(resource_ids.into()),
            ..Self::all_active()
        })
    }

    #[must_use]
    pub fn next_resource(&self, resource_id: ResourceId) -> Option<Self> {
        if matches!(self.scope, HarnessReconciliationScope::Resource(_)) {
            return None;
        }
        let mut next = self.clone();
        next.pending_resource_ids.pop_front();
        next.after_resource_id = Some(resource_id);
        next.processed_target_ids.clear();
        next.transient_failures = 0;
        next.stale_reads = 0;
        (!next.pending_resource_ids.is_empty() || !next.scan_exhausted).then_some(next)
    }

    #[must_use]
    pub fn subsumes(&self, other: &Self) -> bool {
        self.is_unstarted()
            && (matches!(self.scope, HarnessReconciliationScope::AllActive)
                || self.scope == other.scope
                || matches!((&self.scope, &other.scope),
                    (HarnessReconciliationScope::SelectedResources(selected), HarnessReconciliationScope::Resource(resource_id))
                        if selected.binary_search(resource_id).is_ok()))
    }

    fn is_unstarted(&self) -> bool {
        self.after_resource_id.is_none()
            && self.pending_resource_ids.is_empty()
            && !self.scan_exhausted
            && self.processed_target_ids.is_empty()
    }

    pub fn merge_selected_resources(&mut self, other: &Self) -> bool {
        if !self.is_unstarted() || !other.is_unstarted() {
            return false;
        }
        let (
            HarnessReconciliationScope::SelectedResources(current),
            HarnessReconciliationScope::SelectedResources(incoming),
        ) = (&self.scope, &other.scope)
        else {
            return false;
        };
        let mut resource_ids = current.to_vec();
        resource_ids.extend(incoming.iter().cloned());
        resource_ids.sort();
        resource_ids.dedup();
        self.scope = HarnessReconciliationScope::SelectedResources(resource_ids.into());
        true
    }

    #[must_use]
    pub fn after_automatic_target(&self, target_id: String) -> Self {
        let mut next = self.clone();
        if !next.processed_target_ids.contains(&target_id) {
            next.processed_target_ids.push(target_id);
        }
        next
    }

    #[must_use]
    pub fn after_transient_failure(&self, max_attempts: u8) -> Option<Self> {
        (self.transient_failures < max_attempts).then(|| {
            let mut retry = self.clone();
            retry.transient_failures += 1;
            retry
        })
    }

    #[must_use]
    pub fn after_stale_read(&self, max_reads: u8) -> Option<Self> {
        (self.stale_reads < max_reads).then(|| {
            let mut retry = self.clone();
            retry.stale_reads += 1;
            retry
        })
    }

    #[must_use]
    pub fn target_is_pending(&self, target_id: &str) -> bool {
        !self
            .processed_target_ids
            .iter()
            .any(|processed| processed == target_id)
    }
}

#[must_use]
pub fn newly_active_harnesses(
    previous_active: &[HarnessId],
    current_active: &[HarnessId],
) -> Vec<HarnessId> {
    current_active
        .iter()
        .copied()
        .filter(|harness| !previous_active.contains(harness))
        .collect()
}

/// Active harnesses that read the skills folder of a harness just turned on or off, other than
/// the newly active ones.
///
/// Whether each keeps its own copy of a Skill depends on that harness (decision 1 of
/// architecture docs), so its Targets are checked again.
#[must_use]
pub fn readers_to_recheck(
    previous_active: &[HarnessId],
    current_active: &[HarnessId],
) -> Vec<HarnessId> {
    let newly_active = newly_active_harnesses(previous_active, current_active);
    let changed = previous_active
        .iter()
        .filter(|harness| !current_active.contains(harness))
        .chain(&newly_active);
    let mut readers = Vec::new();
    for &harness in changed {
        for scope in [
            domain::resource::Scope::User,
            domain::resource::Scope::Project,
        ] {
            for reader in harnesses::inventory::skill_folder_readers(harness, scope) {
                if current_active.contains(&reader)
                    && previous_active.contains(&reader)
                    && !readers.contains(&reader)
                {
                    readers.push(reader);
                }
            }
        }
    }
    readers
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::test_support::test_id;

    #[test]
    fn only_newly_active_harnesses_request_delivery_reconciliation() {
        assert!(
            newly_active_harnesses(&[HarnessId::Codex, HarnessId::Cursor], &[HarnessId::Codex])
                .is_empty()
        );
        assert_eq!(
            newly_active_harnesses(&[HarnessId::Codex], &[HarnessId::Codex, HarnessId::Cursor]),
            vec![HarnessId::Cursor]
        );
    }

    #[test]
    fn turning_codex_on_or_off_rechecks_the_readers_of_its_folder() {
        let with_codex = [HarnessId::Codex, HarnessId::Pi, HarnessId::ClaudeCode];
        let without = [HarnessId::Pi, HarnessId::ClaudeCode];
        assert_eq!(
            readers_to_recheck(&with_codex, &without),
            vec![HarnessId::Pi]
        );
        assert_eq!(
            readers_to_recheck(&without, &with_codex),
            vec![HarnessId::Pi]
        );
        assert!(readers_to_recheck(&without, &without).is_empty());
    }

    #[test]
    fn automatic_reconciliation_advances_past_a_failed_target_without_retrying() {
        let request = HarnessReconciliationRequest::resource(test_id::<ResourceId>("resource"));
        let continuation = request.after_automatic_target("codex".to_owned());
        assert!(!continuation.target_is_pending("codex"));

        let next_target = continuation.after_automatic_target("cursor".to_owned());
        assert!(!next_target.target_is_pending("cursor"));
    }

    #[test]
    fn reconciliation_continuation_keeps_batch_and_cursor_through_target_retries() {
        let first = test_id::<ResourceId>("a");
        let second = test_id::<ResourceId>("b");
        let mut request = HarnessReconciliationRequest::all_active();
        request.pending_resource_ids = VecDeque::from([first.clone(), second.clone()]);
        request.scan_exhausted = true;
        let retry = request.after_automatic_target("codex".into());
        assert_eq!(retry.pending_resource_ids, request.pending_resource_ids);
        assert!(!retry.target_is_pending("codex"));
        let next = retry
            .next_resource(first.clone())
            .unwrap_or_else(|| panic!("next Resource missing"));
        assert_eq!(next.after_resource_id, Some(first));
        assert_eq!(next.pending_resource_ids, VecDeque::from([second.clone()]));
        assert!(next.target_is_pending("codex"));
        assert!(next.next_resource(second).is_none());
    }

    #[test]
    fn reconciliation_full_batch_requests_the_next_keyset() {
        let resource_id = test_id::<ResourceId>("last-in-batch");
        let mut request = HarnessReconciliationRequest::all_active();
        request.pending_resource_ids.push_back(resource_id.clone());
        let next = request
            .next_resource(resource_id.clone())
            .unwrap_or_else(|| panic!("scan continuation missing"));
        assert!(next.pending_resource_ids.is_empty());
        assert_eq!(next.after_resource_id, Some(resource_id));
        assert!(!next.scan_exhausted);
    }
}
