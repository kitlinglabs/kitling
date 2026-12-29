use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use domain::{
    harness::HarnessId,
    installation::{
        ChangeKind, FileChange, HarnessTarget, InstallPlan, InstallationReceipt,
        InstallationStatus, ReceiptFile,
    },
    resource::ResourceKind,
};
use uuid::Uuid;

use engine::canonical_bundle::CanonicalBundle;

use crate::catalog::{TargetArtifact, keep_as_found, render, render_shared_skill};
use crate::filesystem::{
    FlushedQuarantine, JournalInspection, QuarantinedArtifact, ReviewedArtifact,
    artifact_files::{reject_non_files, validate_shape},
    atomic_replace::apply_rendered,
    confinement::{confined_join, validate_confined_absolute},
    inspect_artifact,
    inspection::path_string,
    journal::{inspect_transaction, journal_paths},
    quarantine_reviewed_artifact, recover_interrupted_apply, remove_reviewed_artifact,
    resolve_transaction,
};
use crate::{
    error::{HarnessError, IoContext as _, Result},
    fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256, target_fingerprint},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TargetObservation {
    Missing,
    InSync,
    Modified,
}

/// Compares shared Skill participants as sets so persisted order never changes identity.
pub(crate) fn same_harness_set(left: &[HarnessId], right: &[HarnessId]) -> bool {
    let normalized = |harnesses: &[HarnessId]| {
        let mut ids = harnesses
            .iter()
            .map(|&harness| harness.wire_value())
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        ids
    };
    normalized(left) == normalized(right)
}

fn is_text(media_type: &str) -> bool {
    media_type.starts_with("text/")
        || matches!(
            media_type,
            "application/json" | "application/toml" | "application/yaml"
        )
}

/// The artifact's path under its install root. A Project Target's folder is the physical one
/// reached from the Project root, links inside the Project followed
/// ([`resolve_install_artifact`](crate::filesystem::confinement::resolve_install_artifact)), so
/// receipts, inspection, removal, and recovery all name the same path, which holds no link.
fn artifact_root(target: &HarnessTarget, rendered: &TargetArtifact) -> Result<PathBuf> {
    let install_root = Path::new(&rendered.root_path);
    let delivery = delivery_root(target, rendered);
    let joined = match install_root.strip_prefix(delivery).ok().and_then(|below| {
        below
            .join(&rendered.artifact_relative_path)
            .to_str()
            .map(str::to_owned)
    }) {
        Some(relative) => confined_join(delivery, &relative)?,
        None => confined_join(install_root, &rendered.artifact_relative_path)?,
    };
    crate::filesystem::confinement::resolve_install_artifact(target, &joined)
}

/// The root a Target's artifact is confined to while it is read and written: a Project Target's
/// Project root (its artifact folder may be reached through a link inside the Project, so it
/// need not lie under the rendered install root); the Target root when the install root lies
/// inside it, as a trial's plugin folder does; else the rendered install root.
fn delivery_root<'a>(target: &'a HarnessTarget, rendered: &'a TargetArtifact) -> &'a Path {
    let target_root = Path::new(&target.root_path);
    let install_root = Path::new(&rendered.root_path);
    if target.scope == domain::resource::Scope::Project || install_root.starts_with(target_root) {
        target_root
    } else {
        install_root
    }
}

/// What delivery writes at `target`: a fresh rendering, or the files already there when they are
/// exactly the Library's ([`keep_as_found`]).
fn render_for_delivery(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    shared_skill_harnesses: &[HarnessId],
) -> Result<TargetArtifact> {
    let mut rendered = render_fresh(resource, bundle, target, shared_skill_harnesses)?;
    if resource.kind != ResourceKind::Instruction
        && !rendered.holds_exactly(bundle)
        && let Ok(artifact) = artifact_root(target, &rendered)
        && let Ok(current) = inspect_artifact(delivery_root(target, &rendered), &artifact)
    {
        keep_as_found(&mut rendered, resource, target, bundle, &artifact, &current);
    }
    Ok(rendered)
}

