//! Availability removal and resource deletion, including tracked source aliases.
//!
//! # A Delete run
//!
//! [`SqliteLibraryBackend::delete_resources`] deletes several Resources under one admission and
//! one write session, each recorded as its own `delete-resource` operation. A failure that
//! belongs to one Resource skips it and the run carries on; only a failure of the whole run
//! stops it:
//!
//! | Failure | Kind | What the run does |
//! |---|---|---|
//! | Plan too old, or the Resource changed since the plan | That Resource | Skips it; nothing was touched |
//! | A copy changed in a harness at the first check | That Resource | Skips it; its copies already aside go back |
//! | A copy changed between its quarantine rename and the second check | That Resource | Puts its copies back, flushes, records `Failed`, skips it |
//! | A rename, flush, check or delete fails with an I/O error | The run | Stops: what is still aside goes back; nothing after it is deleted |
//! | Putting a copy back fails | The run | That Resource is `RecoveryRequired`; the run stops |
//! | Deleting a Resource's copies fails, or the publication fails | The run | That Resource (all, for the publication) is `RecoveryRequired`; the run stops |
//!
//! Its order, so that nothing irreversible happens before every Resource is decided:
//!
//! 1. For each Resource in order: its plan checked under the session, its linked aliases
//!    checked, its intent recorded (`TargetWritten`), and its copies moved to their quarantine
//!    names without a flush. A linked alias stays in place: while its owner is aside it points
//!    at nothing, and it points at the owner again if the owner goes back.
//! 2. Each folder flushed once.
//! 3. Every quarantined copy checked again, before anything is deleted or unlinked.
//! 4. The copies of every Resource that failed after moving any aside renamed back, each folder
//!    flushed once, and its operation recorded `Failed`.
//! 5. The rest, in order: linked aliases unlinked first, then the quarantined copies deleted;
//!    then one publication removes every deleted Resource's metadata
//!    (`remove_canonical_resources`).
//!
//! A Resource with a changed copy the person confirmed sends it to the Trash, which can't be
//! put back, so it is deleted on its own after step 5, as a lone deletion removes its copies,
//! and joins the same publication.
//!
//! ## Durability
//!
//! A lone deletion records its intent before it touches a copy, makes each copy's quarantine
//! rename durable (its folder flushed) before it unlinks anything, and publishes only after
//! every copy is gone. A run keeps that order for every Resource, as Turn off's runs do
//! (`turn_off.rs`): every rename of a folder happens before that folder's one flush, and nothing
//! is unlinked, deleted or published until every folder of the run is flushed and every copy
//! checked again; so for each Resource it is intent journaled → renames durable → unlinks →
//! publication. SQLite's commits are as they were (WAL, `synchronous = NORMAL`).
//!
//! What recovery reads after a crash, for each Resource (each its own operation, inspected as a
//! lone deletion is):
//!
//! - Before the flush, or between the flush and the second checks: the Resource is listed, its
//!   operation `TargetWritten`, and each copy whole under its own or its quarantine name (a
//!   rename not yet flushed may or may not have reached the disk). Inspection asks for review,
//!   as for a lone deletion interrupted after its rename. A Resource after the crash point has
//!   no operation and was never touched.
//! - During the put-back: a skipped Resource's copies are renamed back but maybe not durably,
//!   so each is whole under one name or the other, and its operation is still `TargetWritten`
//!   (review), never `Failed`: `TargetWritten → Failed` is written only once the renames back
//!   are flushed. That is what makes it safe: the flushed rename back proves its copies whole
//!   under their own names, and its linked aliases were never touched (they leave only in
//!   step 5), so the Resource is exactly as it was and "nothing was done" is true.
//! - After the deletes, before the publication: the copies are gone and the Resources still
//!   listed, each `TargetWritten`; inspection asks for review, as for a lone deletion
//!   interrupted before its publication.
//! - After the publication: each Resource is gone and no other operation deletes it, which
//!   proves its deletion (Complete).
//!
//! A put-back that can't be proven (a rename back or its flush failed) leaves that Resource
//! `RecoveryRequired`, as a lone deletion's failed restore does.

#[cfg(test)]
use super::FailurePoint;
use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError, physical_path_or_original,
    physical_receipt_fingerprint,
};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::{
    installation::{HarnessTarget, InstallationStatus, ReceiptFile},
    resource::{NativeSourceRef, ResourceFile, SourceStatus},
};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    insights::deletion::{
        AvailabilityRemovalPlan, DeletionArtifactState, DeletionBlock, ResourceDeletionPlan,
    },
    mutations::{DeletedResource, DeletionSkip, MutationOutcome, SkippedDeletion, StoppedDeletion},
    operation::OperationContext,
};
use harnesses::{
    filesystem::{
        FlushedQuarantine, QuarantinedArtifact, inspect_artifact, remove_symlink_alias,
        validate_symlink_alias,
    },
    fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256, target_fingerprint},
    inventory::{
        HarnessEnvironment, native_source_is_confined, native_source_removal_roots,
        target_discovery_roots,
    },
};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs;
use std::path::{Path, PathBuf};
use storage::{
    LibraryError,
    authoring::LibraryWriteSession,
    library_store::{LibraryStore, OperationLedgerState},
};

/// How much a review state stops a deletion: Blocked over Modified over Clean over Missing. A
/// review never finds a confirmed changed copy (the person confirms a plan afterwards); it ranks
/// as the change it was.
const fn deletion_state_rank(state: DeletionArtifactState) -> u8 {
    match state {
        DeletionArtifactState::Blocked => 3,
        DeletionArtifactState::Modified | DeletionArtifactState::ConfirmedChanged => 2,
        DeletionArtifactState::Clean => 1,
        DeletionArtifactState::Missing => 0,
    }
}

/// Merges one contributor's review into an artifact's: the state that stops the deletion most
/// wins, and keeps its reason (the first one found for that state).
const fn merge_deletion_review(
    artifact: &mut engine::insights::deletion::DeletionArtifactPlan,
    state: DeletionArtifactState,
    reason: Option<DeletionBlock>,
) {
    let current = deletion_state_rank(artifact.state);
    let next = deletion_state_rank(state);
    if next > current {
        artifact.state = state;
        artifact.reason = reason;
    } else if next == current && artifact.reason.is_none() {
        artifact.reason = reason;
    }
}

/// Two contributors to one artifact expect different content, so neither can vouch for it.
fn block_disagreeing_artifact(artifact: &mut engine::insights::deletion::DeletionArtifactPlan) {
    if artifact.state != DeletionArtifactState::Blocked {
        artifact.state = DeletionArtifactState::Blocked;
        artifact.reason = Some(DeletionBlock::CantInspect);
    }
}

/// The bundle digest of what Kitling renders from `resource` (its `bundle`) for the harness
/// and scope of the copy `source`, with the paths that copy is read with: a file copy by its
/// own name, a folder's files under it. `None` when that harness does not take the Resource.
pub(super) fn rendered_copy_digest(
    resource: &domain::resource::Resource,
    bundle: &engine::canonical_bundle::CanonicalBundle,
    source: &NativeSourceRef,
) -> Option<String> {
    let copy = Path::new(&source.real_path);
    // Rendered as Kitling delivers it where it owns the folder: not in place of this copy.
    let mut delivered = resource.clone();
    delivered.replace_sources(Vec::new()).ok()?;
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
    let copy_name = copy.file_name()?.to_str()?;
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
    (artifact.directory || files.len() == 1)
        .then(|| domain::identifiers::BundleDigest::of_manifest(&files).to_string())
}

pub(super) struct SourceDeletionView {
    artifact_root: PathBuf,
    pub(super) state: engine::insights::deletion::DeletionArtifactState,
    pub(super) reason: Option<DeletionBlock>,
    expected_fingerprint: Option<String>,
    target: Option<HarnessTarget>,
    installation: Option<domain::installation::InstallationReceipt>,
    /// For a link into a harness's plugin folder or outside every folder Kitling may remove
    /// from, the target the link points at: only the link is removed (`artifact_root` is the
    /// link's own path), never the files behind it.
    link_only_target: Option<PathBuf>,
}

impl SourceDeletionView {
    /// The physical path a tracked link to this source must still point at to be removed.
    fn alias_target(&self) -> &Path {
        self.link_only_target
            .as_deref()
            .unwrap_or(&self.artifact_root)
    }
}

/// Whether `physical` lies inside one of `allowed_roots` once both are resolved.
fn physically_inside_roots(physical: &Path, allowed_roots: &[PathBuf]) -> bool {
    allowed_roots.iter().any(|root| {
        let physical_root = root.canonicalize().unwrap_or_else(|_| root.clone());
        physical.starts_with(&physical_root) && physical != physical_root
    })
}

