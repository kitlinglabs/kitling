//! The person's own folders and files that serve a harness in place of a copy of Kitling's.

use std::path::{Path, PathBuf};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::installation::{HarnessTarget, InstallationStatus};
use domain::lineage::Precondition;
use domain::resource::{NativeSourceRef, Resource, ResourceKind, Scope, SourceStatus};
use engine::insights::deletion::{AvailabilityRemovalPlan, DeletionArtifactState};

impl SqliteLibraryBackend {
    /// User Targets whose harness loads the person's own folder of `resource` from somewhere
    /// Kitling would not deliver it ([`Self::is_own_folder`]): their folder wins there, so the
    /// harness never loads both.
    pub(super) fn own_copy_targets(
        &self,
        resource: &Resource,
        projects: &[domain::library::Project],
        targets: &[HarnessTarget],
    ) -> Vec<String> {
        if resource.kind == ResourceKind::Instruction {
            return Vec::new();
        }
        let folders = resource
            .sources
            .iter()
            .filter(|source| {
                source.scope == Scope::User
                    && source.status != SourceStatus::Missing
                    && !harnesses::kitling_plugin::is_in_kitling_folder(
                        &self.harness_environment,
                        Path::new(&source.logical_path),
                    )
                    && !self.harness_environment.is_harness_managed_source(source)
                    // The person's own link stays where they made it.
                    && !std::fs::symlink_metadata(&source.logical_path)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink())
            })
            .map(|source| {
                let path = PathBuf::from(super::source_reconciliation::logical_artifact_path(
                    &source.logical_path,
                ));
                (source, path)
            })
            .filter(|(source, path)| self.is_own_folder(resource, source, path, targets))
            .collect::<Vec<_>>();
        if folders.is_empty() {
            return Vec::new();
        }
        let recoverable = self.recoverable_digests(resource);
        let mut own = Vec::<String>::new();
        for (source, path) in folders {
            let kitlings = super::deletion::tracked_source_alias(source).is_some();
            let state = self.source_copy_state(resource, source, projects, &recoverable);
            if !(matches!(
                state,
                DeletionArtifactState::Modified | DeletionArtifactState::Blocked
            ) || (state == DeletionArtifactState::Clean && !kitlings))
            {
                continue;
            }
            // Its own harness found it there; others may read that folder too.
            let own_harness = targets
                .iter()
                .filter(|target| target.harness == source.harness && target.scope == Scope::User)
                .map(|target| target.id.to_string());
            for id in own_harness.chain(targets_reading(
                &self.harness_environment,
                targets,
                resource.kind,
                &path,
            )) {
                if !own.contains(&id) {
                    own.push(id);
                }
            }
        }
        own.sort();
        own
    }

    /// Whether the folder or file at `path`, a source of `resource`, is one its harness loads
    /// from somewhere else than Kitling would deliver it: under another name, or in a folder the
    /// harness only reads (Cursor and `~/.claude/skills`). A folder several harnesses share, named
    /// as delivered, is kept up to date where it is instead.
    fn is_own_folder(
        &self,
        resource: &Resource,
        source: &NativeSourceRef,
        path: &Path,
        targets: &[HarnessTarget],
    ) -> bool {
        let mut taking = targets
            .iter()
            .filter(|target| target.harness == source.harness && target.scope == Scope::User)
            .filter_map(|target| {
                harnesses::catalog::delivery_path(resource, target).map(|path| (target, path))
            })
            .peekable();
        if taking.peek().is_none() {
            return false;
        }
        !taking.any(|(target, delivery)| {
            super::taken_instruction::same_path(&delivery, path)
                || (delivery.file_name() == path.file_name()
                    && self
                        .harness_target_gateway
                        .in_place_folder(resource, target)
                        .is_some())
        })
    }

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

/// The user Targets among `targets` whose harness reads `kind` items from the folder holding
/// `path`.
fn targets_reading(
    environment: &harnesses::inventory::HarnessEnvironment,
    targets: &[HarnessTarget],
    kind: ResourceKind,
    path: &Path,
) -> Vec<String> {
    let Some(parent) = path.parent() else {
        return Vec::new();
    };
    targets
        .iter()
        .filter(|target| target.scope == Scope::User)
        .filter(|target| {
            harnesses::inventory::target_discovery_roots(environment, target, kind)
                .iter()
                .any(|root| root == parent)
        })
        .map(|target| target.id.to_string())
        .collect()
}
