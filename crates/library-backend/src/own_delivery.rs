//! Echoes: Resources adopted by mistake from Kitling's own delivered copies.
//!
//! Before discovery hid a delivered copy from every Harness that reads its folder (Cursor, Pi
//! and `DeepSeek` read Codex's `~/.agents/skills`), such a copy could be adopted back as a new
//! Resource (`agent-browser-2`), which was then delivered again. A strict pass after each
//! observation removes those echoes with their own deliveries. A source another Resource owns
//! (its delivered copy) stays on disk and only stops being tracked; an orphaned copy in
//! Kitling's plugin folder is deleted too, when every artifact is clean or missing.

use std::collections::HashSet;
use std::path::Path;

use domain::{
    harness::HarnessId,
    installation::InstallationReceipt,
    library::LibrarySnapshot,
    reconciliation::receipt_holds_manifest,
    resource::{NativeSourceRef, Resource, ResourceKind, ResourceOrigin, Scope, slugify},
};
use engine::{
    applications::OperationResult, ids::LibraryId, insights::deletion::DeletionArtifactState,
    insights::deletion::ResourceDeletionPlan, mutations::LibraryMutation,
    operation::OperationContext,
};
use harnesses::{
    catalog::holds_delivered_command, inventory::HarnessEnvironment,
    kitling_plugin::is_in_kitling_folder, spec::registry::HarnessRegistry,
};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, source_reconciliation};

/// Whether `resource` is an echo of another Resource's delivery: adopted from a harness and
/// never changed since, with its files exactly what Kitling delivered for another Resource,
/// and every source at that other Resource's delivered copy or inside Kitling's plugin folder.
/// `recoverable_digests` are the bundle digests of its revisions.
pub(crate) fn is_delivery_echo(
    resource: &Resource,
    receipts: &[InstallationReceipt],
    environment: &HarnessEnvironment,
    recoverable_digests: &[String],
) -> bool {
    resource.origin == ResourceOrigin::AdoptedFromHarness
        && !resource.sources.is_empty()
        && recoverable_digests
            .iter()
            .all(|digest| digest == resource.bundle_digest.as_str())
        && echo_shape(resource, receipts, environment)
}

fn echo_shape(
    resource: &Resource,
    receipts: &[InstallationReceipt],
    environment: &HarnessEnvironment,
) -> bool {
    if resource.origin != ResourceOrigin::AdoptedFromHarness || resource.sources.is_empty() {
        return false;
    }
    let delivered = receipts
        .iter()
        .filter(|receipt| {
            receipt.resource_id != resource.id && receipt_holds_manifest(receipt, &resource.files)
        })
        .collect::<Vec<_>>();
    if delivered.is_empty() {
        return false;
    }
    resource.sources.iter().all(|source| {
        let logical = source_reconciliation::logical_artifact_path(&source.logical_path);
        delivered.iter().any(|receipt| {
            source_reconciliation::logical_artifact_path(&receipt.artifact_root) == logical
        }) || in_kitling_plugin(environment, Path::new(&logical))
            || in_kitling_plugin(environment, Path::new(&source.real_path))
    })
}

fn in_kitling_plugin(environment: &HarnessEnvironment, path: &Path) -> bool {
    plugin_folder_harness(environment, path).is_some()
}

fn plugin_folder_harness(environment: &HarnessEnvironment, path: &Path) -> Option<HarnessId> {
    HarnessRegistry::current().specs().find_map(|spec| {
        let harness = HarnessId::parse(&spec.id).ok()?;
        (spec.is_in_plugin(environment, path) || is_in_kitling_folder(environment, harness, path))
            .then_some(harness)
    })
}

/// The slugs of every Command in `resources`, which a plugin-folder Skill echo is named after.
fn command_slugs(resources: &[Resource]) -> HashSet<&str> {
    resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::Command)
        .map(|resource| resource.slug.as_str())
        .collect()
}

