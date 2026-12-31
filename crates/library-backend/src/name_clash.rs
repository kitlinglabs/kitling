//! What keeps an item from being delivered under its name: the person's own folder or file there,
//! or another item that answers to the name in the same harness. Kitling writes over neither on
//! its own; the one Target waits, and the detail says why and offers a way on. An edit to
//! Kitling's own copy that is not saved yet waits the same way, until observation takes it in.

use std::path::{Path, PathBuf};

use domain::installation::{HarnessTarget, InstallationReceipt, InstallationStatus};
use domain::resource::{NativeSourceRef, Resource, ResourceKind, SourceStatus};
use engine::read_models::OtherResource;
use engine::target_application::{DeliveryHold, TargetApplicationError, TargetInstallPlan};
use harnesses::error::HarnessError;
use storage::{LibraryError, library_store::LibraryStore};

use super::copy_files::same_path;
use super::source_reconciliation::delivered_copy_status;
use super::taken_instruction::changed_copy;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

impl SqliteLibraryBackend {
    /// Why `plan` for `resource` waits: what already has its name there.
    pub(super) fn delivery_hold(
        &self,
        resource: &Resource,
        plan: &TargetInstallPlan,
        targets: Option<&[HarnessTarget]>,
    ) -> Result<Option<DeliveryHold>, SqliteLibraryBackendError> {
        let changes_bytes = plan
            .plan
            .changes
            .iter()
            .any(|change| change.before_digest != change.after_digest);
        if !changes_bytes {
            // The same bytes, but another item's own folder: a receipt would make it Kitling's.
            return Ok((!plan.plan.changes.is_empty()
                && resource.kind != ResourceKind::Instruction
                && self.is_anothers_source(resource, &plan.plan.changes)?)
            .then_some(DeliveryHold::OtherResource));
        }
        let snapshot = self.plan_snapshot(&resource.id, targets)?;
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.id == plan.target.id);
        if target.is_some_and(|target| {
            self.has_unsaved_edit(resource, target, &snapshot.installation_receipts)
        }) {
            return Ok(Some(DeliveryHold::UnsavedEdit));
        }
        if (plan.replaces_unverified_files()
            || plan.instruction_file_taken(resource.kind).is_some())
            && self.has_other_holder(&resource.id, &plan.target.id, &plan.plan.changes)
        {
            return Ok(Some(DeliveryHold::OtherResource));
        }
        if plan.instruction_file_taken(resource.kind).is_some() {
            return Ok(Some(DeliveryHold::PersonsCopy));
        }
        let Some(target) = target else {
            return Ok(None);
        };
        if self.other_kind_holder(resource, target).is_some() {
            return Ok(Some(DeliveryHold::OtherResource));
        }
        Ok(self
            .persons_copy_in_the_way(resource, target, &snapshot.installation_receipts)
            .map(|_| DeliveryHold::PersonsCopy))
    }

    /// Whether `changes` write into a folder or file another item was adopted from, and
    /// `resource` was not.
    fn is_anothers_source(
        &self,
        resource: &Resource,
        changes: &[domain::installation::FileChange],
    ) -> Result<bool, SqliteLibraryBackendError> {
        let holds = |other: &Resource| {
            other.sources.iter().any(|source| {
                source.status != SourceStatus::Missing
                    && [&source.logical_path, &source.real_path]
                        .into_iter()
                        .any(|root| {
                            changes
                                .iter()
                                .any(|change| Path::new(&change.path).starts_with(root))
                        })
            })
        };
        if holds(resource) {
            return Ok(false);
        }
        let snapshot =
            self.with_projection_index_store(LibraryStore::authoritative_metadata_snapshot)?;
        Ok(snapshot
            .resources
            .iter()
            .any(|other| other.id != resource.id && holds(other)))
    }

    /// Whether the copy delivered to `target` differs from its receipt, whatever status the
    /// receipt has stored: an edit stays unrecorded until it settles.
    fn has_unsaved_edit(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        receipts: &[InstallationReceipt],
    ) -> bool {
        receipts
            .iter()
            .filter(|receipt| {
                receipt.resource_id == resource.id
                    && receipt.target_id == target.id
                    && receipt.linked_alias.is_none()
            })
            .any(|receipt| {
                delivered_copy_status(&self.harness_target_gateway, resource, target, receipt)
                    == Some(InstallationStatus::Modified)
            })
    }

    /// A plan refused because a tracked copy changed is refused as [`HarnessError::NameTaken`]
    /// when Kitling never delivered into that copy: it is the person's, not an edit to sync.
    pub(super) fn planning_error(
        &self,
        request: &engine::applications::TargetInstallPlanInput,
        error: TargetApplicationError,
    ) -> SqliteLibraryBackendError {
        let error = SqliteLibraryBackendError::Target(error);
        if changed_copy(&error).is_none() {
            return error;
        }
        let taken = self
            .current_resource(&request.resource_id)
            .and_then(|resource| {
                let snapshot = self.plan_snapshot(&resource.id, request.targets.as_deref())?;
                Ok(snapshot
                    .targets
                    .iter()
                    .find(|target| target.id == request.target_id.as_str())
                    .and_then(|target| {
                        self.persons_copy_in_the_way(
                            &resource,
                            target,
                            &snapshot.installation_receipts,
                        )
                    }))
            })
            .ok()
            .flatten();
        taken.map_or(error, |path| {
            SqliteLibraryBackendError::Target(TargetApplicationError::HarnessAdapter(Box::new(
                HarnessError::NameTaken(path),
            )))
        })
    }

    /// Where delivery to `target` keeps or writes its copy of `resource`.
    fn delivery_location(&self, resource: &Resource, target: &HarnessTarget) -> Option<PathBuf> {
        self.harness_target_gateway
            .in_place_folder(resource, target)
            .or_else(|| harnesses::catalog::delivery_path(resource, target))
    }

    /// The folder or file of the person's own that delivery of `resource` to `target` would
    /// change: no receipt covers it, Kitling never delivered into it, and it holds something
    /// other than a version of `resource` or what Kitling writes for one.
    pub(super) fn persons_copy_in_the_way(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        receipts: &[InstallationReceipt],
    ) -> Option<PathBuf> {
        if resource.kind == ResourceKind::Instruction {
            return None;
        }
        let path = self.delivery_location(resource, target)?;
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        if metadata.file_type().is_symlink()
            || holds_kitlings_copy(resource, receipts, &path)
            // One that can't be read is a problem delivery itself reports.
            || self.holds_a_version(resource, &path).unwrap_or(true)
            || self.holds_a_rendering(resource, target, &path)
        {
            return None;
        }
        Some(path)
    }

    /// The folder or file where `resource` goes at `target` when neither Kitling nor `resource`'s
    /// own sources account for it, whatever it holds.
    pub(super) fn unclaimed_copy(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        receipts: &[InstallationReceipt],
    ) -> Option<PathBuf> {
        let path = self.delivery_location(resource, target)?;
        let metadata = std::fs::symlink_metadata(&path).ok()?;
        let is_source = || {
            resource.sources.iter().any(|source| {
                source.status != SourceStatus::Missing
                    && [&source.logical_path, &source.real_path]
                        .into_iter()
                        .any(|known| same_path(Path::new(known), &path))
            })
        };
        (!metadata.file_type().is_symlink()
            && !holds_kitlings_copy(resource, receipts, &path)
            && !is_source())
        .then_some(path)
    }

    /// The person's own copy that `target`'s harness loads from a folder Kitling doesn't deliver
    /// into (`~/.codex/skills`), when it holds something other than a version of the Resource.
    /// Nothing is written over it, so the harness keeps loading it.
    pub(super) fn own_copy_that_differs(
        &self,
        detail: &engine::read_models::ResourceDetail,
        target: &HarnessTarget,
    ) -> Option<PathBuf> {
        if !detail
            .own_copy_targets
            .iter()
            .any(|own| own.as_str() == target.id.as_str())
        {
            return None;
        }
        let source = self.copy_source(&detail.resource, target)?;
        let path = PathBuf::from(super::source_reconciliation::logical_artifact_path(
            &source.logical_path,
        ));
        (self.holds_a_version(&detail.resource, &path) == Some(false)
            && !self.holds_a_rendering(&detail.resource, target, &path))
        .then_some(path)
    }

    /// Whether the copy at `path` is what Kitling writes for `resource`'s current version at
    /// `target`, now or with the heading it once added above a Skill's own.
    pub(super) fn holds_a_rendering(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        path: &Path,
    ) -> bool {
        copy_manifest(resource, path)
            .is_some_and(|copy| self.is_a_rendering(resource, target, &copy))
    }

    /// [`Self::holds_a_rendering`] for the files of a copy already read, as [`copy_manifest`]
    /// names them.
    pub(super) fn is_a_rendering(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        copy: &[domain::resource::ResourceFile],
    ) -> bool {
        let Ok(Some(delivery)) = self.with_index_store(|store| {
            store.delivery_resource_with_files(&crate::RULES, resource.id.as_str())
        }) else {
            return false;
        };
        let Ok(rendered) = harnesses::catalog::render(&delivery.resource, &delivery.bundle, target)
        else {
            return false;
        };
        let holds = |artifact: &harnesses::catalog::TargetArtifact| {
            copy.len() == artifact.files.len()
                && copy.iter().all(|file| {
                    artifact.files.iter().any(|written| {
                        // A single file's name is the Library's in `copy`.
                        (!artifact.directory || written.target_relative_path == file.relative_path)
                            && written.executable == file.executable
                            && harnesses::fingerprint::sha256(&written.content) == file.digest
                    })
                })
        };
        holds(&rendered)
            || harnesses::catalog::with_former_heading(&delivery.resource, &rendered)
                .is_some_and(|former| holds(&former))
    }

    /// Whether the copy at `path` holds exactly a version of `resource` the Library has; `None`
    /// when it can't be read.
    fn holds_a_version(&self, resource: &Resource, path: &Path) -> Option<bool> {
        let manifest = copy_manifest(resource, path)?;
        // The Library may have taken the folder in with its leftovers.
        let without_leftovers = resource
            .files
            .iter()
            .filter(|file| !crate::edit_review::is_noise(&file.relative_path))
            .cloned()
            .collect::<Vec<_>>();
        Some(
            domain::identifiers::BundleDigest::of_manifest(&without_leftovers)
                .matches_manifest(&manifest)
                || self
                    .recoverable_digests(resource)
                    .iter()
                    .any(|digest| domain::bundle_digest::bundle_digest_matches(digest, &manifest)),
        )
    }

    /// The Skill of `resource`'s name, for a Command (or the Command, for a Skill), that `target`'s
    /// harness already has where it runs both alike (Claude Code's `/deploy`). The one it has
    /// keeps the name: `None` once `resource` is there itself.
    pub(super) fn other_kind_holder(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
    ) -> Option<(String, OtherResource)> {
        let other_kind = match resource.kind {
            ResourceKind::Skill => ResourceKind::Command,
            ResourceKind::Command => ResourceKind::Skill,
            ResourceKind::Agent | ResourceKind::Instruction => return None,
        };
        if !harnesses::spec::spec(target.harness).runs_commands_as_skills(target.scope) {
            return None;
        }
        let name = harnesses::delivered_name::delivered_name(resource, target);
        self.with_projection_index_store(|store| {
            if copy_at_target(store, resource, target)?.is_some() {
                return Ok(None);
            }
            for other in store
                .resources_with_slugs(other_kind, engine::plugin_name::slugs_delivered_as(&name))?
            {
                if harnesses::delivered_name::delivered_name(&other, target) != name {
                    continue;
                }
                if let Some(path) = copy_at_target(store, &other, target)? {
                    return Ok(Some((
                        path,
                        OtherResource {
                            resource_id: other.id.clone(),
                            name: other.name.clone(),
                            kind: other.kind,
                        },
                    )));
                }
            }
            Ok(None)
        })
        .ok()
        .flatten()
    }
}

