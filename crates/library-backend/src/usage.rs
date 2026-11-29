//! Usage observation, activity read models, and current token-footprint maintenance.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, parse_harness_wire};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, installation::HarnessTarget, library::LibrarySnapshot};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    insights::{
        activity::ActivityCoverageStatus,
        token_footprint::{estimate_listing_footprint, estimate_target_artifact_tokens},
    },
    mutations::{LibraryMutation, MutationOutcome},
    usage::{
        UsageChangedPath, UsageCheckpoint, UsageCoverageReason, UsageFileScanState,
        UsageObservationBatch, UsageRepository, UsageRepositorySnapshot, UsageResourceBinding,
        UsageSourceCatalog, UsageSourceCoverage, UsageSourceId, UsageSourceKey, UsageSupport,
    },
};
use std::collections::{HashMap, HashSet};
use std::fs;
use storage::{
    LibraryError,
    library_store::{
        ActivityObserverCursor, ActivityObserverFileScan, LibraryStore, ResourceActivityEvent,
        ResourceTokenFootprint, UsageSessionModelRecord, UsageSessionOfferRecord,
        UsageSessionRecord,
    },
};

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

/// Encodes every field of the engine `TargetIdentity` in a bounded, deterministic storage key.
/// Length-prefixing keeps the key unambiguous even when labels or paths contain delimiters.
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

/// The idle cost of one rendered artifact, read from its rendered primary file: the harness
/// reads the listing values, the engine counts them.
fn rendered_listing(
    kind: domain::resource::ResourceKind,
    draft: &engine::target_application::TargetArtifactDraft,
) -> Option<engine::insights::token_footprint::ListingFootprint> {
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
        let (snapshot, cursors, file_scans, history_start_ms) =
            self.with_projection_index_store(|store| {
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
        let checkpoints = cursors
            .into_iter()
            .map(usage_checkpoint_from_storage)
            .collect::<Result<Vec<_>, _>>()?;
        let file_states = file_scans
            .into_iter()
            .map(|file_scan| {
                Ok(UsageFileScanState {
                    source: UsageSourceKey::new(
                        parse_harness_wire(&file_scan.harness).ok_or_else(|| {
                            SqliteLibraryBackendError::Index(LibraryError::Invalid(format!(
                                "unknown activity harness {}",
                                file_scan.harness
                            )))
                        })?,
                        UsageSourceId::try_new(file_scan.source_id).map_err(|error| {
                            SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(
                                error,
                            )))
                        })?,
                    ),
                    relative_path: UsageChangedPath::try_new(file_scan.relative_path).map_err(
                        |error| {
                            SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(
                                error,
                            )))
                        },
                    )?,
                    offset: file_scan.offset,
                    device: file_scan.device,
                    inode: file_scan.inode,
                    last_scanned_at_ms: file_scan.last_scanned_at_ms,
                })
            })
            .collect::<Result<Vec<_>, SqliteLibraryBackendError>>()?;
        Ok(UsageRepositorySnapshot {
            resources,
            checkpoints,
            file_states,
            history_start_ms,
        })
    }

    fn commit_usage_batch(&mut self, batch: &UsageObservationBatch) -> Result<usize, Self::Error> {
        let events = batch
            .observations
            .iter()
            .map(|observation| ResourceActivityEvent {
                event_key: observation.event_key.clone(),
                resource_id: observation.resource_id.as_str().to_owned(),
                harness: observation.harness.wire_value().to_owned(),
                source_id: observation.source_id.as_str().to_owned(),
                scope: observation
                    .scope
                    .map(domain::resource::Scope::wire_value)
                    .map(ToOwned::to_owned),
                observed_at_ms: observation.observed_at_ms,
                bundle_digest: observation.bundle_digest.clone(),
                confidence: match observation.confidence {
                    engine::insights::activity::ActivityConfidence::Confirmed => "confirmed",
                    engine::insights::activity::ActivityConfidence::Inferred => "inferred",
                }
                .to_owned(),
                detection_method: observation.detection_method.clone(),
                // `None` is filled from the current footprint inside the commit.
                instruction_tokens: observation.instruction_tokens,
                tokenizer_profile: None,
                adapter_contract_version: None,
            })
            .collect::<Vec<_>>();
        let sessions = batch
            .sessions
            .iter()
            .map(|session| UsageSessionRecord {
                session_key: session.session_key.clone(),
                harness: session.harness.wire_value().to_owned(),
                source_id: session.source_id.as_str().to_owned(),
                started_at_ms: session.started_at_ms,
            })
            .collect::<Vec<_>>();
        let offers = batch
            .offers
            .iter()
            .map(|offer| UsageSessionOfferRecord {
                session_key: offer.session_key.clone(),
                resource_id: offer.resource_id.as_str().to_owned(),
            })
            .collect::<Vec<_>>();
        let models = batch
            .models
            .iter()
            .map(|model| UsageSessionModelRecord {
                session_key: model.session_key.clone(),
                model: model.model.clone(),
            })
            .collect::<Vec<_>>();
        let cursor = ActivityObserverCursor {
            harness: batch.source.harness.wire_value().to_owned(),
            source_id: batch.source.source_id.as_str().to_owned(),
            observer_version: batch.checkpoint.observer_version,
            cursor_json: batch.checkpoint.cursor.clone(),
            observing_since_ms: batch.checkpoint.observing_since_ms,
            last_scan_at_ms: batch.checkpoint.last_scan_at_ms,
            status: batch.checkpoint.coverage.status().to_owned(),
        };
        let file_scans = batch
            .file_states
            .iter()
            .map(|file_state| ActivityObserverFileScan {
                harness: file_state.source.harness.wire_value().to_owned(),
                source_id: file_state.source.source_id.as_str().to_owned(),
                relative_path: file_state
                    .relative_path
                    .as_path()
                    .to_string_lossy()
                    .into_owned(),
                offset: file_state.offset,
                device: file_state.device,
                inode: file_state.inode,
                last_scanned_at_ms: file_state.last_scanned_at_ms,
            })
            .collect::<Vec<_>>();
        self.with_index_store(|store| {
            store.record_activity_batch(
                &events,
                &sessions,
                &offers,
                &models,
                Some(&cursor),
                &file_scans,
            )
        })
    }
}