/// Whether `resource` is a Skill adopted solely from Kitling's plugin folder that could be an
/// echo of a same-named Command, one of `command_slugs` (without reading files from disk yet).
fn plugin_command_echo_harness(
    resource: &Resource,
    command_slugs: &HashSet<&str>,
    environment: &HarnessEnvironment,
) -> Option<HarnessId> {
    if resource.origin != ResourceOrigin::AdoptedFromHarness
        || resource.kind != ResourceKind::Skill
        || resource.sources.is_empty()
        || !(command_slugs.contains(resource.slug.as_str())
            || command_slugs.contains(slugify(&resource.name).as_str()))
    {
        return None;
    }
    let mut harness = None;
    for source in &resource.sources {
        if source.scope != Scope::User {
            return None;
        }
        let logical = source_reconciliation::logical_artifact_path(&source.logical_path);
        let owner = plugin_folder_harness(environment, Path::new(&logical))
            .or_else(|| plugin_folder_harness(environment, Path::new(&source.real_path)))?;
        match harness {
            None => harness = Some(owner),
            Some(existing) if existing != owner => return None,
            Some(_) => {}
        }
    }
    harness
}

fn source_paths(source: &NativeSourceRef) -> [String; 2] {
    [
        source_reconciliation::logical_artifact_path(&source.logical_path),
        source.real_path.clone(),
    ]
}

fn other_resource_owns_source(echo: &Resource, snapshot: &LibrarySnapshot) -> bool {
    let echo_paths: HashSet<String> = echo.sources.iter().flat_map(source_paths).collect();
    let owned_by_receipt = snapshot
        .installation_receipts
        .iter()
        .filter(|receipt| receipt.resource_id != echo.id)
        .any(|receipt| {
            let logical = source_reconciliation::logical_artifact_path(&receipt.artifact_root);
            echo_paths.contains(&logical)
                || echo_paths.contains(&receipt.artifact_root)
                || std::fs::canonicalize(&receipt.artifact_root)
                    .is_ok_and(|real| echo_paths.contains(real.to_string_lossy().as_ref()))
        });
    if owned_by_receipt {
        return true;
    }
    snapshot
        .resources
        .iter()
        .filter(|other| other.id != echo.id)
        .flat_map(|other| &other.sources)
        .any(|source| {
            source_paths(source)
                .iter()
                .any(|path| echo_paths.contains(path))
        })
}

impl SqliteLibraryBackend {
    fn hydrate_entrypoint(&self, resource: &Resource) -> Option<Resource> {
        let bundle = storage::load_resource_files(&self.data_root, resource).ok()?;
        let entrypoint = bundle
            .files()
            .iter()
            .find(|file| file.relative_path == resource.entrypoint_path)?;
        let content = std::str::from_utf8(&entrypoint.content).ok()?.to_owned();
        let mut hydrated = resource.clone();
        hydrated.hydrate_entrypoint_content(content).ok()?;
        Some(hydrated)
    }

    /// Whether `resource` is a Skill adopted solely from Kitling's plugin folder whose canonical
    /// bytes hold what delivery writes for an existing same-named Command in `resources`.
    fn matches_plugin_command_echo(
        &self,
        resource: &Resource,
        resources: &[Resource],
        harness: HarnessId,
    ) -> bool {
        let Ok(echo_bundle) = storage::load_resource_files(&self.data_root, resource) else {
            return false;
        };
        let copy = echo_bundle
            .files()
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
            .collect::<Vec<_>>();
        let name_slug = slugify(&resource.name);
        resources.iter().any(|other| {
            other.id != resource.id
                && other.kind == ResourceKind::Command
                && (other.slug == resource.slug || other.slug == name_slug)
                && self.hydrate_entrypoint(other).is_some_and(|command| {
                    holds_delivered_command(&command, harness, Scope::User, &copy)
                })
        })
    }

