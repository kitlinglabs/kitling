use crate::{SqliteLibraryBackendError, physical_path_or_original};
use domain::{
    installation::{HarnessTarget, InstallationStatus, ReceiptFile},
    resource::{NativeSourceRef, ResourceFile},
};
use engine::insights::deletion::DeletionBlock;
use harnesses::{
    filesystem::{inspect_artifact, remove_symlink_alias, validate_symlink_alias},
    fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256, target_fingerprint},
    inventory::{
        HarnessEnvironment, native_source_is_confined, native_source_removal_roots,
        target_discovery_roots,
    },
};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn rendered_copy_digest(
    resource: &domain::resource::Resource,
    bundle: &engine::canonical_bundle::CanonicalBundle,
    source: &NativeSourceRef,
) -> Option<String> {
    let artifact = rendered_copy(resource, bundle, source)?;
    let copy_name = Path::new(&source.real_path).file_name()?.to_str()?;
    let files = artifact
        .files
        .iter()
        .map(|file| ResourceFile {
            relative_path: if artifact.directory {
                file.target_relative_path.clone()
            } else {
                copy_name.to_owned()
            },
            digest: sha256(&file.content),
            size: file.content.len() as u64,
            media_type: file.media_type.clone(),
            executable: file.executable,
        })
        .collect::<Vec<_>>();
    Some(domain::identifiers::BundleDigest::of_manifest(&files).to_string())
}

/// Whether the copy `source` names holds, byte for byte, what delivery writes there for
/// `resource`.
pub(crate) fn holds_rendered_copy(
    resource: &domain::resource::Resource,
    bundle: &engine::canonical_bundle::CanonicalBundle,
    source: &NativeSourceRef,
) -> bool {
    let Some(artifact) = rendered_copy(resource, bundle, source) else {
        return false;
    };
    let copy = Path::new(&source.real_path);
    if !artifact.directory {
        return engine::folder_access::refuse_waiting(copy)
            .and_then(|()| fs::read(copy))
            .is_ok_and(|held| held == artifact.files[0].content);
    }
    let Ok(folder) = harnesses::folder_import::read_folder(copy) else {
        return false;
    };
    folder.skipped.is_empty()
        && folder.files.len() == artifact.files.len()
        && folder.files.iter().all(|held| {
            artifact.files.iter().any(|written| {
                written.target_relative_path == held.manifest.relative_path
                    && written.content == held.content
            })
        })
}

