//! Candidate normalization: shared-source coalescing.

use domain::{
    discovery::{DiscoveryCandidate, DiscoveryStatus},
    resource::ResourceKind,
};
use std::collections::HashMap;

/// Combines identical bundles into one item with multiple tool locations.
///
/// The comparison is deliberately independent of harness and path for reusable bundles. A skill
/// installed into `.claude`, `.agents`, `.cursor`, or another Harness is one library resource when
/// its verified bundle is identical. Ambient instruction documents are the exception: their path
/// is part of their identity because moving an `AGENTS.md` changes the project behavior it
/// controls. This keeps duplicate handling in one Harness-agnostic reconciliation path instead of
/// teaching every harness pair how to merge.
pub(super) fn coalesce_shared_candidates(candidates: &mut Vec<DiscoveryCandidate>) {
    let mut coalesced = Vec::<DiscoveryCandidate>::with_capacity(candidates.len());
    let mut positions = HashMap::with_capacity(candidates.len());
    for candidate in candidates.drain(..) {
        // Instructions are scoped documents rather than reusable bundles. Two identical
        // AGENTS.md files at different paths must remain separate resources so their
        // `relative_path` and installation scope are not lost during shared discovery.
        let key = (
            candidate.item.kind,
            candidate.item.fingerprint.clone(),
            (candidate.item.kind == ResourceKind::Instruction).then(|| {
                candidate
                    .item
                    .locations
                    .first()
                    .map(|location| location.logical_path.clone())
            }),
        );
        let Some(&position) = positions.get(&key) else {
            positions.insert(key, coalesced.len());
            coalesced.push(candidate);
            continue;
        };
        let existing = &mut coalesced[position];
        if matches!(
            candidate.item.status,
            DiscoveryStatus::Invalid | DiscoveryStatus::Blocked
        ) {
            existing.item.status = DiscoveryStatus::Blocked;
        }

        for location in candidate.item.locations {
            let already_present = existing.item.locations.iter().any(|present| {
                present.harness == location.harness
                    && present.scope == location.scope
                    && present.project_id == location.project_id
                    && present.logical_path == location.logical_path
                    && present.real_path == location.real_path
                    && present.format == location.format
            });
            if !already_present {
                existing.item.locations.push(location);
            }
        }
        for diagnostic in candidate.item.diagnostics {
            if !existing.item.diagnostics.contains(&diagnostic) {
                existing.item.diagnostics.push(diagnostic);
            }
        }
        if existing.metadata_repair.is_none() {
            existing.metadata_repair = candidate.metadata_repair;
        }
    }
    *candidates = coalesced;
}