/// The files of the copy at `path` without leftovers, a single file under the name the Library
/// gives it. `None` when it can't be read.
pub(super) fn copy_manifest(
    resource: &Resource,
    path: &Path,
) -> Option<Vec<domain::resource::ResourceFile>> {
    let files = harnesses::folder_import::read_copy(path).ok()?;
    Some(manifest_of(
        resource,
        files.into_iter().map(|file| file.manifest),
        path.is_file(),
    ))
}

pub(super) fn manifest_of(
    resource: &Resource,
    files: impl Iterator<Item = domain::resource::ResourceFile>,
    single_file: bool,
) -> Vec<domain::resource::ResourceFile> {
    files
        .filter(|file| !crate::edit_review::is_noise(&file.relative_path))
        .map(|mut file| {
            if single_file {
                file.relative_path.clone_from(&resource.entrypoint_path);
            }
            file
        })
        .collect()
}

/// The copy of `resource` that `target`'s harness has: delivered there, or adopted from there.
fn copy_at_target(
    store: &LibraryStore,
    resource: &Resource,
    target: &HarnessTarget,
) -> Result<Option<String>, LibraryError> {
    let delivered = store
        .installations_for_resource(&resource.id)?
        .into_iter()
        .find(|receipt| receipt.target_id == target.id)
        .map(|receipt| receipt.artifact_root);
    Ok(delivered.or_else(|| {
        resource
            .sources
            .iter()
            .find(|source| source_is_at(source, target))
            .map(|source| source.logical_path.clone())
    }))
}

fn source_is_at(source: &NativeSourceRef, target: &HarnessTarget) -> bool {
    source.harness == target.harness
        && source.scope == target.scope
        && source.project_id == target.project_id
        && source.status != SourceStatus::Missing
}

/// Whether Kitling has delivered `resource` into the copy at `path`: a receipt covers it, or it is
/// a folder of the person's own that delivery already brought up to date.
pub(super) fn holds_kitlings_copy(
    resource: &Resource,
    receipts: &[InstallationReceipt],
    path: &Path,
) -> bool {
    receipts.iter().any(|receipt| {
        receipt.resource_id == resource.id && same_path(Path::new(&receipt.artifact_root), path)
    }) || resource.sources.iter().any(|source| {
        source.delivered_bundle_digest.is_some()
            && source.status != SourceStatus::Missing
            && (same_path(Path::new(&source.logical_path), path)
                || same_path(Path::new(&source.real_path), path))
    })
}
