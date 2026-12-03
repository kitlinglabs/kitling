//! Moving Kitling's own harness copies into Kitling's plugin.
//!
//! Claude Code loads Kitling's Skills, Agents and Commands from Kitling's plugin folder. A copy
//! that sits in a plugin folder Kitling wrote under a former plugin name would load beside the
//! plugin's, so once the plugin's copy is installed and in sync, that copy is removed through a
//! reviewed availability removal on any refresh. Only a copy that is still exactly what Kitling
//! adopted moves, and the Library keeps the adopted bytes as a Revision, so nothing is lost.
//!
//! A copy the user keeps in their own folder (`~/.claude/skills/<name>`) never moves on its
//! own: it is the user's copy at that Target ([`SqliteLibraryBackend::own_copy_targets`]), and
//! it moves only when they take it over from the Resource's detail. Nothing in a folder a harness
//! manages itself (Claude's `skills/synced`) ever moves.

use std::collections::HashMap;
use std::path::Path;

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::installation::{InstallationReceipt, InstallationStatus};
use domain::lineage::Precondition;
use domain::resource::{NativeSourceRef, Resource, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::ids::LibraryId;
use engine::insights::deletion::{AvailabilityRemovalPlan, DeletionArtifactState};
use engine::mutations::LibraryMutation;
use engine::operation::OperationContext;
use harnesses::inventory::HarnessEnvironment;

impl SqliteLibraryBackend {
    /// Moves every adopted copy in a former Kitling plugin folder whose plugin copy is in sync
    /// into the plugin.
    ///
    /// Never fails the refresh that runs it: a failure is logged and the next refresh tries
    /// again, since each candidate is found afresh.
    pub(super) fn move_copies_into_plugins(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) {
        let mut snapshot =
            match self.with_index_store(|store| store.authoritative_metadata_snapshot()) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    tracing::warn!(%error, "could not find copies to move into Kitling's plugin");
                    return;
                }
            };
        // Only a copy the Library can give back moves: checking that one copy first keeps an
        // edited copy, which stays a candidate, from costing a whole removal plan each refresh.
        // A Resource's recoverable digests are read once for all its copies.
        let mut recoverable = HashMap::<&ResourceId, Vec<String>>::new();
        let candidates = copies_to_move(
            &self.harness_environment,
            &snapshot.resources,
            &snapshot.installation_receipts,
        )
        .into_iter()
        .filter(|(resource, source)| {
            let digests = recoverable
                .entry(&resource.id)
                .or_insert_with(|| self.recoverable_digests(resource));
            self.source_copy_state(resource, source, &snapshot.projects, digests)
                == DeletionArtifactState::Clean
        })
        .map(|(resource, source)| (resource.id.clone(), resource.kind, source.clone()))
        .collect::<Vec<_>>();
        drop(recoverable);
        if candidates.is_empty() {
            return;
        }
        self.apply_inventory(&mut snapshot);
        for (resource_id, kind, source) in candidates {
            if operation.is_cancelled() {
                return;
            }
            match self.move_copy(library, operation, &resource_id, &source.id) {
                // A copy that moved out of a plugin folder Kitling wrote under a former plugin
                // name leaves that folder behind, and Claude Code would load it as a second
                // plugin; it goes once it holds nothing but empty folders and Kitling's manifest.
                Ok(true) => {
                    let moved_from = Path::new(&source.logical_path);
                    if let Some(target) = snapshot.targets.iter().find(|target| {
                        target.harness == source.harness
                            && target.scope == Scope::User
                            && moved_from.starts_with(&target.root_path)
                    }) {
                        harnesses::kitling_plugin::retire_former_folder(
                            target,
                            moved_from,
                            &target.install_root(kind),
                        );
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        %error,
                        resource_id = %resource_id,
                        "could not move a copy into Kitling's plugin; the next refresh tries again"
                    );
                }
            }
        }
    }

    /// Removes one user copy through a reviewed availability removal; `true` once it is gone.
    fn move_copy(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        resource_id: &ResourceId,
        source_id: &str,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let Some(plan) = self.native_copy_removal(resource_id, source_id)? else {
            // Edited since Kitling adopted it, or already gone: the user's file stays.
            return Ok(false);
        };
        let mutation = LibraryMutation::RemoveAvailability {
            plan: Box::new(plan),
        };
        match self.execute_mutation(library, &mutation, &operation.ledger_step())? {
            OperationResult::Completed(_) => Ok(true),
            OperationResult::Cancelled => Ok(false),
        }
    }

    /// The reviewed removal of one user copy, or `None` unless it is still exactly what Kitling
    /// adopted. A copy Kitling also delivered (its artifact holds receipts, all of this
    /// Resource's and in sync) leaves with its receipts; any other receipt sharing its files
    /// keeps it. Another harness reading the same folder (such as a compatible `skills` folder)
    /// loses the copy too and gets Kitling's own through delivery.
    pub(super) fn native_copy_removal(
        &self,
        resource_id: &ResourceId,
        source_id: &str,
    ) -> Result<Option<AvailabilityRemovalPlan>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(resource_id)?;
        let Some(head) = self.with_index_store(|store| store.resource_head(resource_id))? else {
            return Ok(None);
        };
        let delivered_in_sync = |id: &String| {
            installations.iter().any(|receipt| {
                receipt.id == *id
                    && receipt.resource_id == *resource_id
                    && receipt.status == InstallationStatus::InSync
            })
        };
        let artifact = self
            .resource_deletion_artifacts(&resource, &projects, &targets, &installations)
            .into_iter()
            .find(|artifact| artifact.source_ids.iter().any(|id| id == source_id));
        Ok(artifact
            .filter(|artifact| {
                artifact.state == DeletionArtifactState::Clean
                    && artifact.installation_ids.iter().all(delivered_in_sync)
            })
            .map(|artifact| AvailabilityRemovalPlan {
                resource_id: resource_id.clone(),
                precondition: Precondition::HeadAndBundle {
                    head: head.revision_id,
                    bundle_digest: resource.bundle_digest.clone(),
                },
                artifact,
                created_at_ms: Utc::now().timestamp_millis(),
            }))
    }
}