/// What delivery writes for `resource` where `source` is: a folder's files, or one file.
fn rendered_copy(
    resource: &domain::resource::Resource,
    bundle: &engine::canonical_bundle::CanonicalBundle,
    source: &NativeSourceRef,
) -> Option<harnesses::catalog::TargetArtifact> {
    let copy = Path::new(&source.real_path);
    // Rendered as Kitling delivers it where it owns the folder: not in place of this copy.
    let mut delivered = resource.clone();
    delivered.replace_sources(Vec::new()).ok()?;
    // A Resource read as metadata has no text, and one rendered without it matches nothing.
    let entrypoint = bundle
        .files()
        .iter()
        .find(|file| file.relative_path == resource.entrypoint_path)?;
    delivered
        .hydrate_entrypoint_content(std::str::from_utf8(&entrypoint.content).ok()?.to_owned())
        .ok()?;
    let target = HarnessTarget {
        id: domain::identifiers::TargetId::try_new(format!("source:{}", source.id)).ok()?,
        harness: source.harness,
        scope: source.scope,
        label: source.logical_path.clone(),
        root_path: copy.parent()?.to_string_lossy().into_owned(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: source.project_id.clone(),
        available: true,
    };
    let artifact = harnesses::catalog::render(&delivered, bundle, &target).ok()?;
    (artifact.directory || artifact.files.len() == 1).then_some(artifact)
}

pub(crate) struct SourceDeletionView {
    pub(crate) artifact_root: PathBuf,
    pub(crate) state: engine::insights::deletion::DeletionArtifactState,
    pub(crate) reason: Option<DeletionBlock>,
    pub(crate) expected_fingerprint: Option<String>,
    pub(crate) target: Option<HarnessTarget>,
    pub(crate) installation: Option<domain::installation::InstallationReceipt>,
    /// For a link into a harness's plugin folder or outside every folder Kitling may remove
    /// from, the target the link points at: only the link is removed (`artifact_root` is the
    /// link's own path), never the files behind it.
    pub(crate) link_only_target: Option<PathBuf>,
}

impl SourceDeletionView {
    pub(super) fn alias_target(&self) -> &Path {
        self.link_only_target
            .as_deref()
            .unwrap_or(&self.artifact_root)
    }
}

fn physically_inside_roots(physical: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots.iter().any(|root| {
        let physical_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        physical.starts_with(&physical_root) && physical != physical_root
    })
}

pub(super) fn kitling_removal_roots(
    environment: &HarnessEnvironment,
    projects: &[domain::library::Project],
    source: &NativeSourceRef,
) -> Vec<PathBuf> {
    harnesses::spec::registry::HarnessRegistry::current()
        .harnesses()
        .flat_map(|harness| {
            let mut reader = source.clone();
            reader.harness = harness;
            native_source_removal_roots(environment, projects, &reader)
        })
        .collect()
}

/// The review of a source that is the person's link to files that are not Kitling's: inside a
/// harness's plugin folder (a marketplace plugin's skill) or outside every folder Kitling may
/// remove from. The link itself is the artifact, and its target is never touched.
fn link_only_view(alias: &Path, target: PathBuf, allowed_roots: &[PathBuf]) -> SourceDeletionView {
    let alias_root = source_alias_root(alias, allowed_roots);
    let (state, reason) = match &alias_root {
        None => (
            engine::insights::deletion::DeletionArtifactState::Blocked,
            Some(DeletionBlock::OutsideAllowedRoots),
        ),
        Some(root) if validate_symlink_alias(root, alias, &target).is_err() => (
            engine::insights::deletion::DeletionArtifactState::Blocked,
            Some(DeletionBlock::BadLink),
        ),
        Some(_) => (
            engine::insights::deletion::DeletionArtifactState::Clean,
            None,
        ),
    };
    SourceDeletionView {
        artifact_root: alias_path(alias),
        state,
        reason,
        expected_fingerprint: (reason.is_none())
            .then(|| sha256(target.to_string_lossy().as_bytes())),
        target: None,
        installation: None,
        link_only_target: Some(target),
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn source_deletion_view(
    recoverable_digests: &[String],
    library: Option<&engine::canonical_bundle::CanonicalBundle>,
    resource: &domain::resource::Resource,
    source: &NativeSourceRef,
    allowed_roots: &[PathBuf],
    projects: &[domain::library::Project],
    environment: &HarnessEnvironment,
) -> SourceDeletionView {
    let artifact_root = physical_path_or_original(Path::new(&source.real_path));
    if let Some(alias) = tracked_source_alias(source)
        && (harnesses::plugins::linked_plugin(environment, source).is_some()
            || !physically_inside_roots(&artifact_root, allowed_roots)
                && !physically_inside_roots(
                    &artifact_root,
                    &kitling_removal_roots(environment, projects, source),
                ))
    {
        return link_only_view(alias, artifact_root, allowed_roots);
    }
    let Some(parent) = artifact_root.parent() else {
        return SourceDeletionView {
            artifact_root,
            state: engine::insights::deletion::DeletionArtifactState::Blocked,
            reason: Some(DeletionBlock::OutsideAllowedRoots),
            expected_fingerprint: None,
            target: None,
            installation: None,
            link_only_target: None,
        };
    };
    // A Project source is removed only where delivery would reach it: through links that stay
    // inside the Project.
    let outside = if !source_location_is_allowed(source, &artifact_root, allowed_roots)
        || parent == artifact_root
    {
        Some(DeletionBlock::OutsideAllowedRoots)
    } else if native_source_is_confined(projects, source, &artifact_root) {
        None
    } else {
        Some(DeletionBlock::EscapesProject)
    };
    if let Some(reason) = outside {
        return SourceDeletionView {
            artifact_root,
            state: engine::insights::deletion::DeletionArtifactState::Blocked,
            reason: Some(reason),
            expected_fingerprint: None,
            target: None,
            installation: None,
            link_only_target: None,
        };
    }
    // Synthetic Target/receipt identities address the native source itself; an identity that
    // cannot be represented blocks the artifact rather than guessing.
    let (Ok(target_id), Ok(installation_id)) = (
        domain::identifiers::TargetId::try_new(format!("source:{}", source.id)),
        domain::identifiers::InstallationId::try_new(format!("source:{}", source.id)),
    ) else {
        return SourceDeletionView {
            artifact_root,
            state: engine::insights::deletion::DeletionArtifactState::Blocked,
            reason: Some(DeletionBlock::CantInspect),
            expected_fingerprint: None,
            target: None,
            installation: None,
            link_only_target: None,
        };
    };
    let target = HarnessTarget {
        id: target_id,
        harness: source.harness,
        scope: source.scope,
        label: source.logical_path.clone(),
        root_path: parent.to_string_lossy().into_owned(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: source.project_id.clone(),
        available: true,
    };
    let blocked = |target: HarnessTarget, reason: DeletionBlock| SourceDeletionView {
        artifact_root: artifact_root.clone(),
        state: engine::insights::deletion::DeletionArtifactState::Blocked,
        reason: Some(reason),
        expected_fingerprint: None,
        target: Some(target),
        installation: None,
        link_only_target: None,
    };
    if let Some(alias) = tracked_source_alias(source) {
        let valid = source_alias_root(alias, allowed_roots)
            .is_some_and(|root| validate_symlink_alias(&root, alias, &artifact_root).is_ok());
        if !valid {
            return blocked(target, DeletionBlock::BadLink);
        }
    }
    let current = match inspect_artifact(parent, &artifact_root) {
        Ok(current)
            if current
                .iter()
                .all(|entry| entry.kind == TargetEntryKind::File) =>
        {
            current
        }
        _ => return blocked(target, DeletionBlock::CantInspect),
    };
    // The copy is Kitling's to remove only while it holds content the Library can give back:
    // the Resource as it is now or one of its recoverable revisions, or the Resource as it is
    // now apart from the invocation fields Kitling writes per Harness. Anything else is the
    // user's. A missing copy is compared against the Resource as it is now. A recoverable copy
    // is still described by its own bytes, so removal verifies exactly what was reviewed.
    let (state, reference) = if current.is_empty() {
        (
            engine::insights::deletion::DeletionArtifactState::Missing,
            resource.files.clone(),
        )
    } else {
        let manifest = current_manifest(&artifact_root, &current);
        let state = if copy_is_recoverable(resource, recoverable_digests, &manifest)
            || library.is_some_and(|library| {
                copy_matches_apart_from_invocation_keys(resource, library, &artifact_root, &current)
            }) {
            engine::insights::deletion::DeletionArtifactState::Clean
        } else {
            engine::insights::deletion::DeletionArtifactState::Modified
        };
        (state, manifest)
    };
    let is_file_artifact =
        fs::symlink_metadata(&artifact_root).is_ok_and(|metadata| metadata.is_file());
    let expected_entries = reference
        .iter()
        .filter_map(|file| {
            let path = if is_file_artifact
                || (reference.len() == 1
                    && artifact_root.file_name().and_then(|name| name.to_str())
                        == Some(file.relative_path.as_str()))
            {
                artifact_root.clone()
            } else {
                artifact_root.join(&file.relative_path)
            };
            path.to_str().map(|path| TargetArtifactEntry {
                path: path.to_owned(),
                digest: file.digest.clone(),
                executable: file.executable,
                kind: TargetEntryKind::File,
                size: file.size,
            })
        })
        .collect::<Vec<_>>();
    if expected_entries.len() != reference.len() || expected_entries.is_empty() {
        return blocked(target, DeletionBlock::CantInspect);
    }
    let expected_fingerprint = target_fingerprint(&expected_entries);
    let installation = (!current.is_empty())
        .then(|| {
            expected_entries
                .iter()
                .map(|entry| {
                    Some(ReceiptFile {
                        relative_path: relative_path(&artifact_root, &entry.path)?,
                        absolute_path: entry.path.clone(),
                        digest: entry.digest.clone(),
                        executable: entry.executable,
                    })
                })
                .collect::<Option<Vec<_>>>()
        })
        .flatten()
        .map(|files| domain::installation::InstallationReceipt {
            id: installation_id,
            resource_id: resource.id.clone(),
            target_id: target.id.clone(),
            harness: source.harness,
            scope: source.scope,
            target_label: source.logical_path.clone(),
            absolute_path: source.real_path.clone(),
            artifact_root: source.real_path.clone(),
            digest: expected_fingerprint.clone(),
            files,
            installed_at: String::new(),
            status: InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        });
    SourceDeletionView {
        artifact_root,
        state,
        reason: (state == engine::insights::deletion::DeletionArtifactState::Modified)
            .then_some(DeletionBlock::ChangedInHarness),
        expected_fingerprint: Some(expected_fingerprint),
        target: Some(target),
        installation,
        link_only_target: None,
    }
}

fn relative_path(artifact_root: &Path, path: &str) -> Option<String> {
    Path::new(path)
        .strip_prefix(artifact_root)
        .ok()
        .filter(|path| !path.as_os_str().is_empty())
        .map_or_else(
            || {
                artifact_root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(ToOwned::to_owned)
            },
            |path| Some(path.to_string_lossy().into_owned()),
        )
}

pub(super) fn copy_is_recoverable(
    resource: &domain::resource::Resource,
    recoverable_digests: &[String],
    manifest: &[ResourceFile],
) -> bool {
    let matches = |files: &[ResourceFile]| {
        resource.bundle_digest.matches_manifest(files)
            || recoverable_digests
                .iter()
                .any(|digest| domain::bundle_digest::bundle_digest_matches(digest, files))
    };
    if matches(manifest) {
        return true;
    }
    if resource.kind != domain::resource::ResourceKind::Skill {
        return false;
    }
    let generated = harnesses::catalog::generated_supplemental_skill_files(resource);
    if generated.is_empty() {
        return false;
    }
    let mut files = manifest
        .iter()
        .filter(|file| {
            !generated.iter().any(|(path, content)| {
                *path == file.relative_path && sha256(content) == file.digest
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    if matches(&files) {
        return true;
    }
    let library_supplemental = resource
        .files
        .iter()
        .filter(|file| {
            generated
                .iter()
                .any(|(path, _)| *path == file.relative_path)
                && !files
                    .iter()
                    .any(|kept| kept.relative_path == file.relative_path)
        })
        .cloned()
        .collect::<Vec<_>>();
    if library_supplemental.is_empty() {
        return false;
    }
    files.extend(library_supplemental);
    matches(&files)
}

/// Whether a Skill copy (its `current` entries under `artifact_root`) holds the Library's
/// current files apart from every Harness's invocation fields. A file that cannot be read, or
/// that no longer holds what was inspected, keeps the copy the user's.
fn copy_matches_apart_from_invocation_keys(
    resource: &domain::resource::Resource,
    library: &engine::canonical_bundle::CanonicalBundle,
    artifact_root: &Path,
    current: &[TargetArtifactEntry],
) -> bool {
    if resource.kind != domain::resource::ResourceKind::Skill {
        return false;
    }
    let Some(copy) = current
        .iter()
        .map(|entry| {
            engine::folder_access::refuse_waiting(Path::new(&entry.path)).ok()?;
            let content = fs::read(&entry.path).ok()?;
            if sha256(&content) != entry.digest {
                return None;
            }
            Some((relative_path(artifact_root, &entry.path)?, content))
        })
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    let copy = copy
        .iter()
        .map(|(path, content)| (path.as_str(), content.as_slice()))
        .collect::<Vec<_>>();
    let library = library
        .files()
        .iter()
        .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
        .collect::<Vec<_>>();
    harnesses::invocation_keys::same_apart_from_invocation_keys(
        &resource.entrypoint_path,
        &library,
        &copy,
    )
}

pub(super) fn current_manifest(
    artifact_root: &Path,
    current: &[TargetArtifactEntry],
) -> Vec<ResourceFile> {
    current
        .iter()
        .filter_map(|entry| {
            Some(ResourceFile {
                relative_path: relative_path(artifact_root, &entry.path)?,
                digest: entry.digest.clone(),
                size: entry.size,
                media_type: String::new(),
                executable: entry.executable,
            })
        })
        .collect()
}

pub(crate) fn source_location_is_allowed(
    source: &NativeSourceRef,
    artifact_root: &Path,
    allowed_roots: &[PathBuf],
) -> bool {
    let logical_path = Path::new(&source.logical_path);
    if !artifact_root.is_absolute() || !logical_path.is_absolute() {
        return false;
    }
    allowed_roots.iter().any(|root| {
        let logical_match = logical_path.starts_with(root)
            && logical_path != root
            && (!logical_path.exists() || physical_path_or_original(logical_path) == artifact_root);
        let physical_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        logical_match
            || (artifact_root.starts_with(&physical_root) && artifact_root != physical_root)
    })
}

/// A link's own path with its parent folder resolved, never the path it points at.
pub(super) fn alias_path(path: &Path) -> PathBuf {
    path.parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}

pub(crate) fn tracked_source_alias(source: &NativeSourceRef) -> Option<&Path> {
    let logical_path = Path::new(&source.logical_path);
    fs::symlink_metadata(logical_path)
        .is_ok_and(|metadata| metadata.file_type().is_symlink())
        .then_some(logical_path)
}

fn source_alias_root(alias: &Path, allowed_roots: &[PathBuf]) -> Option<PathBuf> {
    allowed_roots
        .iter()
        .filter(|root| alias.starts_with(root) && alias != root.as_path())
        .min_by_key(|root| root.components().count())
        .cloned()
}

pub(super) fn reviewed_source_path(
    artifact: &engine::insights::deletion::DeletionArtifactPlan,
    source: &NativeSourceRef,
) -> bool {
    artifact
        .source_ids
        .iter()
        .position(|source_id| source_id == &source.id)
        .and_then(|index| artifact.source_paths.get(index))
        .is_some_and(|path| path == &source.logical_path)
}

pub(super) fn reviewed_source_alias_state(
    artifact: &engine::insights::deletion::DeletionArtifactPlan,
    source: &NativeSourceRef,
) -> Option<bool> {
    artifact
        .source_ids
        .iter()
        .position(|source_id| source_id == &source.id)
        .and_then(|index| artifact.source_aliases.get(index).copied())
}

pub(super) fn reviewed_source_alias_removal(
    planned: &engine::insights::deletion::DeletionArtifactPlan,
    source: &NativeSourceRef,
    allowed_roots: &[PathBuf],
    artifact_root: &Path,
    phase: &str,
) -> Result<Option<(PathBuf, PathBuf, PathBuf)>, SqliteLibraryBackendError> {
    if !reviewed_source_path(planned, source) {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "native source path changed after {phase} was prepared"
        )));
    }
    let current_alias = tracked_source_alias(source);
    if reviewed_source_alias_state(planned, source) != Some(current_alias.is_some()) {
        return Err(SqliteLibraryBackendError::conflict(format!(
            "native source alias shape changed after {phase} was prepared"
        )));
    }
    let Some(alias) = current_alias else {
        return Ok(None);
    };
    let root = source_alias_root(alias, allowed_roots).ok_or_else(|| {
        SqliteLibraryBackendError::invalid(
            "native source alias is outside its allowed root".to_owned(),
        )
    })?;
    validate_symlink_alias(&root, alias, artifact_root).map_err(|error| {
        SqliteLibraryBackendError::conflict(format!(
            "native source alias changed after {phase} was prepared: {error}"
        ))
    })?;
    Ok(Some((
        root,
        alias.to_path_buf(),
        artifact_root.to_path_buf(),
    )))
}

pub(super) fn remove_source_aliases(
    removals: &[(PathBuf, PathBuf, PathBuf)],
) -> Result<(), SqliteLibraryBackendError> {
    for (root, alias, target) in removals {
        remove_symlink_alias(root, alias, target)?;
    }
    Ok(())
}

pub(super) fn add_compatible_artifact_harnesses(
    environment: &HarnessEnvironment,
    resource: &domain::resource::Resource,
    targets: &[HarnessTarget],
    artifact: &mut engine::insights::deletion::DeletionArtifactPlan,
) {
    let artifact_root = Path::new(&artifact.display_path);
    for target in targets.iter().filter(|target| {
        target.available
            && target.supports_kind(resource.kind)
            && artifact.scopes.contains(&target.scope)
    }) {
        let consumes_artifact = target_discovery_roots(environment, target, resource.kind)
            .into_iter()
            .any(|root| {
                let root = physical_path_or_original(&root);
                artifact_root.starts_with(&root) && artifact_root != root
            });
        if consumes_artifact && !artifact.harnesses.contains(&target.harness) {
            artifact.harnesses.push(target.harness);
        }
    }
    artifact
        .harnesses
        .sort_by_key(|harness| harness.wire_value());
    artifact.harnesses.dedup();
    artifact.scopes.sort_by_key(|scope| scope.wire_value());
    artifact.scopes.dedup();
    artifact.project_ids.sort();
    artifact.project_ids.dedup();
    artifact.installation_ids.sort();
    artifact.installation_ids.dedup();
    let mut source_contributors = artifact
        .source_ids
        .drain(..)
        .zip(artifact.source_paths.drain(..))
        .zip(artifact.source_aliases.drain(..))
        .collect::<Vec<_>>();
    source_contributors.sort();
    source_contributors.dedup();
    artifact.source_ids = source_contributors
        .iter()
        .map(|((source_id, _), _)| source_id.clone())
        .collect();
    artifact.source_paths = source_contributors
        .iter()
        .map(|((_, source_path), _)| source_path.clone())
        .collect();
    artifact.source_aliases = source_contributors
        .into_iter()
        .map(|((_, _), is_alias)| is_alias)
        .collect();
}