/// Every folder Kitling may remove from at `source`'s scope, whichever Harness reads it: a link
/// one Harness reads may point into another Harness's folder (Claude Code's link to the shared
/// `~/.agents` copy), and only a target outside all of them is the person's alone.
fn kitling_removal_roots(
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

/// `library` is the Resource's current files: a Skill copy that holds them apart from the
/// invocation fields Kitling writes for each Harness is Kitling's, as adoption already treats it.
#[allow(clippy::too_many_lines)]
pub(super) fn source_deletion_view(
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

/// A file's path inside the artifact at `artifact_root`; a single-file artifact is named by
/// its own file name.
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

/// The manifest of the copy on disk, for comparing with the Library's bundles. A bundle digest
/// covers paths, file digests and modes only, so the media type is left empty.
/// Whether a copy's files are content the Library can give back. A harness-only file beside a
/// skill (Codex's `agents/openai.yaml`) differs between copies of one skill that several
/// harnesses read, so it is set aside when it holds exactly what Kitling generates, and the
/// Library's own copy of it stands in when the copy lacks it: either way nothing the person
/// wrote is lost. Such a file with anything else in it keeps the copy theirs.
fn copy_is_recoverable(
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

fn current_manifest(artifact_root: &Path, current: &[TargetArtifactEntry]) -> Vec<ResourceFile> {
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

pub(super) fn source_location_is_allowed(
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
fn alias_path(path: &Path) -> PathBuf {
    path.parent()
        .and_then(|parent| fs::canonicalize(parent).ok())
        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
        .unwrap_or_else(|| path.to_path_buf())
}

pub(super) fn tracked_source_alias(source: &NativeSourceRef) -> Option<&Path> {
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

fn reviewed_source_path(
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

fn reviewed_source_alias_state(
    artifact: &engine::insights::deletion::DeletionArtifactPlan,
    source: &NativeSourceRef,
) -> Option<bool> {
    artifact
        .source_ids
        .iter()
        .position(|source_id| source_id == &source.id)
        .and_then(|index| artifact.source_aliases.get(index).copied())
}

/// Revalidates one tracked source against its reviewed path and alias shape, returning the
/// `(root, alias, artifact_root)` alias removal it requires, if any. `phase` names the reviewed
/// operation in conflict messages.
fn reviewed_source_alias_removal(
    planned: &engine::insights::deletion::DeletionArtifactPlan,
    source: &NativeSourceRef,
    allowed_roots: &[PathBuf],
    artifact_root: &Path,
    phase: &str,
) -> Result<Option<(PathBuf, PathBuf, PathBuf)>, SqliteLibraryBackendError> {
    if !reviewed_source_path(planned, source) {
        return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
            format!("native source path changed after {phase} was prepared"),
        )));
    }
    let current_alias = tracked_source_alias(source);
    if reviewed_source_alias_state(planned, source) != Some(current_alias.is_some()) {
        return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
            format!("native source alias shape changed after {phase} was prepared"),
        )));
    }
    let Some(alias) = current_alias else {
        return Ok(None);
    };
    let root = source_alias_root(alias, allowed_roots).ok_or_else(|| {
        SqliteLibraryBackendError::Index(LibraryError::Invalid(
            "native source alias is outside its allowed root".to_owned(),
        ))
    })?;
    validate_symlink_alias(&root, alias, artifact_root).map_err(|error| {
        SqliteLibraryBackendError::Index(LibraryError::Conflict(format!(
            "native source alias changed after {phase} was prepared: {error}"
        )))
    })?;
    Ok(Some((
        root,
        alias.to_path_buf(),
        artifact_root.to_path_buf(),
    )))
}

fn remove_source_aliases(
    removals: &[(PathBuf, PathBuf, PathBuf)],
) -> Result<(), SqliteLibraryBackendError> {
    for (root, alias, target) in removals {
        remove_symlink_alias(root, alias, target)?;
    }
    Ok(())
}

fn add_compatible_artifact_harnesses(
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

type ResourceDeletionMetadata = (
    domain::resource::Resource,
    Vec<domain::library::Project>,
    Vec<domain::installation::HarnessTarget>,
    Vec<domain::installation::InstallationReceipt>,
);

/// A provided copy's status as the detail view's review found it: a changed copy is `Modified`
/// and a copy that matches what Kitling installed is `InSync` again, whatever was stored, so a
/// stale stored `Modified` never hides a copy that can be removed. Anything else the review did
/// not decide (missing, blocked) and `Outdated` keep the stored status.
const fn reviewed_status(
    stored: InstallationStatus,
    reviewed: engine::insights::deletion::DeletionArtifactState,
) -> InstallationStatus {
    match (stored, reviewed) {
        (_, DeletionArtifactState::Modified) => InstallationStatus::Modified,
        (InstallationStatus::Modified, DeletionArtifactState::Clean) => InstallationStatus::InSync,
        (stored, _) => stored,
    }
}

impl SqliteLibraryBackend {
    pub(super) fn load_resource_deletion_metadata(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            Self::read_resource_deletion_metadata(store, resource_id)
        })
    }

    pub(super) fn load_resource_deletion_metadata_locked(
        &self,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        self.with_authoritative_index_store_locked(|store| {
            Self::read_resource_deletion_metadata(store, resource_id)
        })
    }

    /// A reviewed deletion plan for `resource` at `head_revision_id`.
    pub(super) fn resource_deletion_plan(
        &self,
        resource: &domain::resource::Resource,
        head_revision_id: domain::identifiers::RevisionId,
        projects: &[domain::library::Project],
        targets: &[HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> ResourceDeletionPlan {
        let _span = tracing::debug_span!(
            "library.resource_deletion_plan",
            resource_id = %resource.id,
        )
        .entered();
        ResourceDeletionPlan {
            resource_id: resource.id.clone(),
            precondition: domain::lineage::Precondition::HeadAndBundle {
                head: head_revision_id,
                bundle_digest: resource.bundle_digest.clone(),
            },
            artifacts: self.resource_deletion_artifacts(resource, projects, targets, installations),
            linked_aliases: self.linked_alias_artifacts(resource, targets, installations),
            created_at_ms: Utc::now().timestamp_millis(),
        }
    }

    /// Reviews Kitling's copies at plugin-provided Targets as a deletion plan would, and returns
    /// the Targets whose copy [`ResourceDeletionPlan::receipt_removal`] can remove now (the same
    /// rule, over the same plan, that the removal is checked against). Each such receipt's status
    /// is set from what the review found, in both directions: a copy the user changed is
    /// `Modified`, one that matches again is `InSync`. Reconciliation skips a provided Target, so
    /// its stored status is never refreshed there: an edit must stay visible, and a stale
    /// `Modified` must not hide a copy that can be removed. The plan is built only when a
    /// provided Target still has Kitling's copy, and only for the app's detail view.
    pub(super) fn review_provided_copies(
        &self,
        resource: &domain::resource::Resource,
        head_revision_id: &domain::identifiers::RevisionId,
        receipts: &mut [domain::installation::InstallationReceipt],
        provided: &[engine::read_models::PluginProvidedTarget],
    ) -> Result<Vec<String>, SqliteLibraryBackendError> {
        let is_provided = |receipt: &domain::installation::InstallationReceipt| {
            provided
                .iter()
                .any(|provided| provided.target_id == receipt.target_id.as_str())
        };
        if !receipts.iter().any(is_provided) {
            return Ok(Vec::new());
        }
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(&resource.id)?;
        let plan = self.resource_deletion_plan(
            &resource,
            head_revision_id.clone(),
            &projects,
            &targets,
            &installations,
        );
        let mut removable = Vec::new();
        for receipt in receipts.iter_mut().filter(|receipt| is_provided(receipt)) {
            let id = receipt.id.to_string();
            if plan
                .receipt_removal(&id)
                .is_some_and(|removal| removal.is_executable())
            {
                removable.push(receipt.target_id.to_string());
            }
            let artifacts = if receipt.linked_alias.is_some() {
                &plan.linked_aliases
            } else {
                &plan.artifacts
            };
            if let Some(artifact) = artifacts
                .iter()
                .find(|artifact| artifact.installation_ids.contains(&id))
            {
                receipt.status = reviewed_status(receipt.status, artifact.state);
            }
        }
        Ok(removable)
    }

    /// The review state of the native artifact one receipt accounts for, and why it stops a
    /// deletion when it does.
    fn receipt_artifact_review(
        &self,
        resource: &domain::resource::Resource,
        targets: &[HarnessTarget],
        installation: &domain::installation::InstallationReceipt,
    ) -> (DeletionArtifactState, Option<DeletionBlock>) {
        targets
            .iter()
            .find(|target| target.id == installation.target_id)
            .map_or(
                (
                    DeletionArtifactState::Blocked,
                    Some(DeletionBlock::CantInspect),
                ),
                |target| match self.harness_target_gateway.inspect(
                    resource,
                    target,
                    Some(installation),
                ) {
                    Ok(InstallationStatus::InSync) => (DeletionArtifactState::Clean, None),
                    Ok(InstallationStatus::Missing | InstallationStatus::NotInstalled) => {
                        (DeletionArtifactState::Missing, None)
                    }
                    Ok(InstallationStatus::Modified | InstallationStatus::Outdated) => (
                        DeletionArtifactState::Modified,
                        Some(DeletionBlock::ChangedInHarness),
                    ),
                    Ok(InstallationStatus::Blocked) | Err(_) => (
                        DeletionArtifactState::Blocked,
                        Some(DeletionBlock::CantInspect),
                    ),
                },
            )
    }

    /// The Project whose folder holds the copy `installation` accounts for, if any.
    fn receipt_project_id(
        targets: &[HarnessTarget],
        installation: &domain::installation::InstallationReceipt,
    ) -> Option<domain::identifiers::ProjectId> {
        targets
            .iter()
            .find(|target| target.id == installation.target_id)
            .and_then(|target| target.project_id.as_deref())
            .and_then(|id| domain::identifiers::ProjectId::try_new(id).ok())
    }

    /// The alias side of each linked pair as its own artifact: the link at the alias's own
    /// path (never resolved to the copy it points at), authorised by the alias's receipt alone,
    /// and clean only while the link is exactly the reviewed one.
    pub(super) fn linked_alias_artifacts(
        &self,
        resource: &domain::resource::Resource,
        targets: &[HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> Vec<engine::insights::deletion::DeletionArtifactPlan> {
        installations
            .iter()
            .filter(|installation| installation.linked_alias.is_some())
            .map(|alias| {
                let (state, reason) = self.receipt_artifact_review(resource, targets, alias);
                let display_path = alias_path(Path::new(&alias.artifact_root))
                    .to_string_lossy()
                    .into_owned();
                engine::insights::deletion::DeletionArtifactPlan {
                    artifact_id: sha256(format!("linked-alias\0{display_path}").as_bytes()),
                    display_path,
                    harnesses: vec![alias.harness],
                    scopes: vec![alias.scope],
                    installation_ids: vec![alias.id.to_string()],
                    source_ids: Vec::new(),
                    source_paths: Vec::new(),
                    source_aliases: Vec::new(),
                    project_ids: Self::receipt_project_id(targets, alias)
                        .into_iter()
                        .collect(),
                    state,
                    reason,
                    expected_fingerprint: Some(alias.digest.clone()),
                }
            })
            .collect()
    }

    /// The digests of the content Kitling can give back to `resource`'s harness copies: its
    /// recoverable revisions, and what it renders from the Resource as it is now for each copy's
    /// harness (a command delivered to `OpenCode` gains `OpenCode`'s header, so such a copy is
    /// Kitling's, not the person's). A failed read leaves only the Resource as it is now, so
    /// fewer copies count as Kitling's.
    pub(super) fn recoverable_digests(&self, resource: &domain::resource::Resource) -> Vec<String> {
        self.recoverable_content(resource).0
    }

    /// [`Self::recoverable_digests`] and the Library files they were rendered from, which
    /// deletion also compares a copy with apart from invocation fields.
    fn recoverable_content(
        &self,
        resource: &domain::resource::Resource,
    ) -> (
        Vec<String>,
        Option<engine::canonical_bundle::CanonicalBundle>,
    ) {
        let mut digests = self
            .with_index_store(|store| store.recoverable_bundle_digests(&resource.id))
            .unwrap_or_else(|error| {
                tracing::warn!(resource_id = %resource.id, error = %error, "could not read revisions");
                Vec::new()
            });
        let bundle = self.rendering_bundle(resource);
        if let Some(bundle) = &bundle {
            digests.extend(
                resource
                    .sources
                    .iter()
                    .filter_map(|source| rendered_copy_digest(resource, bundle, source)),
            );
        }
        (digests, bundle)
    }

    /// The Library files of `resource` that rendering reads, when it has harness copies to
    /// compare them with. A failed read compares nothing, so fewer copies count as Kitling's.
    pub(super) fn rendering_bundle(
        &self,
        resource: &domain::resource::Resource,
    ) -> Option<engine::canonical_bundle::CanonicalBundle> {
        if resource.sources.is_empty() {
            return None;
        }
        storage::load_resource_files(&self.data_root, resource)
            .inspect_err(|error| {
                tracing::warn!(resource_id = %resource.id, error = %error, "could not read files");
            })
            .ok()
    }

    /// Whether `source`'s copy on disk is Kitling's to remove (its content is recoverable from
    /// the Library), the user's own, missing, or out of reach.
    pub(super) fn source_copy_state(
        &self,
        resource: &domain::resource::Resource,
        source: &NativeSourceRef,
        projects: &[domain::library::Project],
        recoverable: &[String],
    ) -> engine::insights::deletion::DeletionArtifactState {
        let allowed_roots =
            native_source_removal_roots(&self.harness_environment, projects, source);
        source_deletion_view(
            recoverable,
            None,
            resource,
            source,
            &allowed_roots,
            projects,
            &self.harness_environment,
        )
        .state
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn resource_deletion_artifacts(
        &self,
        resource: &domain::resource::Resource,
        projects: &[domain::library::Project],
        targets: &[domain::installation::HarnessTarget],
        installations: &[domain::installation::InstallationReceipt],
    ) -> Vec<engine::insights::deletion::DeletionArtifactPlan> {
        let mut artifacts = Vec::new();
        for installation in installations {
            let (state, reason) = self.receipt_artifact_review(resource, targets, installation);
            let project_id = Self::receipt_project_id(targets, installation);
            let artifact_root = physical_path_or_original(Path::new(&installation.artifact_root))
                .to_string_lossy()
                .into_owned();
            let artifact_id = sha256(artifact_root.as_bytes());
            let expected_fingerprint = physical_receipt_fingerprint(installation)
                .unwrap_or_else(|| installation.digest.clone());
            if let Some(existing) = artifacts.iter_mut().find(
                |artifact: &&mut engine::insights::deletion::DeletionArtifactPlan| {
                    artifact.artifact_id == artifact_id
                },
            ) {
                if existing.expected_fingerprint != Some(expected_fingerprint) {
                    block_disagreeing_artifact(existing);
                }
                merge_deletion_review(existing, state, reason);
                existing.project_ids.extend(project_id);
                existing.harnesses.push(installation.harness);
                existing.scopes.push(installation.scope);
                existing.installation_ids.push(installation.id.to_string());
                continue;
            }
            artifacts.push(engine::insights::deletion::DeletionArtifactPlan {
                artifact_id,
                display_path: artifact_root,
                harnesses: vec![installation.harness],
                scopes: vec![installation.scope],
                installation_ids: vec![installation.id.to_string()],
                source_ids: Vec::new(),
                source_paths: Vec::new(),
                source_aliases: Vec::new(),
                project_ids: project_id.into_iter().collect(),
                state,
                reason,
                expected_fingerprint: Some(expected_fingerprint),
            });
        }
        // A changed copy is described by its own bytes, as a changed source copy is, so deleting
        // it anyway moves exactly what the person was shown to the Trash. A copy that cannot be
        // read that way is blocked.
        for artifact in &mut artifacts {
            if artifact.state != DeletionArtifactState::Modified {
                continue;
            }
            let Some((target, owner)) = installations
                .iter()
                .find(|installation| {
                    installation.linked_alias.is_none()
                        && artifact
                            .installation_ids
                            .iter()
                            .any(|id| *id == installation.id)
                })
                .and_then(|owner| {
                    targets
                        .iter()
                        .find(|target| target.id == owner.target_id)
                        .map(|target| (target, owner))
                })
            else {
                continue;
            };
            if let Ok(fingerprint) = harnesses::workflow::changed_copy_fingerprint(target, owner) {
                artifact.expected_fingerprint = Some(fingerprint);
            } else {
                artifact.state = DeletionArtifactState::Blocked;
                artifact.reason = Some(DeletionBlock::CantInspect);
            }
        }
        let (recoverable, library) = self.recoverable_content(resource);
        for source in &resource.sources {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                resource,
                source,
                &allowed_roots,
                projects,
                &self.harness_environment,
            );
            let artifact_id = sha256(view.artifact_root.to_string_lossy().as_bytes());
            let project_id = source
                .project_id
                .as_deref()
                .and_then(|id| domain::identifiers::ProjectId::try_new(id).ok());
            if let Some(existing) = artifacts.iter_mut().find(
                |artifact: &&mut engine::insights::deletion::DeletionArtifactPlan| {
                    artifact.artifact_id == artifact_id
                },
            ) {
                if existing.expected_fingerprint != view.expected_fingerprint {
                    block_disagreeing_artifact(existing);
                }
                merge_deletion_review(existing, view.state, view.reason);
                existing.project_ids.extend(project_id);
                existing.harnesses.push(source.harness);
                existing.scopes.push(source.scope);
                existing.source_ids.push(source.id.clone());
                existing.source_paths.push(source.logical_path.clone());
                existing
                    .source_aliases
                    .push(tracked_source_alias(source).is_some());
            } else {
                artifacts.push(engine::insights::deletion::DeletionArtifactPlan {
                    artifact_id,
                    display_path: view.artifact_root.to_string_lossy().into_owned(),
                    harnesses: vec![source.harness],
                    scopes: vec![source.scope],
                    installation_ids: Vec::new(),
                    source_ids: vec![source.id.clone()],
                    source_paths: vec![source.logical_path.clone()],
                    source_aliases: vec![tracked_source_alias(source).is_some()],
                    project_ids: project_id.into_iter().collect(),
                    state: view.state,
                    reason: view.reason,
                    expected_fingerprint: view.expected_fingerprint,
                });
            }
        }
        for artifact in &mut artifacts {
            add_compatible_artifact_harnesses(
                &self.harness_environment,
                resource,
                targets,
                artifact,
            );
        }
        artifacts.sort_by(|left, right| left.display_path.cmp(&right.display_path));
        artifacts
    }

    fn read_resource_deletion_metadata(
        store: &LibraryStore,
        resource_id: &ResourceId,
    ) -> Result<ResourceDeletionMetadata, LibraryError> {
        let resource = store.resource(resource_id.as_str())?.ok_or_else(|| {
            LibraryError::Invalid(format!("resource {} was not found", resource_id.as_str()))
        })?;
        let projects = store.projects()?;
        let targets = store.targets()?;
        let installations = store.installations_for_resource(resource_id.as_str())?;
        Ok((resource, projects, targets, installations))
    }

    /// Opening phase shared by availability removal and Resource deletion: the reviewed plan's
    /// age and shape are revalidated, the write session is taken, and the Resource's deletion
    /// metadata is reloaded under it and checked against the reviewed precondition.
    fn begin_reviewed_deletion(
        &self,
        plan_validation: Result<(), engine::insights::deletion::ResourceDeletionPlanError>,
        resource_id: &ResourceId,
        precondition: &domain::lineage::Precondition,
    ) -> Result<(LibraryWriteSession, ResourceDeletionMetadata), SqliteLibraryBackendError> {
        let session = LibraryWriteSession::acquire(&self.data_root)?;
        let metadata = self.review_deletion_locked(plan_validation, resource_id, precondition)?;
        Ok((session, metadata))
    }

    /// The checks of [`Self::begin_reviewed_deletion`] for a caller already holding the write
    /// session.
    fn review_deletion_locked(
        &self,
        plan_validation: Result<(), engine::insights::deletion::ResourceDeletionPlanError>,
        resource_id: &ResourceId,
        precondition: &domain::lineage::Precondition,
    ) -> Result<ResourceDeletionMetadata, SqliteLibraryBackendError> {
        plan_validation.map_err(|error| {
            SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(error)))
        })?;
        let metadata = self.load_resource_deletion_metadata_locked(resource_id)?;
        self.check_resource_precondition_locked(&metadata.0, precondition)?;
        Ok(metadata)
    }

    /// Records the external-effect intent before the first native root is touched.
    pub(super) fn checkpoint_external_effect(
        &self,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::TargetWritten,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::TargetWritten)?;
        Ok(())
    }

    /// Checkpoints a committed metadata publication, or marks the operation as requiring
    /// recovery when the publication failed after native effects.
    pub(super) fn record_deletion_metadata<E>(
        &self,
        operation: &OperationContext,
        publication: Result<impl Sized, E>,
    ) -> Result<(), SqliteLibraryBackendError>
    where
        E: std::fmt::Display + Into<SqliteLibraryBackendError>,
    {
        if let Err(error) = publication {
            self.require_operation_recovery(operation, &error.to_string());
            return Err(error.into());
        }
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::ReceiptRecorded,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn remove_availability(
        &self,
        plan: &AvailabilityRemovalPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let (_session, (resource, projects, targets, installations)) = self
            .begin_reviewed_deletion(
                plan.validate(
                    Utc::now().timestamp_millis(),
                    engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS,
                ),
                &plan.resource_id,
                &plan.precondition,
            )?;
        let current_artifact = self
            .resource_deletion_artifacts(&resource, &projects, &targets, &installations)
            .into_iter()
            .chain(self.linked_alias_artifacts(&resource, &targets, &installations))
            .find(|artifact| artifact.artifact_id == plan.artifact.artifact_id)
            .ok_or_else(|| {
                SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "availability changed after removal was prepared".to_owned(),
                ))
            })?;
        if current_artifact != plan.artifact {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "availability changed after removal was prepared".to_owned(),
            )));
        }

        let selected_receipts = installations
            .iter()
            .filter(|installation| {
                plan.artifact
                    .installation_ids
                    .iter()
                    .any(|id| *id == installation.id)
            })
            .cloned()
            .collect::<Vec<_>>();
        let selected_sources = resource
            .sources
            .iter()
            .filter(|source| plan.artifact.source_ids.contains(&source.id))
            .cloned()
            .collect::<Vec<_>>();
        if selected_receipts.len() != plan.artifact.installation_ids.len()
            || selected_sources.len() != plan.artifact.source_ids.len()
        {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "availability contributors changed after removal was prepared".to_owned(),
            )));
        }

        let (recoverable, library) = self.recoverable_content(&resource);
        let mut source_alias_removals = Vec::new();
        for source in &selected_sources {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, &projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                &resource,
                source,
                &allowed_roots,
                &projects,
                &self.harness_environment,
            );
            source_alias_removals.extend(reviewed_source_alias_removal(
                &plan.artifact,
                source,
                &allowed_roots,
                view.alias_target(),
                "availability removal",
            )?);
        }

        let source_removal = selected_sources.iter().find_map(|source| {
            let allowed_roots =
                native_source_removal_roots(&self.harness_environment, &projects, source);
            let view = source_deletion_view(
                &recoverable,
                library.as_ref(),
                &resource,
                source,
                &allowed_roots,
                &projects,
                &self.harness_environment,
            );
            matches!(
                view.state,
                engine::insights::deletion::DeletionArtifactState::Clean
            )
            .then_some((view.target?, view.installation?))
        });
        let mut receipt_removals = selected_receipts
            .iter()
            .filter(|installation| installation.linked_alias.is_some())
            .filter_map(|installation| {
                targets
                    .iter()
                    .find(|target| target.id == installation.target_id)
                    .cloned()
                    .map(|target| (target, installation.clone()))
            })
            .collect::<Vec<_>>();
        if let Some(installation) = selected_receipts
            .iter()
            .find(|installation| installation.linked_alias.is_none())
            && let Some(target) = targets
                .iter()
                .find(|target| target.id == installation.target_id)
        {
            receipt_removals.push((target.clone(), installation.clone()));
        }
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
        ) && source_removal.is_none()
            && receipt_removals.is_empty()
            && source_alias_removals.is_empty()
        {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "availability removal target is unavailable".to_owned(),
            )));
        }

        self.checkpoint_external_effect(operation)?;
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
        ) {
            if !receipt_removals.is_empty() {
                for (target, installation) in &receipt_removals {
                    self.harness_target_gateway.remove(target, installation)?;
                }
            } else if let Some((target, installation)) = source_removal {
                harnesses::workflow::remove_installation(&target, &installation)?;
            }
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        if matches!(
            plan.artifact.state,
            engine::insights::deletion::DeletionArtifactState::Clean
                | engine::insights::deletion::DeletionArtifactState::Missing
        ) {
            remove_source_aliases(&source_alias_removals)?;
        }

        let metadata_result = self.with_authoritative_index_store_locked(|store| {
            // Publication re-verifies changed canonical bundles; no entrypoint content is needed.
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let resource = snapshot
                .resources
                .iter_mut()
                .find(|resource| resource.id == plan.resource_id.as_str())
                .ok_or_else(|| {
                    LibraryError::Invalid("availability Resource is missing".to_owned())
                })?;
            if plan
                .precondition
                .bundle_digest()
                .is_none_or(|expected| *expected != resource.bundle_digest)
            {
                return Err(LibraryError::Conflict(
                    "resource changed while availability was being removed".to_owned(),
                ));
            }
            for expected in &selected_receipts {
                let current = snapshot
                    .installation_receipts
                    .iter()
                    .find(|installation| installation.id == expected.id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "installation receipt {} disappeared during removal",
                            expected.id
                        ))
                    })?;
                if !current.receipt_matches(expected) {
                    return Err(LibraryError::Conflict(format!(
                        "installation receipt {} changed during removal",
                        expected.id
                    )));
                }
            }
            snapshot.installation_receipts.retain(|installation| {
                !plan
                    .artifact
                    .installation_ids
                    .iter()
                    .any(|id| *id == installation.id)
            });
            // Kitling took these copies away, so nothing is missing: their records go. Only a
            // copy still on disk (one this removal left alone) or a Project's last copy stays,
            // as Missing: a Project's keeps the Resource that Project's (`resource_is_global`,
            // project trust).
            let copy_is_gone = matches!(
                plan.artifact.state,
                engine::insights::deletion::DeletionArtifactState::Clean
                    | engine::insights::deletion::DeletionArtifactState::Missing
            );
            let mut source_changes = Vec::new();
            let mut forgotten = Vec::new();
            for expected in &selected_sources {
                let current = resource
                    .sources
                    .iter()
                    .find(|source| source.id == expected.id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "native source {} disappeared during removal",
                            expected.id
                        ))
                    })?;
                if current != expected {
                    return Err(LibraryError::Conflict(format!(
                        "native source {} changed during removal",
                        expected.id
                    )));
                }
                let projects_last_copy = expected.scope == domain::resource::Scope::Project
                    && !resource.sources.iter().any(|other| {
                        other.project_id == expected.project_id
                            && !selected_sources
                                .iter()
                                .any(|selected| selected.id == other.id)
                    });
                if copy_is_gone && !projects_last_copy {
                    forgotten.push(expected.id.as_str());
                } else if current.status != SourceStatus::Missing {
                    source_changes.push((expected.id.as_str(), SourceStatus::Missing));
                }
            }
            if !source_changes.is_empty() || !forgotten.is_empty() {
                for source_id in forgotten {
                    resource
                        .remove_source(source_id)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                }
                let transition = resource
                    .transition_source_statuses(
                        source_changes,
                        Some(storage::utc_timestamp(Utc::now())),
                    )
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                let (next_resource, effect) = transition.into_parts();
                if effect.is_some() {
                    return Err(LibraryError::Invalid(
                        "source status transition changed Target artifact inputs".to_owned(),
                    ));
                }
                *resource = next_resource;
            }
            snapshot.history.insert(
                0,
                availability_removal_history(
                    operation,
                    plan,
                    &resource.name,
                    selected_receipts.first().map(|receipt| &receipt.target_id),
                ),
            );
            // Only this Resource's metadata changed: the rest of the Library is published as
            // stored, without verifying every other Resource's files again.
            store.publish_authoritative_resource(
                &snapshot,
                plan.resource_id.as_str(),
                &format!("availability-removal-{}", operation.ledger_id()),
            )
        });
        self.record_deletion_metadata(operation, metadata_result)?;
        Ok(MutationOutcome::AvailabilityRemoved {
            resource_id: plan.resource_id.clone(),
            affected_harnesses: plan.artifact.harnesses.clone(),
        })
    }

    /// Checks the reviewed `plan` under the write session the caller holds: its age and shape,
    /// the Resource's version, and every native artifact against what was reviewed. Removes
    /// nothing; [`Self::remove_prepared_natives`] does.
    #[allow(clippy::too_many_lines)]
    fn prepare_resource_deletion_locked(
        &self,
        plan: &ResourceDeletionPlan,
    ) -> Result<PreparedDeletion, SqliteLibraryBackendError> {
        let (resource, projects, targets, installations) = self.review_deletion_locked(
            plan.validate(
                Utc::now().timestamp_millis(),
                engine::insights::deletion::DEFAULT_DELETION_PLAN_MAX_AGE_MS,
            ),
            &plan.resource_id,
            &plan.precondition,
        )?;

        // Kitling's own delivery adopted back by mistake leaves without its sources: they are
        // another Resource's delivered copy (or Kitling's plugin folder), so only the metadata
        // that tracked them goes. Only such an echo may be deleted by a plan without them.
        let (recoverable, library) = self.recoverable_content(&resource);
        let detach_sources = !resource.sources.is_empty()
            && plan
                .artifacts
                .iter()
                .all(|artifact| artifact.source_ids.is_empty())
            && self.is_own_delivery_echo(&resource)?;
        let source_views = resource
            .sources
            .iter()
            .filter(|_| !detach_sources)
            .map(|source| {
                let allowed_roots =
                    native_source_removal_roots(&self.harness_environment, &projects, source);
                let view = source_deletion_view(
                    &recoverable,
                    library.as_ref(),
                    &resource,
                    source,
                    &allowed_roots,
                    &projects,
                    &self.harness_environment,
                );
                (source, allowed_roots, view)
            })
            .collect::<Vec<_>>();
        // Receipts grouped by physical artifact root, in first-seen order.
        let mut grouped = Vec::<(String, Vec<domain::installation::InstallationReceipt>)>::new();
        let mut group_index = HashMap::<String, usize>::new();
        for installation in installations {
            let artifact_root = physical_path_or_original(Path::new(&installation.artifact_root))
                .to_string_lossy()
                .into_owned();
            match group_index.entry(artifact_root) {
                Entry::Occupied(entry) => grouped[*entry.get()].1.push(installation),
                Entry::Vacant(entry) => {
                    grouped.push((entry.key().clone(), vec![installation]));
                    entry.insert(grouped.len() - 1);
                }
            }
        }
        let mut actual_roots = grouped
            .iter()
            .map(|(artifact_root, _)| artifact_root.clone())
            .collect::<HashSet<_>>();
        for (_, _, view) in &source_views {
            actual_roots.insert(view.artifact_root.to_string_lossy().into_owned());
        }
        if actual_roots.len() != plan.artifacts.len() {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                "native artifacts changed after deletion was prepared".to_owned(),
            )));
        }

        let mut removed_roots = HashSet::with_capacity(actual_roots.len());
        let mut receipt_removals =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        let mut source_removals =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        let mut source_alias_removals = Vec::<(PathBuf, PathBuf, PathBuf)>::new();
        // Copies that changed in a harness and that the person confirmed deleting anyway: each
        // goes to the Trash with the fingerprint the plan recorded, and the links of a linked
        // pair that lead to one leave without their own content check.
        let mut trash_moves = Vec::<(
            HarnessTarget,
            domain::installation::InstallationReceipt,
            String,
        )>::new();
        let mut changed_copy_links =
            Vec::<(HarnessTarget, domain::installation::InstallationReceipt)>::new();
        for (artifact_root, receipts) in &grouped {
            let artifact_id = sha256(artifact_root.as_bytes());
            let planned = plan
                .artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == artifact_id)
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native artifact changed after deletion was prepared".to_owned(),
                    ))
                })?;
            let receipt_fingerprint = physical_receipt_fingerprint(&receipts[0])
                .unwrap_or_else(|| receipts[0].digest.clone());
            if planned.display_path != *artifact_root {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "native artifact fingerprint changed after deletion was prepared".to_owned(),
                )));
            }
            if receipts
                .iter()
                .filter_map(physical_receipt_fingerprint)
                .any(|fingerprint| fingerprint != receipt_fingerprint)
            {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                    "multiple installation receipts disagree about one native artifact".to_owned(),
                )));
            }
            let artifact_path = Path::new(artifact_root);
            let artifact_exists = match fs::symlink_metadata(artifact_path) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => {
                    return Err(SqliteLibraryBackendError::Authoring(
                        storage::authoring::AuthoringError::Io {
                            operation: "inspect resource deletion artifact",
                            path: artifact_path.to_path_buf(),
                            source: error,
                        },
                    ));
                }
            };
            if artifact_exists {
                if matches!(
                    planned.state,
                    engine::insights::deletion::DeletionArtifactState::Missing
                ) {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "native artifact appeared after deletion was prepared".to_owned(),
                    )));
                }
                let confirmed_change = planned.state == DeletionArtifactState::ConfirmedChanged;
                if !confirmed_change
                    && planned.expected_fingerprint.as_deref() != Some(receipt_fingerprint.as_str())
                {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native artifact fingerprint changed after deletion was prepared"
                            .to_owned(),
                    )));
                }
                let mut aliases = Vec::new();
                for receipt in receipts
                    .iter()
                    .filter(|receipt| receipt.linked_alias.is_some())
                {
                    let alias_target = targets
                        .iter()
                        .find(|target| target.id == receipt.target_id)
                        .ok_or_else(|| {
                            SqliteLibraryBackendError::Index(LibraryError::Invalid(
                                "linked alias target is no longer available".to_owned(),
                            ))
                        })?;
                    aliases.push((alias_target.clone(), (*receipt).clone()));
                }
                let owner = receipts
                    .iter()
                    .find(|receipt| receipt.linked_alias.is_none())
                    .ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "linked installation has no regular owner".to_owned(),
                        ))
                    })?;
                let owner_target = targets
                    .iter()
                    .find(|target| target.id == owner.target_id)
                    .ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "linked owner target is no longer available".to_owned(),
                        ))
                    })?;
                if confirmed_change {
                    // The first verification: the copy still holds the changed bytes the person
                    // confirmed, or nothing of the Resource is removed.
                    let current =
                        harnesses::workflow::changed_copy_fingerprint(owner_target, owner).ok();
                    let Some(expected) = planned
                        .expected_fingerprint
                        .clone()
                        .filter(|expected| current.as_ref() == Some(expected))
                    else {
                        return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                            "native artifact changed after deletion was prepared".to_owned(),
                        )));
                    };
                    changed_copy_links.extend(aliases);
                    trash_moves.push((owner_target.clone(), (*owner).clone(), expected));
                } else {
                    receipt_removals.extend(aliases);
                    receipt_removals.push((owner_target.clone(), (*owner).clone()));
                }
            }
            removed_roots.insert(artifact_root.clone());
        }

        for (source, allowed_roots, view) in &source_views {
            let allowed_roots = allowed_roots.as_slice();
            let artifact_root = view.artifact_root.to_string_lossy().into_owned();
            let artifact_id = sha256(artifact_root.as_bytes());
            let planned = plan
                .artifacts
                .iter()
                .find(|artifact| artifact.artifact_id == artifact_id)
                .ok_or_else(|| {
                    SqliteLibraryBackendError::Index(LibraryError::Conflict(
                        "native source changed after deletion was prepared".to_owned(),
                    ))
                })?;
            // A confirmed changed copy must still be the change the plan recorded: the view's
            // fingerprint is the copy's bytes now.
            let states_agree = match planned.state {
                DeletionArtifactState::Clean | DeletionArtifactState::Missing => true,
                DeletionArtifactState::ConfirmedChanged => {
                    view.state == DeletionArtifactState::Modified
                }
                DeletionArtifactState::Modified | DeletionArtifactState::Blocked => false,
            };
            if planned.display_path != artifact_root
                || planned.expected_fingerprint != view.expected_fingerprint
                || !states_agree
            {
                return Err(SqliteLibraryBackendError::Index(LibraryError::Conflict(
                    "native source changed after deletion was prepared".to_owned(),
                )));
            }
            source_alias_removals.extend(reviewed_source_alias_removal(
                planned,
                source,
                allowed_roots,
                view.alias_target(),
                "deletion",
            )?);
            if removed_roots.contains(&artifact_root) {
                continue;
            }
            match view.state {
                engine::insights::deletion::DeletionArtifactState::Missing => {}
                // A link to files outside Kitling's folders: the link alone leaves, above.
                engine::insights::deletion::DeletionArtifactState::Clean
                    if view.link_only_target.is_some() => {}
                engine::insights::deletion::DeletionArtifactState::Clean => {
                    let target = view.target.as_ref().ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "native source target is unavailable".to_owned(),
                        ))
                    })?;
                    let installation = view.installation.as_ref().ok_or_else(|| {
                        SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "native source fingerprint is unavailable".to_owned(),
                        ))
                    })?;
                    source_removals.push((target.clone(), installation.clone()));
                }
                engine::insights::deletion::DeletionArtifactState::Modified
                    if planned.state == DeletionArtifactState::ConfirmedChanged =>
                {
                    let (Some(target), Some(installation), Some(expected)) = (
                        view.target.as_ref(),
                        view.installation.as_ref(),
                        view.expected_fingerprint.as_ref(),
                    ) else {
                        return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                            "changed native source is unavailable".to_owned(),
                        )));
                    };
                    trash_moves.push((target.clone(), installation.clone(), expected.clone()));
                }
                engine::insights::deletion::DeletionArtifactState::Modified
                | engine::insights::deletion::DeletionArtifactState::ConfirmedChanged
                | engine::insights::deletion::DeletionArtifactState::Blocked => {
                    return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                        "native source is not safe to remove".to_owned(),
                    )));
                }
            }
            removed_roots.insert(artifact_root);
        }

        if !trash_moves.is_empty() && !self.trash.is_available() {
            return Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(
                "there is no Trash to move the changed copies to on this system".to_owned(),
            )));
        }
        Ok(PreparedDeletion {
            bundle_digest: resource.bundle_digest.as_str().to_owned(),
            trash_moves,
            receipt_removals,
            source_removals,
            changed_copy_links,
            source_alias_removals,
        })
    }

    /// Removes a prepared deletion's native artifacts. Changed copies go first: a Trash move
    /// that fails leaves every copy in place.
    fn remove_prepared_natives(
        &self,
        prepared: &PreparedDeletion,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, installation, expected) in &prepared.trash_moves {
            harnesses::workflow::trash_changed_copy(target, installation, expected, |path| {
                self.trash.move_item(path)
            })?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, installation) in &prepared.receipt_removals {
            self.harness_target_gateway.remove(target, installation)?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, installation) in &prepared.source_removals {
            harnesses::workflow::remove_installation(target, installation)?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::NativeArtifactRemoved)?;
        }
        for (target, receipt) in &prepared.changed_copy_links {
            harnesses::linked_delivery::remove_link_to_changed_copy(target, receipt)?;
        }
        remove_source_aliases(&prepared.source_alias_removals)?;
        Ok(())
    }

    pub(super) fn delete_resource(
        &self,
        plan: &ResourceDeletionPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        let prepared = self.prepare_resource_deletion_locked(plan)?;
        // Persist the external-effect intent before touching the first native root. If a later
        // adapter call fails (or the process crashes), the mutation is already past the safe
        // terminal-failure checkpoint and recovery can inspect the bounded operation details.
        self.checkpoint_external_effect(operation)?;
        self.remove_prepared_natives(&prepared)?;
        self.record_deletion_metadata(
            operation,
            session.remove_canonical_resource(plan.resource_id.as_str(), &prepared.bundle_digest),
        )?;
        Ok(MutationOutcome::ResourceDeleted {
            resource_id: plan.resource_id.clone(),
            native_artifact_count: prepared.native_artifact_count(),
        })
    }

    /// [`engine::mutations::LibraryMutation::DeleteResources`]: the Resources of `plans`, under
    /// one admission and one write session, each recorded as its own `delete-resource`
    /// operation so recovery reads it as a lone deletion, in the order the module docs give
    /// (every Resource checked and its copies moved aside; each folder flushed once; every copy
    /// checked again; the copies of Resources that changed put back; then the rest deleted and
    /// published together). A failure that belongs to one Resource (it changed since its plan,
    /// or its plan is too old) skips it, left as it was with its operation `Failed`; a failure
    /// of the whole run (I/O, storage, recovery) stops it, and nothing is deleted after it. A
    /// Resource with a changed copy the person confirmed (it goes to the Trash) is deleted on
    /// its own after the rest. With none deleted, the stop's error, or else the first skip's,
    /// is the mutation's. `written` are the harness folders its plans name, read before it
    /// applies.
    pub(super) fn delete_resources(
        &mut self,
        library: &engine::ids::LibraryId,
        plans: &[ResourceDeletionPlan],
        written: Vec<std::path::PathBuf>,
        operation: &OperationContext,
    ) -> Result<
        engine::applications::OperationResult<engine::applications::MutationExecution>,
        SqliteLibraryBackendError,
    > {
        use engine::applications::{MutationExecution, OperationResult};
        let _span = tracing::info_span!(
            "library.delete_resources",
            library_id = %library,
            generation = operation.generation().get(),
            resources = plans.len(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let admission = self.acquire_admission()?;
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        let mut run = RunEnd::default();
        // A Trash move can't be put back, so a Resource that makes one never waits in the run.
        let (trashed, batched): (Vec<_>, Vec<_>) = plans
            .iter()
            .enumerate()
            .partition(|(_, plan)| goes_to_trash(plan));
        self.delete_in_run(batched, &mut run, operation);
        for (index, plan) in trashed {
            // Only closing the Library cancels: what already went is still published.
            if run.stopped.is_some() || operation.is_cancelled() {
                break;
            }
            let step = operation.ledger_step();
            match self.remove_deletion_step(&step, plan) {
                Ok(prepared) => run.deleted.push(RunMember {
                    index,
                    step,
                    plan,
                    prepared,
                }),
                Err(error) => run.fail(index, &plan.resource_id, error),
            }
        }
        run.deleted.sort_by_key(|member| member.index);
        if !run.deleted.is_empty() {
            let removals = run
                .deleted
                .iter()
                .map(|member| {
                    (
                        member.plan.resource_id.as_str(),
                        member.prepared.bundle_digest.as_str(),
                    )
                })
                .collect::<Vec<_>>();
            if let Err(error) = session.remove_canonical_resources(&removals) {
                let message = error.to_string();
                for member in &run.deleted {
                    self.require_operation_recovery(&member.step, &message);
                }
                return Err(error.into());
            }
            for member in &run.deleted {
                self.record_deletion_metadata(
                    &member.step,
                    Ok::<(), SqliteLibraryBackendError>(()),
                )?;
            }
        }
        drop(session);
        self.own_harness_writes
            .record(written, std::time::Instant::now());
        if run.deleted.is_empty() {
            return run.into_error().map_or(Ok(OperationResult::Cancelled), Err);
        }
        let indexed_model = self.indexed_read_model()?;
        self.ensure_catalog_runtime_evidence();
        for member in &run.deleted {
            self.with_index_store(|store| {
                store
                    .update_operation(
                        member.step.ledger_id(),
                        OperationLedgerState::Complete,
                        None,
                    )
                    .map(|_| ())
            })?;
        }
        drop(admission);
        let read_model = super::resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
        );
        Ok(OperationResult::Completed(MutationExecution {
            read_model,
            outcome: run.outcome(),
        }))
    }

    /// Steps 1 to 5 of a Delete run (module docs) for `members`, none of which sends a copy to
    /// the Trash: what each Resource came to is recorded in `run`.
    fn delete_in_run<'a>(
        &self,
        members: Vec<(usize, &'a ResourceDeletionPlan)>,
        run: &mut RunEnd<'a>,
        operation: &OperationContext,
    ) {
        // 1. Each Resource checked, its intent recorded, its copies moved aside unflushed. Its
        //    linked aliases stay in place.
        let mut taken = Vec::new();
        let mut aside = Vec::new();
        for (index, plan) in members {
            if run.stopped.is_some() || operation.is_cancelled() {
                break;
            }
            match self.take_run_member(index, plan, operation) {
                Ok(member) => taken.push(member),
                Err(untaken) => match *untaken {
                    Untaken::Untouched(error) => run.fail(index, &plan.resource_id, error),
                    Untaken::Aside(member, quarantined, error) => {
                        let message = error.to_string();
                        run.fail(index, &plan.resource_id, error);
                        aside.push((*member, quarantined, message));
                    }
                },
            }
        }
        if run.stopped.is_some() {
            self.put_back_after_stop(aside, taken, run);
            return;
        }
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunQuarantined);

        // 2. Each folder flushed once.
        let (members, quarantines): (Vec<_>, Vec<_>) = taken.into_iter().unzip();
        let counts = quarantines.iter().map(Vec::len).collect::<Vec<_>>();
        let flushed = match harnesses::filesystem::flush_quarantines(
            quarantines.into_iter().flatten().collect(),
        ) {
            Ok(flushed) => regroup(flushed, &counts),
            Err(failed) => {
                if let Some(first) = members.first() {
                    run.stop(&first.plan.resource_id, failed.error.into());
                }
                let taken = members
                    .into_iter()
                    .zip(regroup(failed.artifacts, &counts))
                    .collect();
                self.put_back_after_stop(aside, taken, run);
                return;
            }
        };
        #[cfg(test)]
        {
            self.run_copy_sync_hook(super::CopySyncHookPoint::RunFlushed);
            self.maybe_crash(FailurePoint::RunFlushed);
        }

        // 3. Every copy checked again, before anything is deleted or unlinked.
        let mut ready = Vec::with_capacity(members.len());
        for (member, flushed) in members.into_iter().zip(flushed) {
            match flushed.iter().try_for_each(FlushedQuarantine::check) {
                Ok(()) => ready.push((member, flushed)),
                Err(error) => {
                    let error = SqliteLibraryBackendError::from(error);
                    let message = error.to_string();
                    run.fail(member.index, &member.plan.resource_id, error);
                    aside.push((member, unflushed(flushed), message));
                }
            }
        }
        if run.stopped.is_some() {
            let ready = ready
                .into_iter()
                .map(|(member, flushed)| (member, unflushed(flushed)))
                .collect();
            self.put_back_after_stop(aside, ready, run);
            return;
        }

        // 4. The copies of every Resource skipped once its copies were aside go back.
        self.put_back(aside, run);
        if run.stopped.is_some() {
            let ready = ready
                .into_iter()
                .map(|(member, flushed)| (member, unflushed(flushed)))
                .collect();
            self.put_back_after_stop(Vec::new(), ready, run);
            return;
        }

        // 5. The rest, in order: linked aliases unlinked first, then the copies deleted.
        let mut ready = ready.into_iter();
        while let Some((member, flushed)) = ready.next() {
            if let Err(error) = member.finish(flushed) {
                let message = error.to_string();
                self.require_operation_recovery(&member.step, &message);
                run.stop(
                    &member.plan.resource_id,
                    SqliteLibraryBackendError::RecoveryRequired {
                        operation_id: member.step.ledger_id().to_owned(),
                        message,
                    },
                );
                let rest = ready
                    .map(|(member, flushed)| (member, unflushed(flushed)))
                    .collect();
                self.put_back_after_stop(Vec::new(), rest, run);
                return;
            }
            run.deleted.push(member);
        }
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunDeleted);
    }

    /// Step 1 for one Resource: its plan checked under the run's write session and its linked
    /// aliases checked (they stay in place), its intent recorded (`TargetWritten`), and its
    /// copies moved aside, unflushed.
    fn take_run_member<'a>(
        &self,
        index: usize,
        plan: &'a ResourceDeletionPlan,
        operation: &OperationContext,
    ) -> Result<(RunMember<'a>, Vec<QuarantinedArtifact>), Box<Untaken<'a>>> {
        let untouched = |error| Box::new(Untaken::Untouched(error));
        let step = operation.ledger_step();
        let (kind, details) = super::recovery::deletion_ledger_details(plan).map_err(untouched)?;
        self.begin_admitted_operation_locked(&step, kind, &details)
            .map_err(untouched)?;
        let checked = self
            .prepare_resource_deletion_locked(plan)
            .and_then(|prepared| {
                self.check_linked_aliases(&prepared)?;
                // As a lone deletion: the intent is durable before the first copy moves.
                self.checkpoint_external_effect(&step)?;
                Ok(prepared)
            });
        let prepared = match checked {
            Ok(prepared) => prepared,
            Err(error) => {
                self.fail_operation_ledger(step.ledger_id(), &error.to_string());
                return Err(untouched(error));
            }
        };
        let member = RunMember {
            index,
            step,
            plan,
            prepared,
        };
        let mut quarantined = Vec::new();
        #[cfg(test)]
        if let Err(error) = self.maybe_inject_io_failure(FailurePoint::RunQuarantineIo(index)) {
            return Err(Box::new(Untaken::Aside(
                Box::new(member),
                quarantined,
                error,
            )));
        }
        match member.prepared.quarantine_copies(&mut quarantined) {
            Ok(()) => Ok((member, quarantined)),
            Err(error) => Err(Box::new(Untaken::Aside(
                Box::new(member),
                quarantined,
                error,
            ))),
        }
    }

    /// Every linked alias of a prepared deletion still leads to its owner as Kitling wrote it
    /// (or is already gone): it stays in place until the run deletes its owner.
    fn check_linked_aliases(
        &self,
        prepared: &PreparedDeletion,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in prepared.linked_aliases() {
            match harnesses::linked_delivery::inspect_linked_installation(
                target,
                &self.harness_environment,
                receipt,
            )? {
                harnesses::workflow::TargetObservation::InSync
                | harnesses::workflow::TargetObservation::Missing => {}
                harnesses::workflow::TargetObservation::Modified => {
                    return Err(SqliteLibraryBackendError::Harness(
                        harnesses::error::HarnessError::TargetChanged(PathBuf::from(
                            &receipt.artifact_root,
                        )),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Step 4: puts every copy of `aside` back under its own name (each renamed back, then each
    /// folder flushed once) and records each Resource's deletion `Failed` with its message. A
    /// Resource whose copies can't all be proven back is left for recovery and stops the run.
    fn put_back(&self, aside: Vec<Aside<'_>>, run: &mut RunEnd<'_>) {
        if aside.is_empty() {
            return;
        }
        let counts = aside
            .iter()
            .map(|(_, quarantined, _)| quarantined.len())
            .collect::<Vec<_>>();
        let (members, quarantines): (Vec<_>, Vec<_>) = aside
            .into_iter()
            .map(|(member, quarantined, message)| ((member, message), quarantined))
            .unzip();
        let renamed =
            harnesses::filesystem::rename_back(quarantines.into_iter().flatten().collect());
        #[cfg(test)]
        self.maybe_crash(FailurePoint::RunRenamedBack);
        let back = match renamed.flush() {
            Ok(()) => vec![true; counts.iter().sum()],
            Err(failed) => {
                tracing::warn!(error = %failed.error, "a deleted Resource's copy could not be put back");
                failed.back
            }
        };
        for ((member, message), back) in members.into_iter().zip(regroup(back, &counts)) {
            if back.iter().all(|back| *back) {
                // The flushed renames back prove its copies whole under their own names, and
                // its linked aliases were never touched: nothing of it was removed.
                self.record_put_back(&member.step, &message);
            } else {
                let message = format!("{message}; its copies could not all be put back");
                self.require_operation_recovery(&member.step, &message);
                run.stop(
                    &member.plan.resource_id,
                    SqliteLibraryBackendError::RecoveryRequired {
                        operation_id: member.step.ledger_id().to_owned(),
                        message,
                    },
                );
            }
        }
    }

    /// The run stopped: the copies of `aside` and of `taken` go back, `taken`'s deletions
    /// recorded failed for the stop.
    fn put_back_after_stop<'a>(
        &self,
        mut aside: Vec<Aside<'a>>,
        taken: Vec<(RunMember<'a>, Vec<QuarantinedArtifact>)>,
        run: &mut RunEnd<'a>,
    ) {
        let stop = run.stopped.as_ref().map_or_else(String::new, |(_, error)| {
            format!("the deletion run stopped before it: {error}")
        });
        aside.extend(
            taken
                .into_iter()
                .map(|(member, quarantined)| (member, quarantined, stop.clone())),
        );
        self.put_back(aside, run);
    }

    /// Records that the deletion `step` removed nothing: its copies are back under their own
    /// names, flushed.
    fn record_put_back(&self, step: &OperationContext, message: &str) {
        if let Err(error) = self.with_index_store(|store| {
            store
                .update_operation(
                    step.ledger_id(),
                    OperationLedgerState::Failed,
                    Some(message),
                )
                .map(|_| ())
        }) {
            tracing::error!(
                operation_id = step.ledger_id(),
                error = %error,
                original_error = message,
                "operation ledger could not record a deletion put back"
            );
        }
    }

    /// A Resource of a deletion run that sends a changed copy to the Trash, deleted on its own
    /// after the run's other Resources and recorded as its own `delete-resource` operation
    /// `step`: checked, then its native artifacts removed as a lone deletion removes them. Its
    /// Library metadata stays for the run's publication. A failure is recorded on its
    /// operation, as a lone deletion's is.
    fn remove_deletion_step(
        &self,
        step: &OperationContext,
        plan: &ResourceDeletionPlan,
    ) -> Result<PreparedDeletion, SqliteLibraryBackendError> {
        let (kind, details) = super::recovery::deletion_ledger_details(plan)?;
        self.begin_admitted_operation_locked(step, kind, &details)?;
        let result = self
            .prepare_resource_deletion_locked(plan)
            .and_then(|prepared| {
                // As a lone deletion: the intent is durable before the first native root changes.
                self.checkpoint_external_effect(step)?;
                self.remove_prepared_natives(&prepared)?;
                Ok(prepared)
            });
        if let Err(error) = &result {
            let message = error.to_string();
            if self.fail_operation_ledger(step.ledger_id(), &message)
                == Some(OperationLedgerState::RecoveryRequired)
            {
                return Err(SqliteLibraryBackendError::RecoveryRequired {
                    operation_id: step.ledger_id().to_owned(),
                    message,
                });
            }
        }
        result
    }
}

/// The history entry an availability removal publishes, named after its operation: recovery
/// reads it as proof that the removal's publication committed (`recovery::removal_committed`).
pub(super) fn availability_removal_history(
    operation: &OperationContext,
    plan: &AvailabilityRemovalPlan,
    resource_name: &str,
    target_id: Option<&domain::identifiers::TargetId>,
) -> domain::library::HistoryEntry {
    let harnesses = plan
        .artifact
        .harnesses
        .iter()
        .map(|harness| harnesses::spec::display_name(*harness))
        .collect::<Vec<_>>()
        .join(", ");
    domain::library::HistoryEntry {
        id: format!("availability-removal-{}", operation.ledger_id()),
        resource_id: plan.resource_id.to_string(),
        target_id: target_id.map_or_else(|| "availability".to_owned(), ToString::to_string),
        action: domain::installation::ChangeKind::Remove,
        path: plan.artifact.display_path.clone(),
        timestamp: storage::utc_timestamp(Utc::now()),
        summary: format!("Removed {resource_name} from {harnesses}"),
    }
}

/// A reviewed Resource deletion checked under the write session: what its removal takes out of
/// the harness folders, and the bundle digest its publication removes.
struct PreparedDeletion {
    bundle_digest: String,
    /// Copies that changed in a harness and that the person confirmed deleting anyway: each
    /// goes to the Trash with the fingerprint the plan recorded.
    trash_moves: Vec<(
        HarnessTarget,
        domain::installation::InstallationReceipt,
        String,
    )>,
    receipt_removals: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    source_removals: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    /// The links of a linked pair that lead to a changed copy, which leave without their own
    /// content check.
    changed_copy_links: Vec<(HarnessTarget, domain::installation::InstallationReceipt)>,
    source_alias_removals: Vec<(PathBuf, PathBuf, PathBuf)>,
}

impl PreparedDeletion {
    /// The native artifacts its removal takes out. A Target reading another's copy through its
    /// Project folder removes nothing.
    fn native_artifact_count(&self) -> usize {
        self.receipt_removals
            .iter()
            .filter(|(_, installation)| {
                !installation
                    .linked_alias
                    .as_ref()
                    .is_some_and(|link| link.through_folder)
            })
            .count()
            + self.source_removals.len()
            + self.trash_moves.len()
    }

    /// Its linked aliases: links to one of its own copies, which leave before it.
    fn linked_aliases(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.receipt_removals
            .iter()
            .filter(|(_, receipt)| receipt.linked_alias.is_some())
    }

    /// The copies Kitling wrote that it removes (never a linked alias).
    fn owner_receipts(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.receipt_removals
            .iter()
            .filter(|(_, receipt)| receipt.linked_alias.is_none())
    }

    /// Every copy it removes, each with the Target and receipt it is checked against: the
    /// copies Kitling wrote, then the Resource's own native sources. A run moves them aside in
    /// this order.
    fn copies(
        &self,
    ) -> impl Iterator<Item = &(HarnessTarget, domain::installation::InstallationReceipt)> {
        self.owner_receipts().chain(&self.source_removals)
    }

    /// Moves each of its copies aside, checked against its receipt, unflushed, into
    /// `quarantined` in [`Self::copies`] order.
    fn quarantine_copies(
        &self,
        quarantined: &mut Vec<QuarantinedArtifact>,
    ) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in self.owner_receipts() {
            quarantined.push(harnesses::workflow::quarantine_installation(
                target, receipt,
            )?);
        }
        for (target, copy) in &self.source_removals {
            quarantined.push(harnesses::workflow::quarantine_copy(target, copy)?);
        }
        Ok(())
    }
}

/// Whether deleting with `plan` sends a changed copy the person confirmed to the Trash.
fn goes_to_trash(plan: &ResourceDeletionPlan) -> bool {
    plan.artifacts
        .iter()
        .any(|artifact| artifact.state == DeletionArtifactState::ConfirmedChanged)
}

/// Whether `error` belongs to one Resource of a Delete run, which the run skips (it changed
/// since its plan, a copy changed in a harness, or its plan is too old), rather than to the
/// whole run, which stops it (I/O, storage, recovery).
fn deletion_skip(error: &SqliteLibraryBackendError) -> Option<DeletionSkip> {
    use SqliteLibraryBackendError as Error;
    match error {
        Error::Index(LibraryError::Validation(source)) => Some(
            if matches!(
                source.downcast_ref::<engine::insights::deletion::ResourceDeletionPlanError>(),
                Some(engine::insights::deletion::ResourceDeletionPlanError::Expired { .. })
            ) {
                DeletionSkip::PlanExpired
            } else {
                DeletionSkip::Changed
            },
        ),
        Error::StaleResource(_)
        | Error::Index(
            LibraryError::Conflict(_) | LibraryError::Invalid(_) | LibraryError::NotFound(_),
        )
        | Error::Target(engine::target_application::TargetApplicationError::Stale { .. }) => {
            Some(DeletionSkip::Changed)
        }
        Error::Library(_)
        | Error::Index(_)
        | Error::Usage(_)
        | Error::IndexPoisoned
        | Error::Authoring(_)
        | Error::Harness(harnesses::error::HarnessError::Io { .. })
        | Error::Target(_)
        | Error::RecoveryRequired { .. }
        | Error::MutationPayloadRequired
        | Error::LibraryFile(_) => None,
        Error::Harness(_) => Some(DeletionSkip::Changed),
    }
}

/// Splits `items` back into groups of `counts`, in order.
fn regroup<T>(items: Vec<T>, counts: &[usize]) -> Vec<Vec<T>> {
    let mut items = items.into_iter();
    counts
        .iter()
        .map(|count| items.by_ref().take(*count).collect())
        .collect()
}

/// Flushed quarantines as they were before the flush, to be put back.
fn unflushed(flushed: Vec<FlushedQuarantine>) -> Vec<QuarantinedArtifact> {
    flushed.into_iter().map(QuarantinedArtifact::from).collect()
}

/// One Resource of a Delete run past its first checks: its position among the run's plans, its
/// own `delete-resource` operation at its external-effect checkpoint, its plan, and what its
/// removal takes out, checked under the run's write session.
struct RunMember<'a> {
    index: usize,
    step: OperationContext,
    plan: &'a ResourceDeletionPlan,
    prepared: PreparedDeletion,
}

impl RunMember<'_> {
    /// Step 5 for this Resource: its linked aliases unlinked first (each must still lead to its
    /// owner, whose content steps 1 and 3 checked), then each copy, `flushed`, checked once
    /// more and deleted.
    fn finish(&self, flushed: Vec<FlushedQuarantine>) -> Result<(), SqliteLibraryBackendError> {
        for (target, receipt) in self.prepared.linked_aliases() {
            harnesses::linked_delivery::remove_link_to_changed_copy(target, receipt)?;
        }
        remove_source_aliases(&self.prepared.source_alias_removals)?;
        for ((target, receipt), flushed) in self.prepared.copies().zip(flushed) {
            harnesses::workflow::remove_quarantined_installation(target, receipt, flushed)?;
        }
        Ok(())
    }
}

/// A Resource whose copies go back: its copies aside (as they were before any flush), and why
/// its deletion is recorded failed.
type Aside<'a> = (RunMember<'a>, Vec<QuarantinedArtifact>, String);

/// Why a Resource did not join a run at step 1.
enum Untaken<'a> {
    /// Before its checkpoint: nothing of it was touched, and its operation (if it began) is
    /// recorded failed.
    Untouched(SqliteLibraryBackendError),
    /// Past its checkpoint: the copies it moved aside go back before its operation is recorded.
    Aside(
        Box<RunMember<'a>>,
        Vec<QuarantinedArtifact>,
        SqliteLibraryBackendError,
    ),
}

/// What a Delete run did with each Resource, as it goes.
#[derive(Default)]
struct RunEnd<'a> {
    deleted: Vec<RunMember<'a>>,
    /// Each skipped Resource's position, identity, why, and the error that said so.
    skipped: Vec<(usize, ResourceId, DeletionSkip, SqliteLibraryBackendError)>,
    /// The Resource whose failure stopped the run, and the failure.
    stopped: Option<(ResourceId, SqliteLibraryBackendError)>,
}

impl RunEnd<'_> {
    /// The Resource at `index` failed with `error`: skipped when the failure is its own, the
    /// run's stop otherwise.
    fn fail(&mut self, index: usize, resource_id: &ResourceId, error: SqliteLibraryBackendError) {
        match deletion_skip(&error) {
            Some(reason) => self
                .skipped
                .push((index, resource_id.clone(), reason, error)),
            None => self.stop(resource_id, error),
        }
    }

    /// The run stops at `resource_id` with `error`, unless it already stopped.
    fn stop(&mut self, resource_id: &ResourceId, error: SqliteLibraryBackendError) {
        if self.stopped.is_none() {
            self.stopped = Some((resource_id.clone(), error));
        }
    }

    /// The mutation's error for a run that deleted nothing: its stop's, or its first skip's.
    fn into_error(self) -> Option<SqliteLibraryBackendError> {
        let mut skipped = self.skipped;
        skipped.sort_by_key(|(index, ..)| *index);
        self.stopped
            .map(|(_, error)| error)
            .or_else(|| skipped.into_iter().next().map(|(.., error)| error))
    }

    fn outcome(self) -> MutationOutcome {
        let mut skipped = self.skipped;
        skipped.sort_by_key(|(index, ..)| *index);
        MutationOutcome::ResourcesDeleted {
            deleted: self
                .deleted
                .iter()
                .map(|member| DeletedResource {
                    resource_id: member.plan.resource_id.clone(),
                    native_artifact_count: member.prepared.native_artifact_count(),
                })
                .collect(),
            skipped: skipped
                .into_iter()
                .map(|(_, resource_id, reason, _)| SkippedDeletion {
                    resource_id,
                    reason,
                })
                .collect(),
            stopped: self.stopped.map(|(resource_id, error)| StoppedDeletion {
                resource_id,
                reason: error.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod reviewed_status_tests {
    use super::reviewed_status;
    use domain::installation::InstallationStatus;
    use engine::insights::deletion::DeletionArtifactState;

    /// The review sets a provided copy's status both ways: a stale `Modified` becomes `InSync`
    /// when the copy matches again, an edited copy is `Modified` whatever was stored.
    #[test]
    fn a_review_sets_the_status_both_ways() {
        assert_eq!(
            reviewed_status(InstallationStatus::Modified, DeletionArtifactState::Clean),
            InstallationStatus::InSync
        );
        assert_eq!(
            reviewed_status(InstallationStatus::InSync, DeletionArtifactState::Modified),
            InstallationStatus::Modified
        );
        assert_eq!(
            reviewed_status(InstallationStatus::InSync, DeletionArtifactState::Clean),
            InstallationStatus::InSync
        );
        assert_eq!(
            reviewed_status(InstallationStatus::Outdated, DeletionArtifactState::Clean),
            InstallationStatus::Outdated,
            "an older revision Kitling installed stays outdated"
        );
        assert_eq!(
            reviewed_status(InstallationStatus::Modified, DeletionArtifactState::Missing),
            InstallationStatus::Modified
        );
    }
}
