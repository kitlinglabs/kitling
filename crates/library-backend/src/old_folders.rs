//! Folders from before Kitling. Finishing Setup moves each user-scope folder a Resource was
//! adopted from whose name differs from the name Kitling now delivers it under, or that sits
//! beside the plugin its harness takes Kitling's copy from (Claude Code), to the Trash, so
//! harnesses load the Resource once, from Kitling's copy. Links in harness skill folders that
//! pointed at them, and links there already broken, go too. What moved is recorded, so the
//! Ready screen can show it in the Trash.
//!
//! Finder's Put Back is the way back. A folder put back is the person's again, like any folder
//! they make: the next scan adopts it (never as Kitling's own copy, whatever its bytes), it
//! serves the harnesses that read it in place of Kitling's copy
//! ([`SqliteLibraryBackend::own_copy_targets`]), and no later move takes it again.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use domain::installation::HarnessTarget;
use domain::library::LibrarySnapshot;
use domain::resource::{NativeSourceRef, Resource, ResourceKind, Scope, SourceStatus};
use engine::applications::OperationResult;
use engine::insights::deletion::DeletionArtifactState;
use engine::operation::OperationContext;
use engine::read_models::{OldFolders, TakenCopy, TakenCopyReason};
use storage::library_store::{MovedFolder, UnmovedFolder};

use super::source_reconciliation::logical_artifact_path;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError};

/// One folder to move: the Resource adopted from it, and its sources there (the folder itself,
/// and links to it).
struct OldFolder {
    resource_id: String,
    path: PathBuf,
    source_ids: Vec<String>,
}

