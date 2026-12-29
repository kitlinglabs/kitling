//! Usage observation, activity read models, and current token-footprint maintenance.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::{
    harness::HarnessId, installation::HarnessTarget, library::LibrarySnapshot, resource::Resource,
};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    insights::{
        activity::ActivityCoverageStatus,
        token_footprint::{estimate_listing_footprint, estimate_target_artifact_tokens},
    },
    mutation_effects::MutationEffects,
    usage::{
        UsageObservationBatch, UsageRepository, UsageRepositorySnapshot, UsageResourceBinding,
        UsageSourceCatalog, UsageSupport,
    },
};
use std::collections::{HashMap, HashSet};
use std::fs;
use storage::library_store::{LibraryStore, ResourceTokenFootprint};

pub(super) fn activity_coverage_status(
    catalog: &UsageSourceCatalog,
    statuses: &[(String, String, String)],
    harness: Option<HarnessId>,
    has_observations: bool,
) -> ActivityCoverageStatus {
    let selected = catalog
        .harnesses
        .iter()
        .filter(|entry| harness.is_none_or(|harness| entry.harness == harness))
        .collect::<Vec<_>>();
    let unsupported = selected
        .iter()
        .any(|entry| entry.support == UsageSupport::Unsupported);
    let sources = selected
        .iter()
        .flat_map(|entry| entry.sources.iter())
        .collect::<Vec<_>>();
    let source_statuses = sources
        .iter()
        .filter_map(|source| {
            statuses
                .iter()
                .find(|(stored_harness, stored_source, _)| {
                    stored_harness == source.key.harness.wire_value()
                        && stored_source == source.key.source_id.as_str()
                })
                .map(|(_, _, status)| status.as_str())
        })
        .collect::<Vec<_>>();
    if !unsupported
        && !sources.is_empty()
        && source_statuses.len() == sources.len()
        && source_statuses.iter().all(|status| *status == "complete")
    {
        ActivityCoverageStatus::Complete
    } else if has_observations
        || source_statuses
            .iter()
            .any(|status| matches!(*status, "complete" | "partial"))
    {
        ActivityCoverageStatus::Partial
    } else {
        ActivityCoverageStatus::Unavailable
    }
}

fn target_identity_key(
    target: &HarnessTarget,
    resource_kind: domain::resource::ResourceKind,
) -> String {
    let root_path = target.install_root(resource_kind);
    let root = root_path.to_string_lossy();
    [
        target.id.as_str(),
        target.harness.wire_value(),
        target.scope.wire_value(),
        target.label.as_str(),
        root.as_ref(),
    ]
    .into_iter()
    .map(|part| format!("{}:{part}", part.len()))
    .collect::<Vec<_>>()
    .join("|")
}

fn rendered_listing(
    resource: &domain::resource::Resource,
    harness: HarnessId,
    draft: &engine::target_application::TargetArtifactDraft,
) -> Option<engine::insights::token_footprint::ListingFootprint> {
    let kind = resource.kind;
    if !resource.invocation_policy.allow_model_invocation
        && harnesses::spec::spec(harness).can_deny_model_invocation(kind)
    {
        return Some(engine::insights::token_footprint::ListingFootprint {
            listing_tokens: 0,
            listing_chars: 0,
        });
    }
    let primary = draft
        .files
        .iter()
        .find(|file| file.target_relative_path == draft.primary_relative_path)?;
    let text = std::str::from_utf8(&primary.content).ok()?;
    let listing_text = harnesses::discovery::candidate_metadata::rendered_listing_text(
        &draft.primary_relative_path,
        text,
    );
    estimate_listing_footprint(kind, text, listing_text.as_deref())
}

impl UsageRepository for SqliteLibraryBackend {
    type Error = SqliteLibraryBackendError;

    fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error> {
        if matches!(
            fs::symlink_metadata(LibraryStore::database_path(&self.data_root)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        ) {
            return Ok(UsageRepositorySnapshot::default());
        }
        let (snapshot, checkpoints, file_states, history_start_ms) = self
            .with_projection_index_store(|store| {
                Ok((
                    store.authoritative_metadata_snapshot()?,
                    store.activity_observer_cursors()?,
                    store.activity_observer_file_scans()?,
                    store.activity_history_start_ms()?,
                ))
            })?;
        let mut installations =
            HashMap::<String, Vec<domain::installation::InstallationReceipt>>::new();
        for receipt in snapshot.installation_receipts {
            installations
                .entry(receipt.resource_id.to_string())
                .or_default()
                .push(receipt);
        }
        let resources = snapshot
            .resources
            .into_iter()
            .map(|resource| UsageResourceBinding {
                resource_id: resource.id.clone(),
                name: resource.name.clone(),
                slug: resource.slug.to_string(),
                entrypoint_path: resource.entrypoint_path.clone(),
                kind: resource.kind,
                native_sources: resource.sources.clone(),
                installations: installations
                    .remove(resource.id.as_str())
                    .unwrap_or_default(),
            })
            .collect();
        Ok(UsageRepositorySnapshot {
            resources,
            checkpoints,
            file_states,
            history_start_ms,
        })
    }

    fn commit_usage_batch(&mut self, batch: &UsageObservationBatch) -> Result<usize, Self::Error> {
        self.with_index_store(|store| {
            store.record_activity_batch(
                &batch.observations,
                &batch.sessions,
                &batch.offers,
                Some(&batch.checkpoint),
                &batch.file_states,
            )
        })
    }
}

impl SqliteLibraryBackend {
    /// The footprint of `resource`'s current version in each Target of `snapshot` that can render
    /// it; one stored for the same rendering is reused.
    pub(super) fn token_footprints_of(
        &self,
        resource: &Resource,
        snapshot: &LibrarySnapshot,
    ) -> Result<Vec<ResourceTokenFootprint>, SqliteLibraryBackendError> {
        let mut footprints = Vec::new();
        let Some((resource, bundle)) =
            self.with_index_store(|store| store.resource_with_files(&resource.id))?
        else {
            return Ok(footprints);
        };
        let cached = self.with_index_store(|store| {
            store.current_token_footprints(&resource.id, &resource.bundle_digest)
        })?;
        for target in &snapshot.targets {
            let identity = target_identity_key(target, resource.kind);
            let existing = snapshot.installation_receipts.iter().find(|receipt| {
                receipt.resource_id == resource.id && receipt.target_id == target.id
            });
            let Ok(draft) = self
                .harness_target_gateway
                .render_preview(&resource, &bundle, target, existing)
            else {
                continue;
            };
            let tokenizer_profile = format!(
                "{}@{}",
                engine::insights::token_footprint::REFERENCE_TOKENIZER.name,
                engine::insights::token_footprint::REFERENCE_TOKENIZER.version
            );
            if let Some(cached) = cached.iter().find(|footprint| {
                footprint.target_identity == identity
                    && footprint.harness == target.harness.wire_value()
                    && footprint.scope == target.scope.wire_value()
                    && footprint.primary_relative_path == draft.primary_relative_path
                    && footprint.adapter_contract_version
                        == engine::insights::token_footprint::RENDERER_CONTRACT_VERSION
                    && footprint.tokenizer_profile == tokenizer_profile
            }) {
                footprints.push(cached.clone());
                continue;
            }
            let Ok(footprint) = estimate_target_artifact_tokens(&draft) else {
                continue;
            };
            let listing = rendered_listing(&resource, target.harness, &draft);
            footprints.push(ResourceTokenFootprint {
                resource_id: resource.id.to_string(),
                bundle_digest: resource.bundle_digest.to_string(),
                harness: target.harness.wire_value().to_owned(),
                scope: target.scope.wire_value().to_owned(),
                target_identity: identity,
                primary_relative_path: draft.primary_relative_path,
                tokenizer_profile: format!(
                    "{}@{}",
                    footprint.tokenizer.name, footprint.tokenizer.version
                ),
                adapter_contract_version: footprint.renderer_contract_version,
                instruction_tokens: footprint.instruction_tokens,
                supporting_text_tokens: footprint.supporting_text_tokens,
                full_text_tokens: footprint.full_bundle_tokens,
                excluded_file_count: footprint.excluded_file_count,
                computed_at_ms: Utc::now().timestamp_millis(),
                listing_tokens: listing.map(|listing| listing.listing_tokens),
                listing_chars: listing.map(|listing| listing.listing_chars),
            });
        }
        Ok(footprints)
    }

    pub(super) fn refresh_mutation_token_footprints(
        &self,
        effects: &MutationEffects,
    ) -> Result<(), SqliteLibraryBackendError> {
        let resource_ids = effects.footprints.iter().cloned().collect::<HashSet<_>>();
        self.refresh_current_token_footprints(&resource_ids)
    }

    pub(super) fn refresh_current_token_footprints(
        &self,
        resource_ids: &HashSet<ResourceId>,
    ) -> Result<(), SqliteLibraryBackendError> {
        if resource_ids.is_empty() {
            return Ok(());
        }
        let mut snapshot = self.with_authoritative_index_store(|store| {
            store.authoritative_metadata_of(resource_ids)
        })?;
        self.apply_inventory(&mut snapshot);
        let mut resource_bundles = Vec::with_capacity(snapshot.resources.len());
        let mut footprints = Vec::new();
        for resource in &snapshot.resources {
            match self.token_footprints_of(resource, &snapshot) {
                Ok(computed) => {
                    resource_bundles
                        .push((resource.id.to_string(), resource.bundle_digest.to_string()));
                    footprints.extend(computed);
                }
                // The others still get theirs; this one is tried again at the next launch.
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    %error,
                    "a Resource's token footprint could not be computed"
                ),
            }
        }
        self.with_index_store(|store| {
            store
                .replace_current_token_footprints(&resource_bundles, &footprints)
                .map(|_| ())
        })?;
        Ok(())
    }

    pub(super) fn initialize_current_token_footprints(&mut self) -> bool {
        if self.token_footprints_initialized {
            return false;
        }
        self.token_footprints_initialized = true;
        let missing = self
            .with_index_store(|store| store.resources_missing_token_footprints())
            .unwrap_or_default();
        if missing.is_empty() {
            return false;
        }
        if let Err(error) = self.refresh_current_token_footprints(&missing) {
            tracing::warn!(error = %error, "current Resource token footprints could not be initialized");
            return false;
        }
        true
    }
}