fn usage_checkpoint_from_storage(
    cursor: ActivityObserverCursor,
) -> Result<UsageCheckpoint, SqliteLibraryBackendError> {
    let harness = parse_harness_wire(&cursor.harness).ok_or_else(|| {
        SqliteLibraryBackendError::Index(LibraryError::Invalid(format!(
            "unknown activity harness {}",
            cursor.harness
        )))
    })?;
    let source_id = UsageSourceId::try_new(cursor.source_id).map_err(|error| {
        SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(error)))
    })?;
    let coverage = match cursor.status.as_str() {
        "complete" => UsageSourceCoverage::Complete {
            available_since_ms: Some(cursor.observing_since_ms),
            covered_through_ms: cursor.last_scan_at_ms.ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "complete activity checkpoint has no high-water mark".into(),
                ))
            })?,
        },
        "partial" => UsageSourceCoverage::Partial {
            available_since_ms: Some(cursor.observing_since_ms),
            covered_through_ms: cursor.last_scan_at_ms,
            reason: UsageCoverageReason::Bounded,
        },
        "unavailable" => UsageSourceCoverage::Unavailable {
            reason: UsageCoverageReason::SourceUnreadable,
        },
        "unsupported" => UsageSourceCoverage::Unsupported,
        status => {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                format!("unknown activity coverage status {status}"),
            )));
        }
    };
    Ok(UsageCheckpoint {
        source: UsageSourceKey::new(harness, source_id),
        observer_version: cursor.observer_version,
        cursor: cursor.cursor_json,
        observing_since_ms: cursor.observing_since_ms,
        last_scan_at_ms: cursor.last_scan_at_ms,
        coverage,
    })
}

impl SqliteLibraryBackend {
    pub(super) fn compute_current_token_footprints(
        &self,
        snapshot: &LibrarySnapshot,
    ) -> Result<Vec<ResourceTokenFootprint>, SqliteLibraryBackendError> {
        let mut footprints = Vec::new();
        for metadata_resource in &snapshot.resources {
            let Some((resource, bundle)) =
                self.with_index_store(|store| store.resource_with_files(&metadata_resource.id))?
            else {
                continue;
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
                let listing = rendered_listing(resource.kind, &draft);
                footprints.push(ResourceTokenFootprint {
                    resource_id: resource.id.to_string(),
                    bundle_digest: resource.bundle_digest.to_string(),
                    harness: target.harness.wire_value().to_owned(),
                    scope: target.scope.wire_value().to_owned(),
                    target_identity: identity,
                    primary_relative_path: draft.primary_relative_path.clone(),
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
        }
        Ok(footprints)
    }

    pub(super) fn refresh_mutation_token_footprints(
        &self,
        mutation: &LibraryMutation,
        outcome: &MutationOutcome,
    ) -> Result<(), SqliteLibraryBackendError> {
        let resource_id = match outcome {
            MutationOutcome::Resource { resource_id }
            | MutationOutcome::ResourceCommitted { resource_id, .. }
            | MutationOutcome::SharedSourceUpdated { resource_id }
            | MutationOutcome::AvailabilityRemoved { resource_id, .. } => resource_id,
            MutationOutcome::Installed { .. } => {
                let LibraryMutation::Install { plan } = mutation else {
                    return Ok(());
                };
                &plan.resource_id
            }
            MutationOutcome::LinkedGroupInstalled { .. } => {
                let LibraryMutation::InstallLinkedGroup { plan } = mutation else {
                    return Ok(());
                };
                &plan.resource_id
            }
            _ => return Ok(()),
        };
        self.refresh_current_token_footprints(Some(&HashSet::from([resource_id.clone()])))
    }

    pub(super) fn refresh_current_token_footprints(
        &self,
        resource_ids: Option<&HashSet<ResourceId>>,
    ) -> Result<(), SqliteLibraryBackendError> {
        if resource_ids.is_some_and(HashSet::is_empty) {
            return Ok(());
        }
        let mut snapshot =
            self.with_authoritative_index_store(|store| store.authoritative_metadata_snapshot())?;
        if let Some(resource_ids) = resource_ids {
            snapshot
                .resources
                .retain(|resource| resource_ids.contains(&resource.id));
        }
        self.apply_inventory(&mut snapshot);
        let resource_bundles = snapshot
            .resources
            .iter()
            .map(|resource| (resource.id.to_string(), resource.bundle_digest.to_string()))
            .collect::<Vec<_>>();
        let footprints = self.compute_current_token_footprints(&snapshot)?;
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
        let needs_refresh = self
            .with_index_store(|store| store.has_missing_current_token_footprints())
            .unwrap_or(false);
        if !needs_refresh {
            return false;
        }
        if let Err(error) = self.refresh_current_token_footprints(None) {
            tracing::warn!(error = %error, "current Resource token footprints could not be initialized");
            return false;
        }
        true
    }
}