impl SqliteLibraryBackend {
    pub(super) fn move_old_folders(
        &self,
        operation: &OperationContext,
    ) -> Result<OperationResult<OldFolders>, SqliteLibraryBackendError> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let mut record = self.with_index_store(|store| store.old_folders())?;
        let mut snapshot =
            self.with_index_store(|store| store.authoritative_metadata_snapshot())?;
        self.apply_inventory(&mut snapshot);
        let moved_before = record
            .moved
            .iter()
            .map(|moved| PathBuf::from(&moved.path))
            .collect::<HashSet<_>>();
        let folders = self
            .old_folders(&snapshot)
            .into_iter()
            // Put back from the Trash: the person's choice stands.
            .filter(|folder| !moved_before.contains(&folder.path));
        let roots = skill_folders(&self.harness_environment, &snapshot.targets);
        record.failed.clear();
        record.failed_links.clear();
        let mut forgotten = Vec::new();
        for folder in folders {
            match self.trash.move_item_to(&folder.path) {
                Ok(trashed) => {
                    record.moved.push(MovedFolder {
                        path: folder.path.display().to_string(),
                        trashed: trashed.display().to_string(),
                    });
                    forgotten.extend(
                        folder
                            .source_ids
                            .into_iter()
                            .map(|source_id| (folder.resource_id.clone(), source_id)),
                    );
                }
                Err(error) => {
                    tracing::warn!(%error, path = %folder.path.display(), "could not move a folder from before Kitling to the Trash");
                    record.failed.push(UnmovedFolder {
                        resource_id: folder.resource_id,
                        path: folder.path.display().to_string(),
                    });
                }
            }
        }
        remove_broken_links(&roots, &mut record);
        if !forgotten.is_empty() {
            self.with_authoritative_index_store(|store| {
                let mut snapshot = store.authoritative_metadata_snapshot()?;
                for resource in &mut snapshot.resources {
                    let resource_id = resource.id.to_string();
                    for (_, source_id) in forgotten
                        .iter()
                        .filter(|(forgotten_id, _)| *forgotten_id == resource_id)
                    {
                        if resource
                            .sources
                            .iter()
                            .any(|source| &source.id == source_id)
                        {
                            resource.remove_source(source_id).map_err(|error| {
                                storage::LibraryError::Validation(Box::new(error))
                            })?;
                        }
                    }
                }
                store.publish_authoritative_snapshot(
                    &snapshot,
                    &format!("old-folders-{}", operation.operation_id().get()),
                )
            })?;
        }
        self.with_index_store(|store| store.record_old_folders(&record))?;
        Ok(OperationResult::Completed(summary(&record)))
    }

    /// Each user-scope folder a Resource was adopted from, as Kitling left it, whose name is
    /// not the name Kitling delivers the Resource under for that harness. A folder in a plugin
    /// or a folder a harness manages itself is never one; nor is a copy the person edited since.
    fn old_folders(&self, snapshot: &LibrarySnapshot) -> Vec<OldFolder> {
        let managed = self.harness_environment.harness_managed_folders();
        let mut seen = HashSet::new();
        let mut folders = Vec::new();
        for resource in &snapshot.resources {
            if !matches!(
                resource.kind,
                ResourceKind::Skill | ResourceKind::Agent | ResourceKind::Command
            ) {
                continue;
            }
            let recoverable = self.recoverable_digests(resource);
            for source in resource.sources.iter().filter(|source| {
                source.scope == Scope::User
                    && source.status != SourceStatus::Missing
                    && !managed.holds_source(source)
            }) {
                let path = PathBuf::from(logical_artifact_path(&source.logical_path));
                let Ok(metadata) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.file_type().is_symlink()
                    || harnesses::kitling_plugin::is_in_kitling_folder(
                        &self.harness_environment,
                        source.harness,
                        &path,
                    )
                    || !self.is_own_folder(resource, source, &path, &snapshot.targets)
                    || self.source_copy_state(resource, source, &snapshot.projects, &recoverable)
                        != DeletionArtifactState::Clean
                    || !seen.insert(path.clone())
                {
                    continue;
                }
                let real = std::fs::canonicalize(&path).ok();
                let source_ids = resource
                    .sources
                    .iter()
                    .filter(|other| {
                        Path::new(&logical_artifact_path(&other.logical_path)) == path
                            || real.as_deref().is_some_and(|real| {
                                Path::new(&logical_artifact_path(&other.real_path)) == real
                            })
                    })
                    .map(|other| other.id.clone())
                    .collect();
                folders.push(OldFolder {
                    resource_id: resource.id.to_string(),
                    path,
                    source_ids,
                });
            }
        }
        folders
    }

    /// Whether the folder or file at `path`, a source of `resource`, is one its harness loads in
    /// place of Kitling's copy: under another name than Kitling delivers it there, or beside the
    /// plugin the harness takes Kitling's copy from. Finishing Setup moves such a folder; until
    /// then, or once the person puts it back, Kitling adds no second copy beside it.
    pub(super) fn is_own_folder(
        &self,
        resource: &Resource,
        source: &NativeSourceRef,
        path: &Path,
        targets: &[HarnessTarget],
    ) -> bool {
        Self::is_renamed(resource, source, path, targets)
            || self.is_beside_plugin(resource, source, path)
    }

    /// The folders Setup moved to the Trash that are back where they were (Finder's Put Back),
    /// spelled as recorded and as they resolve.
    pub(super) fn put_back_folders(&self) -> Vec<PathBuf> {
        let Ok(record) = self.with_index_store(|store| store.old_folders()) else {
            return Vec::new();
        };
        record
            .moved
            .iter()
            .map(|moved| PathBuf::from(&moved.path))
            .filter(|path| std::fs::symlink_metadata(path).is_ok())
            .flat_map(|path| {
                let real = std::fs::canonicalize(&path).ok();
                std::iter::once(path).chain(real)
            })
            .collect()
    }

    /// Whether the folder or file at `path` sits beside the plugin its harness takes `resource`
    /// from (Claude Code's own `~/.claude/skills/<name>` beside Kitling's plugin): until it
    /// moves, it serves that harness in place of Kitling's copy.
    fn is_beside_plugin(&self, resource: &Resource, source: &NativeSourceRef, path: &Path) -> bool {
        let spec = harnesses::spec::spec(source.harness);
        spec.installs_into_plugin(Scope::User, resource.kind)
            && !spec.is_in_plugin(&self.harness_environment, path)
    }

    /// Whether the harness of `source` takes `resource` under another name than the folder or
    /// file at `path` has.
    fn is_renamed(
        resource: &Resource,
        source: &NativeSourceRef,
        path: &Path,
        targets: &[HarnessTarget],
    ) -> bool {
        let Some(target) = targets
            .iter()
            .find(|target| target.harness == source.harness && target.scope == Scope::User)
        else {
            return false;
        };
        let name = if resource.kind == ResourceKind::Skill {
            path.file_name()
        } else {
            path.file_stem()
        };
        name.and_then(|name| name.to_str())
            .is_some_and(|name| name != harnesses::delivered_name::delivered_name(resource, target))
    }

    /// The Not synced lines about the folders from before Kitling of the Resource in `detail`
    /// that could not move.
    pub(super) fn old_folder_lines(
        &self,
        detail: &engine::read_models::ResourceDetail,
    ) -> Vec<TakenCopy> {
        let Ok(record) = self.with_index_store(|store| store.old_folders()) else {
            return Vec::new();
        };
        let resource_id = detail.resource.id.as_str();
        record
            .failed
            .iter()
            .filter(|folder| folder.resource_id == resource_id)
            .filter_map(|folder| {
                let target_ids = Self::targets_reading(
                    &self.harness_environment,
                    &detail.targets,
                    detail.resource.kind,
                    Path::new(&folder.path),
                );
                (!target_ids.is_empty()).then(|| TakenCopy {
                    target_ids,
                    path: folder.path.clone(),
                    reason: TakenCopyReason::CouldntMove {
                        path: self.spelled(&folder.path),
                    },
                })
            })
            .collect()
    }

    fn spelled(&self, path: &str) -> String {
        self.harness_environment.spelled_from_home(Path::new(path))
    }

    /// The user Targets among `targets` whose harness reads `kind` items from the folder
    /// holding `path`.
    pub(super) fn targets_reading(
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
                target.install_root(kind) == parent
                    || harnesses::inventory::target_discovery_roots(environment, target, kind)
                        .iter()
                        .any(|root| root == parent)
            })
            .map(|target| target.id.to_string())
            .collect()
    }
}

