//! Echoes: Resources adopted by mistake from Kitling's own delivered copies.
//!
//! Libraries from before discovery hid a delivered copy from every Harness reading its folder
//! hold such echoes. A source another Resource owns stays on disk and only stops being tracked.

use std::collections::HashSet;
use std::path::Path;

use domain::{
    harness::HarnessId,
    identifiers::ResourceId,
    installation::InstallationReceipt,
    library::LibrarySnapshot,
    reconciliation::receipt_holds_manifest,
    resource::{NativeSourceRef, Resource, ResourceKind, ResourceOrigin, Scope, slugify},
};
use engine::{
    applications::OperationResult, ids::LibraryId, insights::deletion::DeletionArtifactState,
    insights::deletion::ResourceDeletionPlan, mutations::LibraryMutation,
    operation::OperationContext, setup::KeptVersion,
};
use harnesses::{
    catalog::{commands_as_skills_harness, holds_delivered_command, holds_rendered_command_skill},
    inventory::HarnessEnvironment,
    kitling_plugin::is_in_kitling_folder,
};

use super::{SqliteLibraryBackend, SqliteLibraryBackendError, source_reconciliation};

/// Whether `resource` is an echo of another Resource's delivery: adopted from a harness and
/// never changed since, with its files exactly what Kitling delivered for another Resource,
/// and every source at that other Resource's delivered copy or inside Kitling's former plugin
/// folder.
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
        }) || is_in_kitling_folder(environment, Path::new(&logical))
            || is_in_kitling_folder(environment, Path::new(&source.real_path))
    })
}

/// The names Kitling's copies of the Commands in `resources` carry: each slug, and a plugin
/// item's `<plugin>-<slug>`.
fn command_slugs(resources: &[Resource]) -> HashSet<String> {
    resources
        .iter()
        .filter(|resource| resource.kind == ResourceKind::Command)
        .flat_map(|resource| {
            std::iter::once(resource.slug.to_string())
                .chain(engine::plugin_name::plugin_item_name(resource))
        })
        .collect()
}

/// Adopted items named as an earlier Kitling delivered a plugin's item (`<plugin>-<item>`, or
/// `<plugin>_<item>` in an agent's own file), each with that item. Kitling installed again finds
/// the copies its earlier Library delivered, and has no receipt for them.
fn earlier_copies(resources: &[Resource]) -> Vec<(&Resource, &Resource)> {
    let members = resources
        .iter()
        .filter_map(|member| {
            engine::plugin_name::plugin_item_name(member).map(|name| ((member.kind, name), member))
        })
        .collect::<std::collections::HashMap<_, _>>();
    if members.is_empty() {
        return Vec::new();
    }
    resources
        .iter()
        .filter(|resource| {
            resource.origin == ResourceOrigin::AdoptedFromHarness
                && resource.plugin().is_none()
                && !resource.sources.is_empty()
                && resource
                    .sources
                    .iter()
                    .all(|source| source.scope == Scope::User)
        })
        .filter_map(|resource| {
            members
                .get(&(resource.kind, resource.slug.as_str().replace('_', "-")))
                .filter(|member| member.id != resource.id)
                .map(|member| (resource, *member))
        })
        .collect()
}

/// Where a Skill that could echo a same-named Command lies: the harness that takes Commands as
/// Skills in the folder holding it (`None` when none does), and its other locations, each a folder an
/// earlier Kitling wrote the Command into as a skill (`~/.agents/skills/<slug>`), which must
/// carry Kitling's command markers on disk to count.
struct CommandEcho {
    harness: Option<HarnessId>,
    loose: Vec<std::path::PathBuf>,
}

