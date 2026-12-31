//! The files of a copy on disk, read once and compared by what they hold.

use super::SqliteLibraryBackendError;
use domain::resource::{Resource, ResourceFile};
use engine::target_application::TargetInstallPlan;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(super) struct CopyFiles {
    pub(super) copy_digest: String,
    pub(super) kept_digest: String,
    pub(super) files: Vec<domain::discovery::DiscoveryFile>,
}

pub(super) struct RawCopyFiles {
    pub(super) single_file: bool,
    pub(super) files: Vec<domain::discovery::DiscoveryFile>,
}

pub(super) struct RawFingerprintSnapshot {
    single_file: bool,
    manifests: Vec<ResourceFile>,
}

impl RawCopyFiles {
    /// The files as [`super::name_clash::copy_manifest`] names them.
    pub(super) fn manifest(&self, resource: &Resource) -> Vec<ResourceFile> {
        super::name_clash::manifest_of(
            resource,
            self.files.iter().map(|file| file.manifest.clone()),
            self.single_file,
        )
    }

    pub(super) fn target_fingerprint(&self, artifact_root: &Path) -> Option<String> {
        target_fingerprint_for_manifests(
            self.single_file,
            self.files.iter().map(|file| &file.manifest),
            artifact_root,
        )
    }

    pub(super) fn fingerprint_snapshot(&self) -> RawFingerprintSnapshot {
        RawFingerprintSnapshot {
            single_file: self.single_file,
            manifests: self
                .files
                .iter()
                .map(|file| file.manifest.clone())
                .collect(),
        }
    }

    pub(super) fn into_copy_files(self, resource: &Resource) -> CopyFiles {
        let digest = |files: &[domain::discovery::DiscoveryFile]| {
            harnesses::fingerprint::bundle_fingerprint(
                &files
                    .iter()
                    .map(|file| file.manifest.clone())
                    .collect::<Vec<_>>(),
            )
        };
        let copy_digest = digest(&self.files);
        let mut files = self.files;
        if self.single_file {
            for file in &mut files {
                file.manifest
                    .relative_path
                    .clone_from(&resource.entrypoint_path);
            }
        }
        CopyFiles {
            copy_digest,
            kept_digest: digest(&files),
            files,
        }
    }
}

impl RawFingerprintSnapshot {
    pub(super) fn target_fingerprint(&self, artifact_root: &Path) -> Option<String> {
        target_fingerprint_for_manifests(self.single_file, self.manifests.iter(), artifact_root)
    }
}

pub(super) fn target_fingerprint_for_manifests<'a>(
    single_file: bool,
    manifests: impl IntoIterator<Item = &'a ResourceFile>,
    artifact_root: &Path,
) -> Option<String> {
    let entries = manifests
        .into_iter()
        .map(|manifest| {
            let path = if single_file {
                artifact_root.to_path_buf()
            } else {
                let mut joined = artifact_root.to_path_buf();
                for component in manifest.relative_path.split('/') {
                    joined.push(component);
                }
                joined
            };
            Some(harnesses::fingerprint::TargetArtifactEntry {
                path: path.to_str()?.to_owned(),
                digest: manifest.digest.clone(),
                executable: manifest.executable,
                kind: harnesses::fingerprint::TargetEntryKind::File,
                size: manifest.size,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(harnesses::fingerprint::target_fingerprint(&entries))
}

pub(super) fn read_raw_copy(path: &Path) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let single_file = path.is_file();
    let files = harnesses::folder_import::read_copy(path)
        .map_err(|_| SqliteLibraryBackendError::conflict("the copy could not be read"))?;
    Ok(RawCopyFiles { single_file, files })
}

pub(super) fn read_readable_copy(
    path: &Path,
    resource: &Resource,
) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let raw = read_raw_copy(path)?;
    if let Err(why) = crate::edit_review::check_copy_readable(&raw.files, raw.single_file, resource)
    {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "the copy can't be read: {why}"
        )));
    }
    Ok(raw)
}

pub(super) fn read_verified_copy(
    path: &Path,
    plan: &TargetInstallPlan,
    resource: &Resource,
) -> Result<RawCopyFiles, SqliteLibraryBackendError> {
    let artifact_root = plan_artifact_root(plan, path);
    let raw = read_raw_copy(path)?;
    if raw.target_fingerprint(&artifact_root).as_deref() != Some(plan.expected_target_fingerprint())
    {
        return Err(SqliteLibraryBackendError::conflict(
            "the copy changed before it could be saved",
        ));
    }
    if let Err(why) = crate::edit_review::check_copy_readable(&raw.files, raw.single_file, resource)
    {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "the copy can't be read: {why}"
        )));
    }
    Ok(raw)
}

pub(super) fn read_copy_files(
    path: &Path,
    resource: &Resource,
) -> Result<CopyFiles, SqliteLibraryBackendError> {
    Ok(read_raw_copy(path)?.into_copy_files(resource))
}

pub(super) fn plan_artifact_root(plan: &TargetInstallPlan, copy_path: &Path) -> PathBuf {
    if let Some(shared) = &plan.plan.shared_source {
        return PathBuf::from(&shared.artifact_path);
    }
    for change in &plan.plan.changes {
        for ancestor in Path::new(&change.path).ancestors() {
            if same_path(ancestor, copy_path) {
                return ancestor.to_path_buf();
            }
        }
    }
    copy_path.to_path_buf()
}

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}