/// What moved and what could not: the moved folders still in the Trash.
fn summary(record: &storage::library_store::OldFolders) -> OldFolders {
    OldFolders {
        trashed: record
            .moved
            .iter()
            .filter(|moved| std::fs::symlink_metadata(&moved.trashed).is_ok())
            .map(|moved| moved.trashed.clone())
            .collect(),
        failed: record.failed.len(),
        failed_links: record.failed_links.len(),
    }
}

/// The folders harnesses read skills from at user scope.
fn skill_folders(
    environment: &harnesses::inventory::HarnessEnvironment,
    targets: &[HarnessTarget],
) -> Vec<PathBuf> {
    let mut folders = targets
        .iter()
        .filter(|target| target.scope == Scope::User)
        .flat_map(|target| {
            harnesses::inventory::target_discovery_roots(environment, target, ResourceKind::Skill)
                .into_iter()
                .chain([target.install_root(ResourceKind::Skill)])
        })
        .collect::<Vec<_>>();
    folders.sort();
    folders.dedup();
    folders
}

/// Removes the broken links in `folders`. Links that pointed at a moved folder are broken now,
/// like any left from before. One that cannot go is counted with the folders that could not
/// move, and Try again retries it; a link to a folder that could not move still works, so it
/// stays.
fn remove_broken_links(folders: &[PathBuf], record: &mut storage::library_store::OldFolders) {
    for link in broken_links(folders) {
        if let Err(error) = std::fs::remove_file(&link) {
            tracing::warn!(%error, link = %link.display(), "could not remove a broken link");
            record.failed_links.push(link.display().to_string());
        }
    }
}

/// The links in `folders` that lead nowhere.
fn broken_links(folders: &[PathBuf]) -> Vec<PathBuf> {
    folders
        .iter()
        .filter_map(|folder| std::fs::read_dir(folder).ok())
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
                && std::fs::metadata(path).is_err()
        })
        .collect()
}