/// Whether `resource` is a Skill adopted from Kitling's copies of a same-named Command, one of
/// `command_slugs` (without reading files from disk yet): every source at user scope, where one
/// harness takes Commands as Skills or elsewhere.
fn plugin_command_echo(
    resource: &Resource,
    command_slugs: &HashSet<String>,
    environment: &HarnessEnvironment,
) -> Option<CommandEcho> {
    if resource.origin != ResourceOrigin::AdoptedFromHarness
        || resource.kind != ResourceKind::Skill
        || resource.sources.is_empty()
        || !(command_slugs.contains(resource.slug.as_str())
            || command_slugs.contains(slugify(&resource.name).as_str()))
    {
        return None;
    }
    let mut echo = CommandEcho {
        harness: None,
        loose: Vec::new(),
    };
    for source in &resource.sources {
        if source.scope != Scope::User {
            return None;
        }
        let logical = source_reconciliation::logical_artifact_path(&source.logical_path);
        let owner = commands_as_skills_harness(environment, Path::new(&logical))
            .or_else(|| commands_as_skills_harness(environment, Path::new(&source.real_path)));
        match (owner, echo.harness) {
            (None, _) => {
                let folder = std::path::PathBuf::from(&logical);
                if !echo.loose.contains(&folder) {
                    echo.loose.push(folder);
                }
            }
            (Some(owner), None) => echo.harness = Some(owner),
            (Some(owner), Some(existing)) if existing != owner => return None,
            (Some(_), Some(_)) => {}
        }
    }
    Some(echo)
}

/// The files of the Skill folder `folder` on disk, as `(relative path, bytes)`; `None` when it
/// cannot be read whole.
fn folder_files(folder: &Path) -> Option<Vec<(String, Vec<u8>)>> {
    let bundle = harnesses::folder_import::read_folder(folder).ok()?;
    bundle.skipped.is_empty().then(|| {
        bundle
            .files
            .into_iter()
            .map(|file| (file.manifest.relative_path, file.content))
            .collect()
    })
}

fn borrowed(files: &[(String, Vec<u8>)]) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_slice()))
        .collect()
}