fn render_fresh(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    shared_skill_harnesses: &[HarnessId],
) -> Result<TargetArtifact> {
    if shared_skill_harnesses.is_empty() {
        return render(resource, bundle, target);
    }
    if resource.kind != ResourceKind::Skill
        || shared_skill_harnesses.len() < 2
        || !shared_skill_harnesses.contains(&target.harness)
        || shared_skill_harnesses
            .iter()
            .copied()
            .collect::<HashSet<_>>()
            .len()
            != shared_skill_harnesses.len()
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    render_shared_skill(
        resource,
        bundle,
        target,
        shared_skill_harnesses,
        &target.root_path,
    )
}

fn ensure_recovery_target_support(
    resource: &domain::resource::Resource,
    target: &HarnessTarget,
) -> Result<()> {
    if target.supports_kind(resource.kind)
        && crate::adapter::supports_resource_kind(target.harness, resource.kind)
    {
        return Ok(());
    }
    Err(HarnessError::UnsupportedResourceKind {
        harness: crate::spec::display_name(target.harness).to_owned(),
        kind: format!("{:?}", resource.kind),
    })
}

pub(crate) fn desired_entries(
    artifact_root: &Path,
    rendered: &TargetArtifact,
) -> Result<Vec<TargetArtifactEntry>> {
    if rendered.files.is_empty() {
        return Err(HarnessError::EmptyBundle);
    }
    if !rendered.directory && rendered.files.len() != 1 {
        return Err(HarnessError::InvalidFileBundle);
    }
    let mut paths = HashSet::new();
    rendered
        .files
        .iter()
        .map(|file| {
            let path = if rendered.directory {
                let relative =
                    crate::filesystem::confinement::safe_relative(&file.target_relative_path)?;
                artifact_root.join(relative)
            } else {
                artifact_root.to_path_buf()
            };
            let path = path_string(&path)?;
            if !paths.insert(path.clone()) {
                return Err(HarnessError::DuplicateTargetPath(path));
            }
            Ok(TargetArtifactEntry {
                path,
                digest: sha256(&file.content),
                executable: file.executable,
                kind: TargetEntryKind::File,
                size: u64::try_from(file.content.len()).unwrap_or(u64::MAX),
            })
        })
        .collect()
}

