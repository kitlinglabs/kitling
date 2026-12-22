//! Native source observation and automatic adoption.

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, delivery};
use domain::discovery::DiscoveryCandidate;
use domain::resource::{ResourceKind, slugify};
use engine::mutations::{MutationFailure, MutationOutcome};
use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt;
use storage::authoring::{AdoptedResourceInput, AuthoringError};

fn log_adoption_failure(candidate: &DiscoveryCandidate, error: &dyn fmt::Display) {
    tracing::warn!(
        candidate_id = %candidate.item.id,
        slug = %candidate.item.slug,
        kind = ?candidate.item.kind,
        source = ?candidate.item.locations.first().map(|location| &location.logical_path),
        error = %error,
        "native resource adoption failed"
    );
}

/// A scan's candidates are adopted after the scan ended, so a copy deleted in between must not
/// come back as a new Resource.
fn still_on_disk(candidate: &DiscoveryCandidate) -> Option<Cow<'_, DiscoveryCandidate>> {
    let present = |location: &&domain::discovery::DiscoveryLocation| {
        !matches!(
            std::fs::symlink_metadata(&location.real_path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    };
    let locations = &candidate.item.locations;
    if locations.iter().all(|location| present(&location)) {
        return Some(Cow::Borrowed(candidate));
    }
    let remaining: Vec<_> = locations.iter().filter(present).cloned().collect();
    if remaining.is_empty() {
        tracing::debug!(
            candidate_id = %candidate.item.id,
            slug = %candidate.item.slug,
            "a discovered copy is gone, so it is not adopted"
        );
        return None;
    }
    let mut current = candidate.clone();
    current.item.locations = remaining;
    Some(Cow::Owned(current))
}

impl SqliteLibraryBackend {
    /// Restores Library files deleted from disk (macOS empties a Library kept under `/tmp`) from
    /// tracked native copies that still match their manifests exactly. Best effort: a failure is
    /// logged without failing the observation.
    pub(super) fn restore_missing_library_files(&self, resources: &[domain::resource::Resource]) {
        let missing = self.with_index_store(|store| {
            Ok(resources
                .iter()
                .filter(|resource| {
                    store
                        .resource_files_missing(resource)
                        .unwrap_or_else(|error| {
                            tracing::debug!(
                                resource_id = %resource.id,
                                %error,
                                "could not check Library files for repair"
                            );
                            false
                        })
                })
                .collect::<Vec<_>>())
        });
        let missing = match missing {
            Ok(missing) if missing.is_empty() => return,
            Ok(missing) => missing,
            Err(error) => {
                tracing::warn!(%error, "could not check Library files for repair");
                return;
            }
        };
        let repaired = self.with_authoritative_index_store(|store| {
            for resource in missing {
                if let Err(error) = store.restore_missing_files(resource) {
                    tracing::warn!(
                        resource_id = %resource.id,
                        %error,
                        "could not restore missing Library files"
                    );
                }
            }
            Ok(())
        });
        if let Err(error) = repaired {
            tracing::warn!(%error, "could not restore missing Library files");
        }
    }

    /// Leaves [`AdoptedResourceInput::delivered_command_harness`] only on a Skill some Command,
    /// in the Library or in this batch, answers for. Any other Skill is adopted in its turn.
    fn keep_command_hints_with_a_command(
        &self,
        inputs: &mut [AdoptedResourceInput],
    ) -> Result<(), SqliteLibraryBackendError> {
        if inputs
            .iter()
            .all(|input| input.delivered_command_harness.is_none())
        {
            return Ok(());
        }
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let batch = inputs
            .iter()
            .filter(|input| input.kind == ResourceKind::Command)
            .map(|input| slugify(&input.name))
            .collect::<HashSet<_>>();
        for input in inputs
            .iter_mut()
            .filter(|input| input.delivered_command_harness.is_some())
        {
            let slug = slugify(&input.name);
            let answered = batch.contains(&slug)
                || snapshot.resources.iter().any(|resource| {
                    resource.kind == ResourceKind::Command
                        && engine::plugin_name::answers_to(resource, &slug)
                });
            if !answered {
                input.delivered_command_harness = None;
            }
        }
        Ok(())
    }

    pub(super) fn adopt_native_resources(
        &self,
        candidates: &[DiscoveryCandidate],
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let authoring = storage::authoring::ResourceAuthoring::default()
            .with_copy_equivalence(harnesses::invocation_keys::same_apart_from_invocation_keys)
            .with_command_copy_equivalence(harnesses::catalog::holds_delivered_command)
            .with_agent_copy_equivalence(harnesses::catalog::holds_delivered_agent);
        let mut adopted_count = 0;
        let mut linked_count = 0;
        let mut failures = Vec::new();
        let mut remaining_review_count = 0;
        let mut pending = Vec::new();
        let mut inputs = Vec::new();
        let candidates: Vec<_> = candidates.iter().filter_map(still_on_disk).collect();
        for candidate in candidates.iter().map(Cow::as_ref) {
            match candidate.item.status {
                domain::discovery::DiscoveryStatus::New
                | domain::discovery::DiscoveryStatus::Adopted
                | domain::discovery::DiscoveryStatus::Updated
                | domain::discovery::DiscoveryStatus::Conflict => {
                    let was_new = candidate.item.status == domain::discovery::DiscoveryStatus::New;
                    match delivery::adopted_input(candidate) {
                        Ok(mut input) => {
                            input.delivered_command_harness = delivery::delivered_command_harness(
                                &self.harness_environment,
                                candidate,
                            );
                            pending.push((candidate, was_new));
                            inputs.push(input);
                        }
                        Err(error) => {
                            let error = error.to_string();
                            log_adoption_failure(candidate, &error);
                            remaining_review_count += 1;
                            failures.push(MutationFailure {
                                item_id: candidate.item.id.clone(),
                                error,
                            });
                        }
                    }
                }
                domain::discovery::DiscoveryStatus::Superseded => {}
                domain::discovery::DiscoveryStatus::Invalid
                | domain::discovery::DiscoveryStatus::Blocked => {
                    remaining_review_count += 1;
                }
            }
        }

        self.name_kept_versions(&mut inputs)?;
        self.keep_command_hints_with_a_command(&mut inputs)?;
        let outcomes = authoring.adopt_native_resources(&self.data_root, inputs)?;
        if outcomes.len() != pending.len() {
            return Err(SqliteLibraryBackendError::Authoring(
                AuthoringError::RecoveryRequired(
                    "native adoption batch returned an incomplete outcome set".into(),
                ),
            ));
        }
        let mut affected_resource_ids = HashSet::new();
        for ((candidate, was_new), outcome) in pending.into_iter().zip(outcomes) {
            match outcome {
                Ok(resource) => {
                    if let Err(error) = self.approve_adopted_files(&resource, candidate) {
                        tracing::warn!(error = %error, "adopted files could not be approved");
                    }
                    affected_resource_ids.insert(resource.id.clone());
                    if was_new {
                        adopted_count += 1;
                    } else {
                        linked_count += 1;
                    }
                }
                Err(error) => {
                    log_adoption_failure(candidate, &error);
                    remaining_review_count += 1;
                    failures.push(MutationFailure {
                        item_id: candidate.item.id.clone(),
                        error: error.to_string(),
                    });
                }
            }
        }

        if let Err(error) = self.refresh_current_token_footprints(Some(&affected_resource_ids)) {
            tracing::warn!(error = %error, "adopted Resource token footprints could not be refreshed");
        }

        Ok(MutationOutcome::Adoption {
            resource_ids: {
                let mut ids = affected_resource_ids.into_iter().collect::<Vec<_>>();
                ids.sort();
                ids.into_boxed_slice()
            },
            adopted_count,
            linked_count,
            remaining_review_count,
            failures,
        })
    }
}