/// Whether the person chose in Setup to keep `resource` as an item of its own. It stays theirs,
/// also when it reads as something Kitling delivers.
fn is_kept_version(resource: &Resource, kept: &[(ResourceKind, KeptVersion)]) -> bool {
    kept.iter().any(|(kind, version)| {
        *kind == resource.kind
            && version
                .paths
                .iter()
                .any(|path| super::tracked_source(resource, path).is_some())
    })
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

    /// The same-named Commands in `resources` that `resource` could echo, hydrated.
    fn same_named_commands(&self, resource: &Resource, resources: &[Resource]) -> Vec<Resource> {
        let name_slug = slugify(&resource.name);
        resources
            .iter()
            .filter(|other| {
                other.id != resource.id
                    && other.kind == ResourceKind::Command
                    && (engine::plugin_name::answers_to(other, resource.slug.as_str())
                        || engine::plugin_name::answers_to(other, &name_slug))
            })
            .filter_map(|other| self.hydrate_entrypoint(other))
            .collect()
    }

    /// Whether `resource`'s canonical bytes, and every loose location on disk, hold what
    /// delivery writes for a same-named Command in `resources`: its rendering as a skill for
    /// `echo.harness`, and its marked rendering as a skill elsewhere.
    fn matches_plugin_command_echo(
        &self,
        resource: &Resource,
        resources: &[Resource],
        echo: &CommandEcho,
    ) -> bool {
        let Ok(echo_bundle) = storage::load_resource_files(&self.data_root, resource) else {
            return false;
        };
        let copy = echo_bundle
            .files()
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
            .collect::<Vec<_>>();
        self.same_named_commands(resource, resources)
            .iter()
            .any(|command| {
                let library_copy = echo.harness.map_or_else(
                    || holds_rendered_command_skill(command, &copy),
                    |harness| holds_delivered_command(command, harness, Scope::User, &copy),
                );
                library_copy
                    && echo.loose.iter().all(|folder| {
                        folder_files(folder).is_some_and(|files| {
                            holds_rendered_command_skill(command, &borrowed(&files))
                        })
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
        if let Some((_, member)) = earlier_copies(&snapshot.resources)
            .into_iter()
            .find(|(copy, _)| copy.id == resource.id)
            && self.holds_only_copies_of(resource, member)?
        {
            return Ok(true);
        }
        let receipt_echo = echo_shape(
            resource,
            &snapshot.installation_receipts,
            &self.harness_environment,
        );
        let command_echo = (!receipt_echo)
            .then(|| {
                plugin_command_echo(
                    resource,
                    &command_slugs(&snapshot.resources),
                    &self.harness_environment,
                )
            })
            .flatten();
        if !receipt_echo && command_echo.is_none() {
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
        Ok(command_echo.is_some_and(|echo| {
            self.matches_plugin_command_echo(resource, &snapshot.resources, &echo)
        }))
    }

    fn trash_echo_folders(
        &self,
        resource: &Resource,
        resources: &[Resource],
        echo: &CommandEcho,
    ) -> bool {
        let commands = self.same_named_commands(resource, resources);
        echo.loose.iter().all(|folder| {
            if std::fs::symlink_metadata(folder).is_err() {
                return true;
            }
            let still_marked = folder_files(folder).is_some_and(|files| {
                commands
                    .iter()
                    .any(|command| holds_rendered_command_skill(command, &borrowed(&files)))
            });
            if !still_marked {
                return false;
            }
            if self.preview {
                return true;
            }
            match self.trash.move_item(folder) {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(
                        %error,
                        resource_id = %resource.id,
                        "could not move an echoed command skill to the Trash"
                    );
                    false
                }
            }
        })
    }

    /// Stops tracking the plugin copies an earlier Library delivered ([`earlier_copies`]) as items
    /// of the person's own. The copies stay where they are: they are what delivery writes there.
    /// `known` is the Library as it is now, when the caller has it.
    pub(super) fn remove_earlier_copies(
        &mut self,
        library: &LibraryId,
        known: Option<&LibrarySnapshot>,
        operation: &OperationContext,
    ) -> Result<Vec<ResourceId>, SqliteLibraryBackendError> {
        let read;
        let snapshot = if let Some(known) = known {
            known
        } else {
            read = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
            &read
        };
        let mut removed = Vec::new();
        let kept = self.with_index_store(|store| store.kept_versions())?;
        for (resource, member) in earlier_copies(&snapshot.resources) {
            if is_kept_version(resource, &kept) || !self.holds_only_copies_of(resource, member)? {
                continue;
            }
            let Some(plan) = self.echo_deletion_plan(resource, true)? else {
                continue;
            };
            match self.remove_echo(library, resource, plan, operation) {
                Some(true) => removed.push(resource.id.clone()),
                Some(false) => {}
                None => return Ok(removed),
            }
        }
        Ok(removed)
    }

    /// `known` is the Library as it is now, when the caller has it.
    pub(super) fn remove_delivery_echoes(
        &mut self,
        library: &LibraryId,
        known: Option<&LibrarySnapshot>,
        operation: &OperationContext,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let read;
        let snapshot = if let Some(known) = known {
            known
        } else {
            read = self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
            &read
        };
        let mut removed = !self
            .remove_earlier_copies(library, Some(snapshot), operation)?
            .is_empty();
        let kept = self.with_index_store(|store| store.kept_versions())?;
        let command_slugs = command_slugs(&snapshot.resources);
        let candidates = snapshot
            .resources
            .iter()
            .filter(|resource| !is_kept_version(resource, &kept))
            .filter_map(|resource| {
                if echo_shape(
                    resource,
                    &snapshot.installation_receipts,
                    &self.harness_environment,
                ) {
                    Some((resource, None))
                } else {
                    plugin_command_echo(resource, &command_slugs, &self.harness_environment)
                        .map(|echo| (resource, Some(echo)))
                }
            })
            .collect::<Vec<_>>();
        for (resource, command_echo) in candidates {
            let digests =
                self.with_index_store(|store| store.recoverable_bundle_digests(&resource.id))?;
            let confirmed = match &command_echo {
                None => is_delivery_echo(
                    resource,
                    &snapshot.installation_receipts,
                    &self.harness_environment,
                    &digests,
                ),
                Some(echo) => {
                    digests
                        .iter()
                        .all(|digest| digest == resource.bundle_digest.as_str())
                        && self.matches_plugin_command_echo(resource, &snapshot.resources, echo)
                }
            };
            if !confirmed {
                continue;
            }
            // An earlier Kitling's marked copies outside that harness's folder go to the Trash, each
            // checked again right before it moves; one that fails to move keeps the echo.
            if let Some(echo) = &command_echo {
                for source in &resource.sources {
                    if echo
                        .loose
                        .contains(&crate::artifact_path(&source.logical_path).into())
                    {
                        self.record_before_removal(source, &snapshot.installation_receipts)?;
                    }
                }
                if !self.trash_echo_folders(resource, &snapshot.resources, echo) {
                    continue;
                }
            }
            let keep_sources = other_resource_owns_source(resource, snapshot);
            let Some(plan) = self.echo_deletion_plan(resource, keep_sources)? else {
                continue;
            };
            if !keep_sources {
                for source in &resource.sources {
                    self.record_before_removal(source, &snapshot.installation_receipts)?;
                }
            }
            match self.remove_echo(library, resource, plan, operation) {
                Some(true) => removed = true,
                Some(false) => {}
                None => return Ok(removed),
            }
        }
        Ok(removed)
    }

    /// Whether the echo `resource` left; `None` once the operation is cancelled.
    fn remove_echo(
        &mut self,
        library: &LibraryId,
        resource: &Resource,
        plan: ResourceDeletionPlan,
        operation: &OperationContext,
    ) -> Option<bool> {
        let plan = if self.preview {
            self.library_only_deletion(resource, operation)
        } else {
            Ok(Some(plan))
        };
        let deleted = match plan {
            Ok(Some(plan)) => self.execute_mutation(
                library,
                &LibraryMutation::DeleteResource {
                    plan: Box::new(plan),
                },
                &operation.ledger_step(),
            ),
            Ok(None) => return Some(false),
            Err(error) => Err(error),
        };
        match deleted {
            Ok(OperationResult::Completed(_)) => {
                tracing::info!(
                    resource_id = %resource.id,
                    slug = %resource.slug,
                    "removed a Resource adopted from Kitling's own delivered copy"
                );
                Some(true)
            }
            Ok(OperationResult::Cancelled) => None,
            Err(error) => {
                tracing::warn!(
                    resource_id = %resource.id,
                    error = %error,
                    "could not remove a Resource adopted from Kitling's own delivered copy"
                );
                Some(false)
            }
        }
    }

    /// What a preview deletes of the echo `resource`: only what its copy of the Library has of it,
    /// so the Library ends as Setup would leave it and no copy on disk is touched.
    fn library_only_deletion(
        &self,
        resource: &Resource,
        operation: &OperationContext,
    ) -> Result<Option<ResourceDeletionPlan>, SqliteLibraryBackendError> {
        self.with_authoritative_index_store(|store| {
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let receipts = snapshot.installation_receipts.len();
            snapshot
                .installation_receipts
                .retain(|receipt| receipt.resource_id != resource.id);
            if snapshot.installation_receipts.len() != receipts {
                store.publish_authoritative_receipts(
                    &snapshot,
                    &format!("preview-echo-{}-{}", resource.id, operation.ledger_id()),
                )?;
            }
            Ok(())
        })?;
        self.echo_deletion_plan(resource, true)
    }

    /// Whether every copy of `resource` on disk is, byte for byte, what delivery writes there for
    /// the plugin item `member`, and nobody changed `resource` since it was adopted.
    fn holds_only_copies_of(
        &self,
        resource: &Resource,
        member: &Resource,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let digests =
            self.with_index_store(|store| store.recoverable_bundle_digests(&resource.id))?;
        if !digests
            .iter()
            .all(|digest| digest == resource.bundle_digest.as_str())
        {
            return Ok(false);
        }
        let Some(member) = self.hydrate_entrypoint(member) else {
            return Ok(false);
        };
        let Ok(bundle) = storage::load_resource_files(&self.data_root, &member) else {
            return Ok(false);
        };
        Ok(resource
            .sources
            .iter()
            .all(|source| crate::deletion::holds_rendered_copy(&member, &bundle, source)))
    }

    /// With `keep_sources`, another Resource owns the source path, so only the echo's own
    /// delivered copies go. Otherwise the orphaned plugin-folder copy goes too, provided nothing
    /// the user edited is among the artifacts.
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