/// Each `(Resource, copy)` that may move on its own: the copy is in a former Kitling plugin
/// folder of a harness that installs this kind into Kitling's plugin, and the plugin's copy there
/// is in sync.
fn copies_to_move<'a>(
    environment: &HarnessEnvironment,
    resources: &'a [Resource],
    receipts: &[InstallationReceipt],
) -> Vec<(&'a Resource, &'a NativeSourceRef)> {
    resources
        .iter()
        .flat_map(|resource| {
            resource
                .sources
                .iter()
                .filter(move |source| is_movable_copy(environment, resource, source, receipts))
                .map(move |source| (resource, source))
        })
        .collect()
}

fn is_movable_copy(
    environment: &HarnessEnvironment,
    resource: &Resource,
    source: &NativeSourceRef,
    receipts: &[InstallationReceipt],
) -> bool {
    is_beside_plugin(environment, resource, source)
        && harnesses::kitling_plugin::is_in_kitling_folder(
            environment,
            source.harness,
            Path::new(&source.logical_path),
        )
        && has_in_sync_plugin_copy(environment, resource, source, receipts)
}

/// Whether `source` is a live copy in a user folder of a harness that installs `resource`'s
/// kind into Kitling's plugin, outside the plugin, that is no link the person made and in no
/// folder the harness manages itself.
fn is_beside_plugin(
    environment: &HarnessEnvironment,
    resource: &Resource,
    source: &NativeSourceRef,
) -> bool {
    let spec = harnesses::spec::spec(source.harness);
    source.scope == Scope::User
        && source.status != SourceStatus::Missing
        && spec.installs_into_plugin(Scope::User, resource.kind)
        && !spec.is_in_plugin(environment, Path::new(&source.logical_path))
        && !environment.is_harness_managed_source(source)
        // The person's own link stays where they made it.
        && !std::fs::symlink_metadata(&source.logical_path)
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// Whether the plugin's copy of `resource` beside `source` is in sync.
fn has_in_sync_plugin_copy(
    environment: &HarnessEnvironment,
    resource: &Resource,
    source: &NativeSourceRef,
    receipts: &[InstallationReceipt],
) -> bool {
    let spec = harnesses::spec::spec(source.harness);
    let in_sync_plugin_copy = |receipt: &InstallationReceipt| {
        receipt.harness == source.harness
            && receipt.scope == Scope::User
            && receipt.status == InstallationStatus::InSync
            && receipt.linked_alias.is_none()
            && spec.is_in_plugin(environment, Path::new(&receipt.artifact_root))
    };
    // A plugin copy the Library adopted as a source of this Resource is delivered in place, so
    // it has no receipt: it is in sync once its last delivery was the Resource as it is now.
    let in_sync_plugin_source = |other: &NativeSourceRef| {
        other.harness == source.harness
            && other.scope == Scope::User
            && other.status != SourceStatus::Missing
            && other.delivered_bundle_digest.as_deref() == Some(resource.bundle_digest.as_str())
            && spec.is_in_plugin(environment, Path::new(&other.logical_path))
    };
    source.scope == Scope::User
        && (receipts
            .iter()
            .filter(|receipt| receipt.resource_id == resource.id)
            .any(in_sync_plugin_copy)
            || resource.sources.iter().any(in_sync_plugin_source))
}

impl SqliteLibraryBackend {
    /// User Targets where the user keeps their own copy of `resource` beside Kitling's plugin
    /// folder: their copy wins there, so Kitling delivers nothing and the harness never loads
    /// both, until they take it over. A copy Kitling itself wrote (in a former plugin folder) and
    /// the Library can give back is not listed; it moves into the plugin instead, and so is the
    /// person's own link, which stays beside the plugin's copy.
    pub(super) fn own_copy_targets(
        &self,
        resource: &Resource,
        projects: &[domain::library::Project],
        targets: &[domain::installation::HarnessTarget],
    ) -> Vec<String> {
        let candidates = targets
            .iter()
            .filter(|target| {
                target.scope == Scope::User
                    && harnesses::spec::spec(target.harness)
                        .installs_into_plugin(Scope::User, resource.kind)
            })
            .flat_map(|target| {
                resource
                    .sources
                    .iter()
                    .filter(move |source| {
                        source.harness == target.harness
                            && source.scope == Scope::User
                            && source.status != SourceStatus::Missing
                            && !harnesses::spec::spec(target.harness).is_in_plugin(
                                &self.harness_environment,
                                Path::new(&source.logical_path),
                            )
                            && !self.harness_environment.is_harness_managed_source(source)
                            && !std::fs::symlink_metadata(&source.logical_path)
                                .is_ok_and(|metadata| metadata.file_type().is_symlink())
                    })
                    .map(move |source| (target, source))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Vec::new();
        }
        let recoverable = self.recoverable_digests(resource);
        let mut own = Vec::new();
        for (target, source) in candidates {
            let id = target.id.to_string();
            if own.contains(&id) {
                continue;
            }
            let kitlings = harnesses::kitling_plugin::is_in_kitling_folder(
                &self.harness_environment,
                source.harness,
                Path::new(&source.logical_path),
            ) || super::deletion::tracked_source_alias(source).is_some();
            let state = self.source_copy_state(resource, source, projects, &recoverable);
            if matches!(
                state,
                DeletionArtifactState::Modified | DeletionArtifactState::Blocked
            ) || (state == DeletionArtifactState::Clean && !kitlings)
            {
                own.push(id);
            }
        }
        own
    }
}