    pub(super) fn is_own_delivery_echo(
        &self,
        resource: &Resource,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let snapshot = self.with_authoritative_index_store_locked(|store| {
            store.authoritative_metadata_snapshot()
        })?;
        let receipt_echo = echo_shape(
            resource,
            &snapshot.installation_receipts,
            &self.harness_environment,
        );
        let command_harness = (!receipt_echo)
            .then(|| {
                plugin_command_echo_harness(
                    resource,
                    &command_slugs(&snapshot.resources),
                    &self.harness_environment,
                )
            })
            .flatten();
        if !receipt_echo && command_harness.is_none() {
            return Ok(false);
        }
        let digests = self.with_authoritative_index_store_locked(|store| {
            store.recoverable_bundle_digests(&resource.id)
        })?;
        if !digests
            .iter()
            .all(|digest| digest == resource.bundle_digest.as_str())
        {
            return Ok(false);
        }
        if receipt_echo {
            return Ok(is_delivery_echo(
                resource,
                &snapshot.installation_receipts,
                &self.harness_environment,
                &digests,
            ));
        }
        Ok(command_harness.is_some_and(|harness| {
            self.matches_plugin_command_echo(resource, &snapshot.resources, harness)
        }))
    }

    pub(super) fn remove_delivery_echoes(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let snapshot = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        let mut removed = false;
        let command_slugs = command_slugs(&snapshot.resources);
        let candidates = snapshot
            .resources
            .iter()
            .filter_map(|resource| {
                if echo_shape(
                    resource,
                    &snapshot.installation_receipts,
                    &self.harness_environment,
                ) {
                    Some((resource, None))
                } else {
                    plugin_command_echo_harness(resource, &command_slugs, &self.harness_environment)
                        .map(|harness| (resource, Some(harness)))
                }
            })
            .collect::<Vec<_>>();
        for (resource, command_harness) in candidates {
            let digests =
                self.with_index_store(|store| store.recoverable_bundle_digests(&resource.id))?;
            let confirmed = match command_harness {
                None => is_delivery_echo(
                    resource,
                    &snapshot.installation_receipts,
                    &self.harness_environment,
                    &digests,
                ),
                Some(harness) => {
                    digests
                        .iter()
                        .all(|digest| digest == resource.bundle_digest.as_str())
                        && self.matches_plugin_command_echo(resource, &snapshot.resources, harness)
                }
            };
            if !confirmed {
                continue;
            }
            let keep_sources = other_resource_owns_source(resource, &snapshot);
            let Some(plan) = self.echo_deletion_plan(resource, keep_sources)? else {
                continue;
            };
            let deletion = LibraryMutation::DeleteResource {
                plan: Box::new(plan),
            };
            match self.execute_mutation(library, &deletion, &operation.ledger_step()) {
                Ok(OperationResult::Completed(_)) => {
                    tracing::info!(
                        resource_id = %resource.id,
                        slug = %resource.slug,
                        "removed a Resource adopted from Kitling's own delivered copy"
                    );
                    removed = true;
                }
                Ok(OperationResult::Cancelled) => return Ok(removed),
                Err(error) => tracing::warn!(
                    resource_id = %resource.id,
                    error = %error,
                    "could not remove a Resource adopted from Kitling's own delivered copy"
                ),
            }
        }
        Ok(removed)
    }

    /// The deletion of an echo. When another Resource owns its source path (`keep_sources`),
    /// only the echo's own delivered copies are removed and its sources stay on disk; otherwise
    /// the orphaned copy in Kitling's plugin folder is removed too, provided every artifact is
    /// clean or missing (nothing the user edited).
    fn echo_deletion_plan(
        &self,
        resource: &Resource,
        keep_sources: bool,
    ) -> Result<Option<ResourceDeletionPlan>, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(&resource.id)?;
        let Some(head) = self.with_index_store(|store| store.resource_head(&resource.id))? else {
            return Ok(None);
        };
        let mut plan = self.resource_deletion_plan(
            &resource,
            head.revision_id,
            &projects,
            &targets,
            &installations,
        );
        if keep_sources {
            if plan.artifacts.iter().any(|artifact| {
                !artifact.source_ids.is_empty() && !artifact.installation_ids.is_empty()
            }) {
                return Ok(None);
            }
            plan.artifacts
                .retain(|artifact| artifact.source_ids.is_empty());
        } else if !plan.is_executable() {
            return Ok(None);
        }
        let removable = plan
            .artifacts
            .iter()
            .chain(&plan.linked_aliases)
            .all(|artifact| {
                matches!(
                    artifact.state,
                    DeletionArtifactState::Clean | DeletionArtifactState::Missing
                )
            });
        Ok(removable.then_some(plan))
    }
}