/// Finds and safely recovers the one interrupted transaction belonging to this rendered artifact.
///
/// The search is limited to the artifact's immediate parent and accepts only the exact UUID-based
/// sidecar name emitted by this crate. Multiple matching journals are refused as ambiguous.
pub fn recover_install_transactions(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<usize> {
    recover_install_transactions_with_shared(resource, bundle, target, &[])
}

fn recover_install_transactions_with_shared(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    shared_skill_harnesses: &[HarnessId],
) -> Result<usize> {
    let _span = tracing::info_span!(
        "harness.recover_install_transactions",
        resource_id = %resource.id,
        target_id = %target.id,
    )
    .entered();
    if ensure_recovery_target_support(resource, target).is_err() {
        return Ok(0);
    }
    let rendered = render_for_delivery(resource, bundle, target, shared_skill_harnesses)?;
    if !Path::new(&rendered.root_path).is_dir() {
        return Ok(0);
    }
    let artifact = artifact_root(target, &rendered)?;
    let parent = artifact
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(artifact.clone()))?;
    let metadata = match fs::symlink_metadata(parent) {
        Ok(metadata) => metadata,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(HarnessError::Io {
                path: parent.to_path_buf(),
                source,
            });
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(parent.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(HarnessError::NonDirectoryAncestor(parent.to_path_buf()));
    }
    let journals = journal_paths(&artifact)?;
    if journals.len() > 1 {
        return Err(HarnessError::TransactionSidecarExists(parent.to_path_buf()));
    }
    if let Some(journal) = journals.first() {
        recover_interrupted_apply(delivery_root(target, &rendered), journal)?;
        Ok(1)
    } else {
        Ok(0)
    }
}

/// Inspects the transaction sidecar for a reviewed install plan without changing native files.
///
/// The returned plan distinguishes a safe pre-commit restore/cleanup from a committed cleanup and
/// from an ambiguous state that must remain untouched for manual review.
pub fn inspect_install_recovery(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<JournalInspection> {
    ensure_recovery_target_support(resource, target)?;
    if plan.resource_id != resource.id || plan.target_id != target.id {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let rendered = render_for_delivery(resource, bundle, target, &plan.shared_skill_harnesses)?;
    let root = delivery_root(target, &rendered);
    let artifact = artifact_root(target, &rendered)?;
    let desired = desired_entries(&artifact, &rendered)?;
    inspect_transaction(
        root,
        &artifact,
        &plan.expected_target_fingerprint,
        &target_fingerprint(&desired),
    )
}

pub fn resolve_install_recovery(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    recovery_plan: crate::filesystem::JournalRecoveryPlan,
) -> Result<()> {
    ensure_recovery_target_support(resource, target)?;
    if plan.resource_id != resource.id || plan.target_id != target.id {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let rendered = render_for_delivery(resource, bundle, target, &plan.shared_skill_harnesses)?;
    let root = delivery_root(target, &rendered);
    let artifact = artifact_root(target, &rendered)?;
    let desired = desired_entries(&artifact, &rendered)?;
    resolve_transaction(
        root,
        &artifact,
        &plan.expected_target_fingerprint,
        &target_fingerprint(&desired),
        recovery_plan,
    )
}

fn removal_of(entry: &TargetArtifactEntry) -> FileChange {
    FileChange {
        path: entry.path.clone(),
        kind: ChangeKind::Remove,
        before_digest: Some(entry.digest.clone()),
        after_digest: None,
        preview: "Remove file not present in the Kitling version".to_owned(),
        size: entry.size,
        executable: entry.executable,
        binary: false,
    }
}

pub(crate) fn plan_rendered_install(
    resource: &domain::resource::Resource,
    target: &HarnessTarget,
    rendered: &TargetArtifact,
    existing: Option<&InstallationReceipt>,
    shared_source: Option<domain::installation::SharedSourceDelivery>,
) -> Result<InstallPlan> {
    if existing.is_some_and(|installation| {
        installation.resource_id != resource.id || installation.target_id != target.id
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let root = delivery_root(target, rendered);
    let artifact_root = artifact_root(target, rendered)?;
    crate::project_ownership::refuse_committed_files(resource, &artifact_root)?;
    // A receipt for another path (the copy an earlier Kitling left) says nothing of what is here.
    let has_receipt_here = existing.is_some_and(|receipt| {
        crate::filesystem::paths_equivalent(Path::new(&receipt.artifact_root), &artifact_root)
    });
    if let Some(former) =
        existing.filter(|receipt| !has_receipt_here && receipt.linked_alias.is_none())
    {
        refuse_edited_former_copy(target, former)?;
    }
    validate_shape(&artifact_root, rendered.directory)?;
    let current = inspect_artifact(root, &artifact_root)?;
    reject_non_files(&current)?;
    // The swap that writes the item takes its own former copy inside the folder with it.
    let takes_former_folder =
        crate::kitling_plugin::replaces_former_folder(target, &artifact_root, &current, existing)?;
    let current_by_path = current
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect::<HashMap<_, _>>();
    let desired = desired_entries(&artifact_root, rendered)?;
    let desired_paths = desired
        .iter()
        .map(|entry| entry.path.as_str())
        .collect::<HashSet<_>>();
    // The person's saved version may update their own committed source in place, even before
    // Kitling records a receipt there.
    let updates_own_files = has_receipt_here
        || crate::project_ownership::overlaps_approved_committed_source(resource, &artifact_root);
    let mut changes = rendered
        .files
        .iter()
        .zip(&desired)
        .map(|(file, desired)| {
            let current = current_by_path.get(desired.path.as_str());
            let preview = if is_text(&file.media_type) {
                String::from_utf8_lossy(&file.content[..file.content.len().min(360)]).into_owned()
            } else {
                format!("Binary file ({} bytes)", file.content.len())
            };
            FileChange {
                path: desired.path.clone(),
                kind: if current.is_some() {
                    if updates_own_files {
                        ChangeKind::Update
                    } else {
                        ChangeKind::Restore
                    }
                } else {
                    ChangeKind::Create
                },
                before_digest: current.map(|entry| entry.digest.clone()),
                after_digest: Some(desired.digest.clone()),
                preview,
                size: desired.size,
                executable: file.executable,
                binary: !is_text(&file.media_type),
            }
        })
        .collect::<Vec<_>>();
    changes.extend(
        current
            .iter()
            .filter(|entry| !takes_former_folder && !desired_paths.contains(entry.path.as_str()))
            .map(removal_of),
    );
    let current_fingerprint = target_fingerprint(&current);
    let desired_fingerprint = target_fingerprint(&desired);
    if current_fingerprint != desired_fingerprint {
        crate::project_ownership::refuse_committed_modification(resource, &artifact_root)?;
    }
    if current_fingerprint == desired_fingerprint
        && (shared_source.is_some()
            || receipt_matches_target(existing, target, &current_fingerprint))
    {
        changes.clear();
    }
    Ok(InstallPlan {
        id: Uuid::new_v4().to_string(),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        target_label: target.label.clone(),
        harness: target.harness,
        compatibility: rendered.compatibility,
        compatibility_note: rendered.note.clone(),
        expected_target_fingerprint: current_fingerprint,
        shared_skill_harnesses: Vec::new(),
        shared_source,
        linked_alias: None,
        changes,
    })
}

/// Refuses to move an item whose former copy (under another name or folder) the person edited:
/// the edit is taken in first, so moving never leaves it behind. A copy that is gone moves.
fn refuse_edited_former_copy(target: &HarnessTarget, former: &InstallationReceipt) -> Result<()> {
    let artifact = Path::new(&former.artifact_root);
    let root = confined_copy_root(target, former)?;
    let current = crate::leftovers::without(artifact, inspect_artifact(&root, artifact)?);
    let expected = receipt_entries(former);
    match observe_entries(&current, &expected) {
        TargetObservation::Missing | TargetObservation::InSync => Ok(()),
        TargetObservation::Modified => Err(HarnessError::FormerCopyEdited(artifact.to_path_buf())),
    }
}

pub fn plan_install(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    existing: Option<&InstallationReceipt>,
) -> Result<InstallPlan> {
    let _span = tracing::info_span!(
        "harness.plan_install",
        resource_id = %resource.id,
        target_id = %target.id,
        has_existing_receipt = existing.is_some(),
    )
    .entered();
    if !target.available {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if !target.install_root(resource.kind).is_dir() {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if existing.is_some_and(|installation| {
        installation.resource_id != resource.id || installation.target_id != target.id
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let shared_skill_harnesses =
        existing.map_or(&[][..], |receipt| receipt.shared_skill_harnesses.as_slice());
    let rendered = render_for_delivery(resource, bundle, target, shared_skill_harnesses)?;
    let mut plan = plan_rendered_install(resource, target, &rendered, existing, None)?;
    plan.shared_skill_harnesses = shared_skill_harnesses.to_vec();
    Ok(plan)
}

pub fn plan_shared_skill_install(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    harnesses: &[HarnessId],
) -> Result<InstallPlan> {
    if !target.available || !target.install_root(resource.kind).is_dir() {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    let rendered = render_for_delivery(resource, bundle, target, harnesses)?;
    let mut plan = plan_rendered_install(resource, target, &rendered, None, None)?;
    plan.shared_skill_harnesses = harnesses.to_vec();
    Ok(plan)
}

fn receipt_matches_target(
    receipt: Option<&InstallationReceipt>,
    target: &HarnessTarget,
    fingerprint: &str,
) -> bool {
    receipt.is_some_and(|receipt| {
        receipt.digest == fingerprint
            && receipt.status == InstallationStatus::InSync
            && receipt.harness == target.harness
            && receipt.scope == target.scope
    })
}

pub fn inspect_install_plan(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<TargetObservation> {
    if plan.resource_id != resource.id || plan.target_id != target.id {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let rendered = render_for_delivery(resource, bundle, target, &plan.shared_skill_harnesses)?;
    let root = delivery_root(target, &rendered);
    let artifact = artifact_root(target, &rendered)?;
    let current = inspect_artifact(root, &artifact)?;
    reject_non_files(&current)?;
    Ok(if current.is_empty() {
        TargetObservation::Missing
    } else if target_fingerprint(&current) == planned_target_fingerprint(plan) {
        TargetObservation::InSync
    } else {
        TargetObservation::Modified
    })
}

/// Reconstructs a missing installation receipt when the target already matches a reviewed plan.
///
/// This is read-only with respect to the native target. Callers must persist the returned receipt
/// only after the exact target observation succeeds under their library write lock.
pub fn reconstruct_installation_receipt(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    ensure_recovery_target_support(resource, target)?;
    if !target.available {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if !target.install_root(resource.kind).is_dir() {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if plan.resource_id != resource.id || plan.target_id != target.id {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let rendered = render_for_delivery(resource, bundle, target, &plan.shared_skill_harnesses)?;
    let root = delivery_root(target, &rendered);
    let artifact_root = artifact_root(target, &rendered)?;
    validate_shape(&artifact_root, rendered.directory)?;
    let desired = desired_entries(&artifact_root, &rendered)?;
    let desired_fp = target_fingerprint(&desired);
    if desired_fp != planned_target_fingerprint(plan) {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let current = inspect_artifact(root, &artifact_root)?;
    reject_non_files(&current)?;
    if target_fingerprint(&current) != desired_fp {
        return Err(HarnessError::TargetChanged(artifact_root));
    }
    let mut installation = installation_from_entries(
        resource,
        target,
        &rendered,
        &desired,
        &current,
        desired_fp,
        existing,
        installed_at,
    )?;
    installation
        .shared_skill_harnesses
        .clone_from(&plan.shared_skill_harnesses);
    Ok(installation)
}

pub fn inspect_installation(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<TargetObservation> {
    if !installation.target_id.eq(target.id.as_str())
        || installation.harness != target.harness
        || installation.scope != target.scope
    {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let artifact = Path::new(&installation.artifact_root);
    let root = target
        .confinement_root_for(artifact)
        .ok_or(HarnessError::ReceiptTargetMismatch)?;
    validate_confined_absolute(&root, artifact)?;
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, artifact)?;
    let current = inspect_artifact(&root, artifact)?;
    reject_non_files(&current)?;
    Ok(observe_entries(&current, &receipt_entries(installation)))
}

fn receipt_entries(installation: &InstallationReceipt) -> Vec<TargetArtifactEntry> {
    installation
        .files
        .iter()
        .map(|file| TargetArtifactEntry {
            path: file.absolute_path.clone(),
            digest: file.digest.clone(),
            executable: file.executable,
            kind: TargetEntryKind::File,
            size: 0,
        })
        .collect()
}

fn observe_entries(
    current: &[TargetArtifactEntry],
    expected: &[TargetArtifactEntry],
) -> TargetObservation {
    if current.is_empty() {
        TargetObservation::Missing
    } else if target_fingerprint(current) == target_fingerprint(expected) {
        TargetObservation::InSync
    } else {
        TargetObservation::Modified
    }
}

pub fn apply_install(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    let _span = tracing::info_span!(
        "harness.apply_install",
        resource_id = %resource.id,
        target_id = %target.id,
        change_count = plan.changes.len(),
    )
    .entered();
    if !target.available {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if !target.install_root(resource.kind).is_dir() {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if plan.resource_id != resource.id || plan.target_id != target.id {
        return Err(HarnessError::RenderedResourceChanged);
    }
    if existing.is_some_and(|installation| {
        installation.resource_id != resource.id || installation.target_id != target.id
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    if existing.is_some_and(|receipt| {
        !same_harness_set(
            &receipt.shared_skill_harnesses,
            &plan.shared_skill_harnesses,
        )
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let rendered = render_for_delivery(resource, bundle, target, &plan.shared_skill_harnesses)?;
    let root = delivery_root(target, &rendered);
    let artifact_root = artifact_root(target, &rendered)?;
    // Checked again here, not only when planning: the plan may predate the observation that
    // found the team's files, and even a no-op would record a receipt at their location.
    crate::project_ownership::refuse_committed_files(resource, &artifact_root)?;
    recover_install_transactions_with_shared(
        resource,
        bundle,
        target,
        &plan.shared_skill_harnesses,
    )?;
    if plan.changes.is_empty() {
        return verified_noop_receipt(resource, bundle, target, plan, existing);
    }
    validate_shape(&artifact_root, rendered.directory)?;
    let desired = desired_entries(&artifact_root, &rendered)?;
    let desired_fp = target_fingerprint(&desired);
    if desired_fp != planned_target_fingerprint(plan) {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let current = inspect_artifact(root, &artifact_root)?;
    reject_non_files(&current)?;
    let current_fp = target_fingerprint(&current);
    if current_fp != plan.expected_target_fingerprint {
        return Err(HarnessError::TargetChanged(artifact_root));
    }
    // A target already holding the exact render (an identical copy restored without a receipt)
    // is recorded as found rather than swapped for the same bytes.
    let installed = if current_fp == desired_fp {
        current
    } else {
        crate::project_ownership::refuse_committed_modification(resource, &artifact_root)?;
        let installed = apply_rendered(root, &artifact_root, &rendered, &current)?;
        if target_fingerprint(&installed) != desired_fp {
            return Err(HarnessError::RenderedResourceChanged);
        }
        installed
    };
    let mut installation = installation_from_entries(
        resource,
        target,
        &rendered,
        &desired,
        &installed,
        desired_fp,
        existing,
        installed_at,
    )?;
    installation
        .shared_skill_harnesses
        .clone_from(&plan.shared_skill_harnesses);
    if let Some(previous) = existing.filter(|previous| {
        !crate::filesystem::paths_equivalent(Path::new(&previous.artifact_root), &artifact_root)
            && previous.linked_alias.is_none()
            && previous.shared_skill_harnesses.is_empty()
    }) {
        retire_moved_artifact(target, previous);
    }
    if target.scope == domain::resource::Scope::Project
        && !crate::project_ownership::overlaps_committed_source(resource, &artifact_root)
    {
        let shape = if rendered.directory {
            crate::project_exclude::ArtifactShape::Folder
        } else {
            crate::project_exclude::ArtifactShape::File
        };
        keep_out_of_git(target, &artifact_root, shape);
    }
    Ok(installation)
}

/// Lists a copy Kitling wrote into a Project in the repository's `info/exclude`, so it stays out of
/// git for this clone. The copy stands either way: a failure is logged, and the next install of it
/// tries again.
fn keep_out_of_git(
    target: &HarnessTarget,
    artifact_root: &Path,
    shape: crate::project_exclude::ArtifactShape,
) {
    if let Err(error) =
        crate::project_exclude::exclude(Path::new(&target.root_path), artifact_root, shape)
    {
        tracing::warn!(
            target_id = %target.id,
            error = %error,
            "could not list Kitling's copy in the repository's info/exclude"
        );
    }
}

/// Removes the copy an earlier receipt recorded once the Resource installs elsewhere.
///
/// It was under a prefixed name, or in Kitling's former plugin folder: the harness never loads
/// both.
///
/// The removal is the verified one ([`remove_installation`]): a copy the user changed since
/// Kitling wrote it is left in place as theirs, and the new install stands either way.
pub fn retire_moved_artifact(target: &HarnessTarget, previous: &InstallationReceipt) {
    let artifact_root = Path::new(&previous.artifact_root);
    crate::leftovers::clear_copy(target, artifact_root);
    if let Err(error) = remove_installation(target, previous) {
        tracing::warn!(
            target_id = %target.id,
            artifact_root = %previous.artifact_root,
            error = %error,
            "left the previous copy in place after the install moved"
        );
    }
    crate::kitling_plugin::retire_former_folder(target, artifact_root);
}

/// The digest of the receipt `plan` records once it is applied.
#[must_use]
pub fn planned_target_fingerprint(plan: &InstallPlan) -> String {
    if plan.changes.is_empty() {
        return plan.expected_target_fingerprint.clone();
    }
    let entries = plan
        .changes
        .iter()
        .filter_map(|change| {
            change
                .after_digest
                .as_ref()
                .map(|digest| TargetArtifactEntry {
                    path: change.path.clone(),
                    digest: digest.clone(),
                    executable: change.executable,
                    kind: TargetEntryKind::File,
                    size: change.size,
                })
        })
        .collect::<Vec<_>>();
    target_fingerprint(&entries)
}

fn verified_noop_receipt(
    resource: &domain::resource::Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
) -> Result<InstallationReceipt> {
    let fresh = plan_install(resource, bundle, target, existing)?;
    if fresh.expected_target_fingerprint != plan.expected_target_fingerprint {
        return Err(HarnessError::TargetChanged(PathBuf::from(
            &target.root_path,
        )));
    }
    if !fresh.changes.is_empty() {
        return Err(HarnessError::RenderedResourceChanged);
    }
    existing
        .cloned()
        .ok_or(HarnessError::RenderedResourceChanged)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal receipt builder taking pre-verified slices and precomputed fingerprint"
)]
pub(crate) fn installation_from_entries(
    resource: &domain::resource::Resource,
    target: &HarnessTarget,
    rendered: &TargetArtifact,
    desired: &[TargetArtifactEntry],
    installed: &[TargetArtifactEntry],
    installed_fingerprint: String,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    let artifact_root = artifact_root(target, rendered)?;
    let installed_by_path = installed
        .iter()
        .map(|entry| (entry.path.as_str(), entry))
        .collect::<HashMap<_, _>>();
    let files = rendered
        .files
        .iter()
        .zip(desired.iter())
        .map(|(file, desired)| {
            let entry = installed_by_path
                .get(desired.path.as_str())
                .ok_or(HarnessError::RenderedResourceChanged)?;
            Ok(ReceiptFile {
                relative_path: file.target_relative_path.clone(),
                absolute_path: entry.path.clone(),
                digest: entry.digest.clone(),
                executable: entry.executable,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let absolute_path = files
        .iter()
        .find(|file| file.relative_path.ends_with("SKILL.md"))
        .or_else(|| files.first())
        .map_or_else(
            || path_string(&artifact_root),
            |file| Ok(file.absolute_path.clone()),
        )?;
    Ok(InstallationReceipt {
        id: existing.map_or_else(
            || domain::identifiers::InstallationId::try_new(Uuid::new_v4().to_string()),
            |value| Ok(value.id.clone()),
        )?,
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        harness: target.harness,
        scope: target.scope,
        target_label: target.label.clone(),
        absolute_path,
        artifact_root: path_string(&artifact_root)?,
        digest: installed_fingerprint,
        files,
        installed_at: installed_at.to_owned(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    })
}

/// Removes an installation's files, verified against its receipt.
///
/// A Project copy's path is given back to git when the copy is gone, and when it stays because
/// the user changed it (it is theirs, so git sees it again). A removal that failed for any other
/// reason keeps the path ignored, since the copy is still Kitling's.
pub fn remove_installation(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<()> {
    let _span = tracing::info_span!(
        "harness.remove_installation",
        installation_id = %installation.id,
        target_id = %target.id,
    )
    .entered();
    let removed = reviewed_installation(target, installation)
        .and_then(|reviewed| remove_reviewed_artifact(&reviewed));
    release_unless_still_kitlings(target, installation, &removed);
    removed
}

/// [`remove_installation`]'s first half for a run of removals of copies Kitling wrote.
///
/// The copy is checked against its receipt and moved aside within its folder, which is not
/// flushed yet ([`crate::filesystem::flush_quarantines`] flushes each folder of the run once,
/// then [`remove_quarantined_installation`] finishes each). A linked alias is never quarantined:
/// its removal unlinks the link alone (the gateway's `remove`).
pub fn quarantine_installation(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<QuarantinedArtifact> {
    if installation.linked_alias.is_some() {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    crate::capability::NativeHarnessTargetGateway::ensure_supported(target)?;
    quarantine_copy(target, installation)
}

/// [`remove_installation`]'s first half for a run of removals, for any copy its receipt
/// accounts for.
///
/// That is Kitling's copy or a native source the Library tracks: the copy is checked against its
/// receipt and moved aside within its folder, unflushed ([`crate::filesystem::flush_quarantines`]
/// flushes each folder of the run once, then [`remove_quarantined_installation`] finishes each).
pub fn quarantine_copy(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<QuarantinedArtifact> {
    let quarantined =
        reviewed_installation(target, installation).and_then(quarantine_reviewed_artifact);
    if quarantined
        .as_ref()
        .is_err_and(HarnessError::is_users_change)
    {
        release_project_path(target, installation);
    }
    quarantined
}

/// [`remove_installation`]'s second half: the copy, quarantined and its folder flushed, is
/// checked against its receipt again and removed.
pub fn remove_quarantined_installation(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
    flushed: FlushedQuarantine,
) -> Result<()> {
    let removed = flushed.remove();
    release_unless_still_kitlings(target, installation, &removed);
    removed
}

/// Gives a Project copy's path back to git once the copy is gone, or stays because the user
/// changed it (it is theirs, so git sees it again). A removal that failed for any other reason
/// keeps the path ignored, since the copy is still Kitling's.
fn release_unless_still_kitlings(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
    removed: &Result<()>,
) {
    if removed.is_ok() || removed.as_ref().is_err_and(HarnessError::is_users_change) {
        release_project_path(target, installation);
    }
}

fn release_project_path(target: &HarnessTarget, installation: &InstallationReceipt) {
    if target.scope != domain::resource::Scope::Project {
        return;
    }
    let artifact_root = Path::new(&installation.artifact_root);
    let shape = match installation.files.as_slice() {
        [file] if Path::new(&file.absolute_path) == artifact_root => {
            crate::project_exclude::ArtifactShape::File
        }
        _ => crate::project_exclude::ArtifactShape::Folder,
    };
    if let Err(error) =
        crate::project_exclude::include(Path::new(&target.root_path), artifact_root, shape)
    {
        tracing::warn!(
            target_id = %target.id,
            error = %error,
            "could not remove Kitling's copy from the repository's info/exclude"
        );
    }
}

/// The folder the copy `installation` accounts for is confined to in `target`, checked as removal
/// checks it: the receipt belongs to the Target, and the copy lies inside the Target's folders
/// without being reached through a link out of its Project.
fn confined_copy_root(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<PathBuf> {
    if installation.target_id != target.id {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    if installation.harness != target.harness || installation.scope != target.scope {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let artifact_root = Path::new(&installation.artifact_root);
    let root = target.confinement_root_for(artifact_root).ok_or_else(|| {
        HarnessError::PathEscapesRoot {
            root: PathBuf::from(&target.root_path),
            path: artifact_root.to_path_buf(),
        }
    })?;
    validate_confined_absolute(&root, artifact_root)?;
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, artifact_root)?;
    Ok(root)
}

/// The fingerprint of the copy `installation` accounts for in `target`, as it is on disk now.
///
/// It is read within the Target's folders: what a changed copy the person confirmed deleting is
/// checked against before it goes to the Trash ([`trash_changed_copy`]).
pub fn changed_copy_fingerprint(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<String> {
    let root = confined_copy_root(target, installation)?;
    let current = inspect_artifact(&root, Path::new(&installation.artifact_root))?;
    reject_non_files(&current)?;
    Ok(target_fingerprint(&current))
}

/// Moves the changed copy `installation` accounts for in `target` to the Trash.
///
/// `move_to_trash` moves it, only while it still holds exactly `expected_fingerprint` (from
/// [`changed_copy_fingerprint`]): the changed bytes the person confirmed deleting. This is the
/// second verification a removal makes; a copy that changed again stays where it is, and one
/// already gone needs nothing. A Project copy's path is given back to git once the copy left.
pub fn trash_changed_copy(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
    expected_fingerprint: &str,
    move_to_trash: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<()> {
    let _span = tracing::info_span!(
        "harness.trash_changed_copy",
        installation_id = %installation.id,
        target_id = %target.id,
    )
    .entered();
    let root = confined_copy_root(target, installation)?;
    let artifact_root = Path::new(&installation.artifact_root);
    let current = inspect_artifact(&root, artifact_root)?;
    if !current.is_empty() {
        reject_non_files(&current)?;
        if target_fingerprint(&current) != expected_fingerprint {
            return Err(HarnessError::TargetChanged(artifact_root.to_path_buf()));
        }
        move_to_trash(artifact_root).at(artifact_root)?;
    }
    release_project_path(target, installation);
    Ok(())
}

/// The copy `installation` accounts for, reviewed for removal: only a byte-for-byte clean
/// receipt is removed, after an atomic quarantine and second verification.
fn reviewed_installation(
    target: &HarnessTarget,
    installation: &InstallationReceipt,
) -> Result<ReviewedArtifact> {
    let root = confined_copy_root(target, installation)?;
    let artifact_root = Path::new(&installation.artifact_root);
    let expected = installation
        .files
        .iter()
        .map(|file| {
            let path = Path::new(&file.absolute_path);
            validate_confined_absolute(&root, path)?;
            if !path.starts_with(artifact_root) {
                return Err(HarnessError::ReceiptTargetMismatch);
            }
            Ok(TargetArtifactEntry {
                path: file.absolute_path.clone(),
                digest: file.digest.clone(),
                executable: file.executable,
                kind: TargetEntryKind::File,
                size: 0,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    ReviewedArtifact::new(root, artifact_root, expected)
}
