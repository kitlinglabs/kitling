//! Receipt-verified links between compatible native targets.

use std::fs;
use std::path::{Path, PathBuf};

use domain::{
    installation::{
        ChangeKind, FileChange, HarnessTarget, InstallPlan, InstallationReceipt,
        InstallationStatus, LinkedAlias,
    },
    resource::{Compatibility, Resource, ResourceKind},
};
use engine::canonical_bundle::CanonicalBundle;
use uuid::Uuid;

use crate::catalog::render_shared_skill;
use crate::error::IoContext as _;
use crate::filesystem::{
    artifact_files::create_symlink_alias, confinement::safe_relative, discard_quarantine,
    inspect_artifact, inspection::inspect_final_alias, quarantine_holds, remove_symlink_alias,
    replace_file_with_symlink_alias, replacement_quarantine, restore_quarantine,
    validate_symlink_alias,
};
use crate::spec::{linked_delivery_eligible, linked_delivery_eligible_at};
use crate::workflow::same_harness_set;
use crate::{
    error::{HarnessError, Result},
    fingerprint::{TargetEntryKind, sha256, target_fingerprint},
    inventory::HarnessEnvironment,
    workflow::TargetObservation,
};

pub(crate) mod alias_verification;
pub(crate) mod link_paths;

use alias_verification::{confined_owner, expected_link, receipt, validate_owner, verified_alias};
use link_paths::{
    artifact_path, desired_owner_digest, intended_content, linked_scope_allowed,
    relative_link_text, render_skill_delivery, skill_entries_match,
};

/// Creates the link identity for one verified regular owner receipt.
///
/// # Errors
///
/// Returns an error when the targets, rendered bytes, or owner receipt are incompatible.
pub fn link_from_owner(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
    owner_receipt: &InstallationReceipt,
) -> Result<LinkedAlias> {
    let through_folder = reads_owner_folder(resource, bundle, target, owner_target)?;
    if !matches!(
        resource.kind,
        ResourceKind::Instruction | ResourceKind::Skill
    ) || !(linked_scope_allowed(target) || through_folder)
        || target.scope != owner_target.scope
        || target.project_id != owner_target.project_id
        || target.id == owner_target.id
    {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    if owner_receipt.resource_id != resource.id
        || owner_receipt.target_id != owner_target.id
        || owner_receipt.linked_alias.is_some()
        || owner_receipt.status != InstallationStatus::InSync
    {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let alias = artifact_path(resource, bundle, target)?;
    let owner = artifact_path(resource, bundle, owner_target)?;
    if owner_receipt.artifact_root != owner.to_string_lossy() {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let observed = inspect_artifact(&owner_target.install_root(resource.kind), &owner)?;
    let owner_digest = if resource.kind == ResourceKind::Instruction {
        let content = intended_content(resource, bundle, target)?;
        if content != intended_content(resource, bundle, owner_target)?
            || owner_receipt.files.len() != 1
            || owner_receipt.files[0].digest != sha256(&content)
            || owner_receipt.files[0].absolute_path != owner.to_string_lossy()
            || observed.len() != 1
            || observed[0].kind != TargetEntryKind::File
            || observed[0].digest != sha256(&content)
        {
            return Err(HarnessError::RenderedResourceChanged);
        }
        sha256(content)
    } else {
        let renderings = (|| {
            Ok::<_, HarnessError>((
                render_skill_delivery(
                    resource,
                    bundle,
                    owner_target,
                    &owner_receipt.shared_skill_harnesses,
                    &owner,
                )?,
                render_skill_delivery(
                    resource,
                    bundle,
                    target,
                    &owner_receipt.shared_skill_harnesses,
                    &owner,
                )?,
                render_shared_skill(
                    resource,
                    bundle,
                    owner_target,
                    &[owner_target.harness, target.harness],
                    &owner.to_string_lossy(),
                )?,
            ))
        })();
        let (owner_rendered, alias_rendered, shared) = match renderings {
            // Phase 8's rule: two harnesses share one copy only when one rendering serves both.
            Err(
                HarnessError::IncompatibleSharedSource { .. }
                | HarnessError::RenderedResourceChanged,
            ) if through_folder => return Err(shared_folder_format(target, owner_target)),
            renderings => renderings?,
        };
        if through_folder
            && (shared.files != owner_rendered.files || shared.files != alias_rendered.files)
        {
            return Err(shared_folder_format(target, owner_target));
        }
        if shared.files != owner_rendered.files
            || shared.files != alias_rendered.files
            || !skill_entries_match(&owner, &observed, &shared)
            || owner_receipt.digest != target_fingerprint(&observed)
        {
            return Err(HarnessError::RenderedResourceChanged);
        }
        target_fingerprint(&observed)
    };
    Ok(LinkedAlias {
        resource_kind: resource.kind,
        owner_target_id: owner_target.id.clone(),
        owner_receipt_id: owner_receipt.id.clone(),
        owner_path: owner.to_string_lossy().into_owned(),
        owner_digest,
        link_text: if through_folder {
            String::new()
        } else {
            relative_link_text(&alias, &owner)?
        },
        shared_skill_harnesses: owner_receipt.shared_skill_harnesses.clone(),
        through_folder,
    })
}

/// The Harness whose own folder the Project Target `target` reads for `kind`.
///
/// Its folder for that kind is a link, committed in the Project and staying inside it, into
/// that Harness's own folder (Claude Code's `.claude/skills -> ../.agents/skills` reads
/// Codex's). The two share one copy, which belongs to the owner. `None` for a user Target, or a
/// folder reached through no link or through a link anywhere else.
///
/// # Errors
///
/// Returns an error when the folder's links cannot be followed inside the Project (two
/// folders linked to each other, or a link leaving it).
pub fn project_folder_owner(
    target: &HarnessTarget,
    kind: ResourceKind,
) -> Result<Option<domain::harness::HarnessId>> {
    if target.scope != domain::resource::Scope::Project {
        return Ok(None);
    }
    let Some(relative) = crate::filesystem::confinement::project_kind_folder(target.harness, kind)
    else {
        return Ok(None);
    };
    let project = Path::new(&target.root_path);
    Ok(crate::filesystem::confinement::project_folder_owner(
        target.harness,
        project,
        &target.install_root(kind).join(relative),
    )?
    .map(|(owner, _)| owner))
}

/// Whether the Project Target `target` reads `owner_target`'s copy through its own folder (see
/// [`project_folder_owner`]); refused with its plain reason when the two harnesses could not
/// share that copy: only a Skill is shared, between harnesses Phase 8 links
/// ([`linked_delivery_eligible`]).
fn reads_owner_folder(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
) -> Result<bool> {
    if target.scope != domain::resource::Scope::Project
        || project_folder_owner(target, resource.kind)? != Some(owner_target.harness)
    {
        return Ok(false);
    }
    if resource.kind != ResourceKind::Skill
        || !linked_delivery_eligible(owner_target.harness, target.harness, resource.kind)
    {
        return Err(shared_folder_format(target, owner_target));
    }
    let alias = artifact_path(resource, bundle, target)?;
    let owner = artifact_path(resource, bundle, owner_target)?;
    alias_verification::verify_through_folder(target, owner_target, &alias, &owner)?;
    Ok(true)
}

fn shared_folder_format(target: &HarnessTarget, owner_target: &HarnessTarget) -> HarnessError {
    HarnessError::SharedFolderFormat {
        reader: crate::spec::display_name(target.harness).to_owned(),
        owner: crate::spec::display_name(owner_target.harness).to_owned(),
    }
}

/// Reviews a fresh alias (for example Claude Code) before its link owner (Codex) is published.
///
/// The pairing must be [`linked_delivery_eligible`], which is derived from harness spec data.
///
/// The owner receipt will use the reviewed owner plan ID; apply must verify the
/// published receipt against this provisional identity before writing the link.
///
/// # Errors
///
/// Returns an error for incompatible content, occupied paths, or unsafe roots.
#[allow(clippy::too_many_lines)]
pub fn plan_pending_link(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
    owner_plan: &InstallPlan,
) -> Result<InstallPlan> {
    if !matches!(
        resource.kind,
        ResourceKind::Instruction | ResourceKind::Skill
    ) || !linked_scope_allowed(target)
        || !linked_delivery_eligible_at(
            owner_target.harness,
            target.harness,
            resource.kind,
            target.scope,
        )
        || target.scope != owner_target.scope
        || target.project_id != owner_target.project_id
        || !target.available
        || !owner_target.available
        || owner_plan.resource_id != resource.id
        || owner_plan.target_id != owner_target.id
        || owner_plan.linked_alias.is_some()
        || owner_plan.shared_source.is_some()
        || (resource.kind == ResourceKind::Instruction
            && resource
                .instruction
                .as_ref()
                .is_some_and(|instruction| instruction.harness.is_some()))
    {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let owner = artifact_path(resource, bundle, owner_target)?;
    let alias = artifact_path(resource, bundle, target)?;
    crate::project_ownership::refuse_committed_files(resource, &alias)?;
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    let owner_digest = if resource.kind == ResourceKind::Instruction {
        let content = intended_content(resource, bundle, target)?;
        if content != intended_content(resource, bundle, owner_target)? {
            return Err(HarnessError::RenderedResourceChanged);
        }
        let digest = sha256(content);
        if owner_plan.changes.len() != 1
            || owner_plan.changes[0].path != owner.to_string_lossy()
            || owner_plan.changes[0].after_digest.as_deref() != Some(digest.as_str())
        {
            return Err(HarnessError::RenderedResourceChanged);
        }
        digest
    } else {
        let participants = &[owner_target.harness, target.harness];
        if owner_plan.shared_skill_harnesses.len() != participants.len()
            || !same_harness_set(&owner_plan.shared_skill_harnesses, participants)
        {
            return Err(HarnessError::RenderedResourceChanged);
        }
        let owner_rendered = render_shared_skill(
            resource,
            bundle,
            owner_target,
            participants,
            &owner.to_string_lossy(),
        )?;
        let alias_rendered = render_shared_skill(
            resource,
            bundle,
            target,
            participants,
            &owner.to_string_lossy(),
        )?;
        if owner_rendered.files != alias_rendered.files {
            return Err(HarnessError::RenderedResourceChanged);
        }
        if owner_plan.changes.len() != owner_rendered.files.len() {
            return Err(HarnessError::RenderedResourceChanged);
        }
        let entries = owner_rendered
            .files
            .iter()
            .map(|file| {
                let path = owner.join(safe_relative(&file.target_relative_path)?);
                let digest = sha256(&file.content);
                if !owner_plan.changes.iter().any(|change| {
                    change.path == path.to_string_lossy()
                        && change.after_digest.as_deref() == Some(digest.as_str())
                        && change.executable == file.executable
                }) {
                    return Err(HarnessError::RenderedResourceChanged);
                }
                Ok(crate::fingerprint::TargetArtifactEntry {
                    path: path.to_string_lossy().into_owned(),
                    digest,
                    executable: file.executable,
                    kind: TargetEntryKind::File,
                    size: file.content.len() as u64,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        target_fingerprint(&entries)
    };
    let owner_taken = !inspect_artifact(&owner_target.install_root(resource.kind), &owner)?
        .is_empty()
        || owner_plan.expected_target_fingerprint != target_fingerprint(&[])
        || owner_plan
            .changes
            .iter()
            .any(|change| change.kind != ChangeKind::Create);
    let alias_taken = !inspect_final_alias(&target.install_root(resource.kind), &alias)?.is_empty();
    // A global instruction file with other content in it is the user's (or another
    // Instruction's) to give up, so it is named as taken; anything else changed under the plan.
    if resource.kind == ResourceKind::Instruction && (alias_taken || owner_taken) {
        return Err(HarnessError::InstructionFileTaken {
            path: if alias_taken { alias } else { owner },
        });
    }
    if owner_taken || alias_taken {
        return Err(HarnessError::TargetChanged(alias));
    }
    let link_text = relative_link_text(&alias, &owner)?;
    let link = LinkedAlias {
        resource_kind: resource.kind,
        owner_target_id: owner_target.id.clone(),
        owner_receipt_id: domain::identifiers::InstallationId::try_new(owner_plan.id.clone())?,
        owner_path: owner.to_string_lossy().into_owned(),
        owner_digest,
        link_text,
        shared_skill_harnesses: owner_plan.shared_skill_harnesses.clone(),
        through_folder: false,
    };
    Ok(InstallPlan {
        id: Uuid::new_v4().to_string(),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        target_label: target.label.clone(),
        harness: target.harness,
        compatibility: Compatibility::Exact,
        compatibility_note: "Shares a verified native Resource with another Harness.".to_owned(),
        expected_target_fingerprint: target_fingerprint(&[]),
        shared_skill_harnesses: owner_plan.shared_skill_harnesses.clone(),
        shared_source: None,
        changes: vec![FileChange {
            path: alias.to_string_lossy().into_owned(),
            kind: ChangeKind::Create,
            before_digest: None,
            after_digest: Some(sha256(format!("symlink\0{}", link.link_text))),
            preview: "Share the verified Resource".to_owned(),
            size: 0,
            executable: false,
            binary: false,
        }],
        linked_alias: Some(link),
    })
}

/// Plans a final-path link without following or replacing an unowned destination.
///
/// # Errors
///
/// Returns an error when the target or owner changed or the destination is unsafe.
pub fn plan_linked_delivery(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    existing: Option<&InstallationReceipt>,
    link: LinkedAlias,
) -> Result<InstallPlan> {
    plan_link(resource, bundle, target, environment, existing, link, None)
}

/// Plans Replace of a taken global instruction file as a link.
///
/// The regular file at the alias path holding exactly `replaced_digest` is given up for the
/// link, as a plain Replace writes over it. The plan's Restore change is bound to that digest,
/// so apply replaces nothing else.
///
/// # Errors
///
/// Returns an error when the target or owner changed, or the file no longer holds those bytes.
pub fn plan_linked_replacement(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    link: LinkedAlias,
    replaced_digest: &str,
) -> Result<InstallPlan> {
    plan_link(
        resource,
        bundle,
        target,
        environment,
        None,
        link,
        Some(replaced_digest),
    )
}

fn plan_link(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    existing: Option<&InstallationReceipt>,
    mut link: LinkedAlias,
    replaced_digest: Option<&str>,
) -> Result<InstallPlan> {
    if !target.available {
        return Err(HarnessError::TargetUnavailable(target.id.to_string()));
    }
    if existing.is_none() && !linked_scope_allowed(target) && !link.through_folder {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let owner_target = confined_owner(environment, target, &link)?;
    // The owner may have been updated since the alias receipt was written: adopt the current
    // rendering's digest, then require the on-disk owner to match it. A changed digest makes
    // the plan an Update rather than a no-op.
    link.owner_digest = desired_owner_digest(resource, bundle, target, &owner_target, &link)?;
    let alias = verified_alias(resource, bundle, target, &owner_target, &link)?;
    crate::project_ownership::refuse_committed_files(resource, &alias)?;
    if link.through_folder {
        return plan_through_folder(resource, target, existing, link, &alias);
    }
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    let current = inspect_final_alias(&target.install_root(resource.kind), &alias)?;
    if existing.is_some_and(|receipt| {
        receipt.resource_id != resource.id
            || receipt.target_id != target.id
            || receipt.linked_alias.as_ref().is_none_or(|old| {
                old.owner_target_id != link.owner_target_id
                    || old.owner_receipt_id != link.owner_receipt_id
                    || old.owner_path != link.owner_path
                    || old.link_text != link.link_text
            })
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let in_sync = current.len() == 1
        && current[0].kind == TargetEntryKind::Symlink
        && validate_symlink_alias(
            &target.install_root(resource.kind),
            &alias,
            Path::new(&link.owner_path),
        )
        .is_ok()
        && fs::read_link(&alias).at(&alias)? == Path::new(&link.link_text);
    // Apply never replaces an occupied destination, so plan must not offer to either. A
    // first link over a global instruction file with other content in it names the file as
    // taken; only Replace gives up exactly the file it reviewed.
    let replaces_reviewed_file = replaced_digest.is_some_and(|digest| {
        resource.kind == ResourceKind::Instruction
            && current.len() == 1
            && current[0].kind == TargetEntryKind::File
            && current[0].digest == digest
    });
    if !current.is_empty() && !in_sync && !replaces_reviewed_file {
        if existing.is_none() && resource.kind == ResourceKind::Instruction {
            return Err(HarnessError::InstructionFileTaken { path: alias });
        }
        return Err(HarnessError::TargetChanged(alias));
    }
    let changes = if in_sync
        && existing.is_some_and(|receipt| receipt.linked_alias.as_ref() == Some(&link))
    {
        Vec::new()
    } else {
        vec![FileChange {
            path: alias.to_string_lossy().into_owned(),
            kind: if current.is_empty() {
                ChangeKind::Create
            } else if existing.is_some() {
                ChangeKind::Update
            } else {
                ChangeKind::Restore
            },
            before_digest: current.first().map(|entry| entry.digest.clone()),
            after_digest: Some(sha256(format!("symlink\0{}", link.link_text))),
            preview: "Share the verified Resource".to_owned(),
            size: 0,
            executable: false,
            binary: false,
        }]
    };
    Ok(InstallPlan {
        id: Uuid::new_v4().to_string(),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        target_label: target.label.clone(),
        harness: target.harness,
        compatibility: Compatibility::Exact,
        compatibility_note: "Shares a verified native Resource with another Harness.".to_owned(),
        expected_target_fingerprint: target_fingerprint(&current),
        shared_skill_harnesses: link.shared_skill_harnesses.clone(),
        shared_source: None,
        linked_alias: Some(link),
        changes,
    })
}

/// Plans a Target that reads its owner's copy through its own Project folder (`alias`, already
/// verified to lead to the owner's verified copy): nothing is written, and the plan records the
/// receipt that says so. A receipt already saying exactly this needs no change.
fn plan_through_folder(
    resource: &Resource,
    target: &HarnessTarget,
    existing: Option<&InstallationReceipt>,
    link: LinkedAlias,
    alias: &Path,
) -> Result<InstallPlan> {
    if existing.is_some_and(|receipt| {
        receipt.resource_id != resource.id
            || receipt.target_id != target.id
            || receipt.linked_alias.as_ref().is_none_or(|old| {
                !old.through_folder
                    || old.owner_target_id != link.owner_target_id
                    || old.owner_receipt_id != link.owner_receipt_id
                    || old.owner_path != link.owner_path
            })
    }) {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let changes = if existing.is_some_and(|receipt| receipt.linked_alias.as_ref() == Some(&link)) {
        Vec::new()
    } else {
        vec![FileChange {
            path: alias.to_string_lossy().into_owned(),
            kind: if existing.is_some() {
                ChangeKind::Update
            } else {
                ChangeKind::Create
            },
            before_digest: existing.map(|receipt| receipt.digest.clone()),
            after_digest: Some(link.owner_digest.clone()),
            preview: "Read the copy in the shared folder".to_owned(),
            size: 0,
            executable: false,
            binary: false,
        }]
    };
    Ok(InstallPlan {
        id: Uuid::new_v4().to_string(),
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        target_label: target.label.clone(),
        harness: target.harness,
        compatibility: Compatibility::Exact,
        compatibility_note: "Reads the copy in another Harness's folder.".to_owned(),
        expected_target_fingerprint: link.owner_digest.clone(),
        shared_skill_harnesses: link.shared_skill_harnesses.clone(),
        shared_source: None,
        linked_alias: Some(link),
        changes,
    })
}

/// Publishes a reviewed link, or adopts an already-verified one, and writes its receipt.
///
/// # Errors
///
/// Returns an error when the target, owner, or reviewed link changed since planning.
pub fn apply_linked_delivery(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    let link = plan
        .linked_alias
        .as_ref()
        .ok_or(HarnessError::RenderedResourceChanged)?;
    if existing.is_none() && !linked_scope_allowed(target) && !link.through_folder {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let alias = expected_link(resource, bundle, target, environment, link)?;
    crate::project_ownership::refuse_committed_files(resource, &alias)?;
    if link.through_folder {
        // Nothing is written: the receipt records that the owner's verified copy is read.
        if plan.resource_id != resource.id
            || plan.target_id != target.id
            || plan.harness != target.harness
            || plan.expected_target_fingerprint != link.owner_digest
        {
            return Err(HarnessError::TargetChanged(alias));
        }
        return receipt(
            resource,
            bundle,
            target,
            environment,
            existing,
            link.clone(),
            installed_at,
        );
    }
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    let current = inspect_final_alias(&target.install_root(resource.kind), &alias)?;
    if plan.resource_id != resource.id
        || plan.target_id != target.id
        || plan.harness != target.harness
        || target_fingerprint(&current) != plan.expected_target_fingerprint
    {
        return Err(HarnessError::TargetChanged(alias));
    }
    if current.is_empty() {
        create_symlink_alias(
            &target.install_root(resource.kind),
            &alias,
            Path::new(&link.owner_path),
            Path::new(&link.link_text),
        )?;
    } else if let Some(digest) = reviewed_replacement(resource, plan, &alias, &current) {
        replace_file_with_symlink_alias(
            &target.install_root(resource.kind),
            &alias,
            &replacement_quarantine(&alias, &plan.id)?,
            digest,
            Path::new(&link.owner_path),
            Path::new(&link.link_text),
        )?;
    }
    // An occupied destination is accepted only when `receipt` verifies it is exactly the
    // reviewed link, matching the Update/Restore plans produced by `plan_linked_delivery`, or
    // is the regular file a `plan_linked_replacement` Restore reviewed.
    receipt(
        resource,
        bundle,
        target,
        environment,
        existing,
        link.clone(),
        installed_at,
    )
}

/// The digest of the regular instruction file at `alias` that `plan` reviewed for Replace: a
/// first link's Restore change bound to exactly the file there now.
fn reviewed_replacement<'plan>(
    resource: &Resource,
    plan: &'plan InstallPlan,
    alias: &Path,
    current: &[crate::fingerprint::TargetArtifactEntry],
) -> Option<&'plan str> {
    if current.len() != 1 || current[0].kind != TargetEntryKind::File {
        return None;
    }
    planned_replacement(resource, plan, alias).filter(|digest| *digest == current[0].digest)
}

/// The digest of the instruction file `plan` gives up for Replace at `alias`: its first link's
/// Restore change.
fn planned_replacement<'plan>(
    resource: &Resource,
    plan: &'plan InstallPlan,
    alias: &Path,
) -> Option<&'plan str> {
    if resource.kind != ResourceKind::Instruction {
        return None;
    }
    plan.changes
        .iter()
        .find(|change| change.kind == ChangeKind::Restore && change.path == alias.to_string_lossy())
        .and_then(|change| change.before_digest.as_deref())
}

/// What an interrupted Replace of `plan` left: the alias, the reviewed digest, and the
/// quarantine name holding exactly those bytes. `None` when `plan` is no Replace, or nothing
/// with the reviewed bytes waits at its quarantine.
fn interrupted_replacement<'plan>(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &'plan InstallPlan,
) -> Result<Option<(PathBuf, &'plan str, PathBuf)>> {
    let Some(link) = plan
        .linked_alias
        .as_ref()
        .filter(|link| !link.through_folder)
    else {
        return Ok(None);
    };
    let alias = expected_link(resource, bundle, target, environment, link)?;
    let Some(digest) = planned_replacement(resource, plan, &alias) else {
        return Ok(None);
    };
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    let quarantine = replacement_quarantine(&alias, &plan.id)?;
    if !quarantine_holds(&target.install_root(resource.kind), &quarantine, digest)? {
        return Ok(None);
    }
    Ok(Some((alias, digest, quarantine)))
}

/// Whether a Replace of `plan` was interrupted before it made the link.
///
/// The alias is empty and the quarantine holds exactly the reviewed bytes. Recovery finishes
/// such a Replace with [`finish_interrupted_replacement`].
///
/// # Errors
///
/// Returns an error when the owner or the paths can no longer be verified.
pub fn replacement_awaits_link(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &InstallPlan,
) -> Result<bool> {
    let Some((alias, _, _)) = interrupted_replacement(resource, bundle, target, environment, plan)?
    else {
        return Ok(false);
    };
    Ok(inspect_final_alias(&target.install_root(resource.kind), &alias)?.is_empty())
}

/// Finishes a Replace of `plan` a process died in.
///
/// Makes the reviewed link if the alias is still empty, then deletes the quarantined file once
/// the link is verified and the file still holds exactly the reviewed bytes (which the Library
/// keeps, as Replace requires). Anything else is left untouched.
///
/// # Errors
///
/// Returns an error when the owner or the paths can no longer be verified, or the filesystem
/// cannot make the link or delete the file.
pub fn finish_interrupted_replacement(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &InstallPlan,
) -> Result<()> {
    let Some((alias, digest, quarantine)) =
        interrupted_replacement(resource, bundle, target, environment, plan)?
    else {
        return Ok(());
    };
    let root = target.install_root(resource.kind);
    let link = plan
        .linked_alias
        .as_ref()
        .ok_or(HarnessError::RenderedResourceChanged)?;
    if inspect_final_alias(&root, &alias)?.is_empty() {
        create_symlink_alias(
            &root,
            &alias,
            Path::new(&link.owner_path),
            Path::new(&link.link_text),
        )?;
    }
    if inspect_linked_install_plan(resource, bundle, target, environment, plan)?
        == TargetObservation::InSync
    {
        discard_quarantine(&root, &quarantine, digest)?;
    }
    Ok(())
}

/// Restores the file a Replace of `plan` moved aside, when recovery gives up on finishing it.
///
/// Needs no owner: the alias is the path the plan's Restore change names. The file is put back
/// only while nothing is at the alias and it holds exactly the reviewed bytes.
///
/// # Errors
///
/// Returns an error when the paths escape the Target or the filesystem cannot restore the file.
pub fn restore_interrupted_replacement(
    resource: &Resource,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> Result<()> {
    if plan
        .linked_alias
        .as_ref()
        .is_none_or(|link| link.through_folder)
        || resource.kind != ResourceKind::Instruction
    {
        return Ok(());
    }
    let Some(change) = plan
        .changes
        .iter()
        .find(|change| change.kind == ChangeKind::Restore)
    else {
        return Ok(());
    };
    let Some(digest) = change.before_digest.as_deref() else {
        return Ok(());
    };
    let alias = PathBuf::from(&change.path);
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    restore_quarantine(
        &target.install_root(resource.kind),
        &alias,
        &replacement_quarantine(&alias, &plan.id)?,
        digest,
    )
}

/// Reconstructs a receipt only after the planned alias and owner are verified.
///
/// # Errors
///
/// Returns an error when the linked installation differs from the recorded plan.
pub fn reconstruct_linked_receipt(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &InstallPlan,
    existing: Option<&InstallationReceipt>,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    if inspect_linked_install_plan(resource, bundle, target, environment, plan)?
        != TargetObservation::InSync
    {
        return Err(HarnessError::TargetChanged(artifact_path(
            resource, bundle, target,
        )?));
    }
    receipt(
        resource,
        bundle,
        target,
        environment,
        existing,
        plan.linked_alias
            .clone()
            .ok_or(HarnessError::RenderedResourceChanged)?,
        installed_at,
    )
}

/// Observes a reviewed link plan without mutating the alias or owner.
///
/// # Errors
///
/// Returns an error when the owner or reviewed link can no longer be verified.
pub fn inspect_linked_install_plan(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    plan: &InstallPlan,
) -> Result<TargetObservation> {
    let link = plan
        .linked_alias
        .as_ref()
        .ok_or(HarnessError::RenderedResourceChanged)?;
    let alias = expected_link(resource, bundle, target, environment, link)?;
    if link.through_folder {
        // `expected_link` verified the shared folder and the owner's copy.
        return Ok(TargetObservation::InSync);
    }
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, &alias)?;
    let current = inspect_final_alias(&target.install_root(resource.kind), &alias)?;
    if current.is_empty() {
        return Ok(TargetObservation::Missing);
    }
    if current.len() == 1
        && current[0].kind == TargetEntryKind::Symlink
        && fs::read_link(&alias).at(&alias)? == Path::new(&link.link_text)
        && validate_symlink_alias(
            &target.install_root(resource.kind),
            &alias,
            Path::new(&link.owner_path),
        )
        .is_ok()
    {
        Ok(TargetObservation::InSync)
    } else {
        Ok(TargetObservation::Modified)
    }
}

/// Observes a linked installation, re-confining its owner before trusting it.
///
/// # Errors
///
/// Returns an error when the receipt does not belong to the target or the alias is unsafe.
pub fn inspect_linked_installation(
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    receipt: &InstallationReceipt,
) -> Result<TargetObservation> {
    let link = receipt
        .linked_alias
        .as_ref()
        .ok_or(HarnessError::ReceiptTargetMismatch)?;
    if receipt.target_id != target.id {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    if receipt.harness != target.harness || receipt.scope != target.scope {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let alias = Path::new(&receipt.artifact_root);
    if link.through_folder {
        return inspect_through_folder(target, environment, receipt, link);
    }
    crate::filesystem::confinement::validate_unlinked_project_artifact(target, alias)?;
    let current = inspect_final_alias(&target.install_root(link.resource_kind), alias)?;
    if current.is_empty() {
        return Ok(TargetObservation::Missing);
    }
    if current.len() != 1
        || current[0].kind != TargetEntryKind::Symlink
        || target_fingerprint(&current) != receipt.digest
        || fs::read_link(alias).at(alias)? != Path::new(&link.link_text)
        || validate_symlink_alias(
            &target.install_root(link.resource_kind),
            alias,
            Path::new(&link.owner_path),
        )
        .is_err()
    {
        return Ok(TargetObservation::Modified);
    }
    if confined_owner(environment, target, link)
        .and_then(|owner_target| validate_owner(&owner_target, link))
        .is_err()
    {
        return Ok(TargetObservation::Modified);
    }
    Ok(TargetObservation::InSync)
}

/// Observes a Target reading its owner's copy through its own Project folder: in sync while
/// the folder still leads to the owner's folder and the copy there is the one recorded,
/// missing once that copy is gone, modified otherwise.
fn inspect_through_folder(
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    receipt: &InstallationReceipt,
    link: &LinkedAlias,
) -> Result<TargetObservation> {
    let owner_target = confined_owner(environment, target, link)?;
    let owner = Path::new(&link.owner_path);
    if alias_verification::verify_through_folder(
        target,
        &owner_target,
        Path::new(&receipt.artifact_root),
        owner,
    )
    .is_err()
        || receipt.digest != link.owner_digest
    {
        return Ok(TargetObservation::Modified);
    }
    if inspect_artifact(&owner_target.install_root(link.resource_kind), owner)?.is_empty() {
        return Ok(TargetObservation::Missing);
    }
    Ok(if validate_owner(&owner_target, link).is_ok() {
        TargetObservation::InSync
    } else {
        TargetObservation::Modified
    })
}

/// Removes a verified linked alias without touching its owner.
///
/// # Errors
///
/// Returns an error unless the alias and owner are exactly as recorded.
pub fn remove_linked_installation(
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    receipt: &InstallationReceipt,
) -> Result<()> {
    if inspect_linked_installation(target, environment, receipt)? != TargetObservation::InSync {
        return Err(HarnessError::UnsafeRemoval(PathBuf::from(
            &receipt.artifact_root,
        )));
    }
    remove_link_to_changed_copy(target, receipt)
}

/// Removes the link a linked alias's `receipt` records to a copy the person changed and
/// confirmed deleting.
///
/// The caller moves that copy to the Trash itself: the link must still lead to the recorded
/// owner, but the owner's content is not checked. A Target reading the copy through its own
/// Project folder owns no link, so nothing is removed for it.
///
/// # Errors
///
/// Returns an error when the receipt does not match its Target or is not a linked alias, or the
/// link no longer leads to the recorded owner.
pub fn remove_link_to_changed_copy(
    target: &HarnessTarget,
    receipt: &InstallationReceipt,
) -> Result<()> {
    if receipt.target_id != target.id {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    if receipt.harness != target.harness || receipt.scope != target.scope {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let link = receipt
        .linked_alias
        .as_ref()
        .ok_or(HarnessError::ReceiptTargetMismatch)?;
    if link.through_folder {
        // The alias owns nothing on disk: dropping its receipt leaves the owner's copy as is.
        return Ok(());
    }
    crate::filesystem::confinement::validate_unlinked_project_artifact(
        target,
        Path::new(&receipt.artifact_root),
    )?;
    remove_symlink_alias(
        &target.install_root(link.resource_kind),
        Path::new(&receipt.artifact_root),
        Path::new(&link.owner_path),
    )
}

#[cfg(all(test, unix))]
mod tests {
    use domain::harness::HarnessId;
    use std::os::unix::fs::symlink;

    use domain::resource::{
        RepresentationFormat, ResourceFields, ResourceFile, ResourceOrigin, Scope,
    };
    use engine::canonical_bundle::CanonicalBundleFile;
    use tempfile::TempDir;

    use super::*;
    use crate::inventory::HarnessEnvironment;
    use crate::inventory::linked_owner_target;
    use crate::workflow::{
        apply_install, plan_install, plan_shared_skill_install, same_harness_set,
    };

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    const INSTALLED_AT: &str = "2026-09-25T00:00:00Z";

    fn resource(kind: ResourceKind) -> std::result::Result<Resource, Box<dyn std::error::Error>> {
        let entrypoint = match kind {
            ResourceKind::Skill => "SKILL.md",
            _ => "INSTRUCTIONS.md",
        };
        let content = "# Shared\n\nFollow the shared rules.\n";
        Ok(Resource::try_from_fields(ResourceFields {
            invocation_policy: domain::resource::InvocationPolicy::default(),
            instruction: None,
            id: crate::test_id("resource-shared"),
            name: "Shared".to_owned(),
            slug: crate::test_id("shared"),
            description: "Shared rules.".to_owned(),
            kind,
            version: "1.0.0".to_owned(),
            author: "You".to_owned(),
            tags: vec![],
            created_at: "2026-09-25T00:00:00.000Z".to_owned(),
            updated_at: "2026-09-25T00:00:00.000Z".to_owned(),
            origin: ResourceOrigin::Created,
            format: RepresentationFormat::PortableMarkdown,
            entrypoint_path: entrypoint.to_owned(),
            entrypoint_content: content.to_owned(),
            bundle_digest: crate::test_id("bundle"),
            files: vec![ResourceFile {
                relative_path: entrypoint.to_owned(),
                digest: "bundle".to_owned(),
                size: content.len() as u64,
                media_type: "text/markdown".to_owned(),
                executable: false,
            }],
            sources: vec![],
        })?)
    }

    fn bundle(
        resource: &Resource,
    ) -> std::result::Result<CanonicalBundle, Box<dyn std::error::Error>> {
        Ok(CanonicalBundle::from_verified_files(vec![
            CanonicalBundleFile {
                relative_path: resource.entrypoint_path.clone(),
                content: resource.entrypoint_content.as_bytes().to_vec(),
                executable: false,
                media_type: "text/markdown".to_owned(),
            },
        ])?)
    }

    struct Fixture {
        home: TempDir,
        environment: HarnessEnvironment,
        alias: HarnessTarget,
        owner: HarnessTarget,
        resource: Resource,
        bundle: CanonicalBundle,
    }

    fn user_target(
        environment: &HarnessEnvironment,
        harness: HarnessId,
    ) -> std::result::Result<HarnessTarget, Box<dyn std::error::Error>> {
        let stub = HarnessTarget {
            id: crate::test_id("stub"),
            harness,
            scope: Scope::User,
            label: String::new(),
            root_path: String::new(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: None,
            available: true,
        };
        let id = format!("{}:user:user", harness.wire_value());
        Ok(linked_owner_target(environment, &stub, &id).ok_or("missing user target")?)
    }

    fn fixture(kind: ResourceKind) -> std::result::Result<Fixture, Box<dyn std::error::Error>> {
        let home = TempDir::new()?;
        for directory in [".claude/skills", ".codex", ".agents/skills"] {
            fs::create_dir_all(home.path().join(directory))?;
        }
        let environment = HarnessEnvironment::for_home(home.path());
        let alias = user_target(&environment, HarnessId::ClaudeCode)?;
        let owner = user_target(&environment, HarnessId::Codex)?;
        let resource = resource(kind)?;
        let bundle = bundle(&resource)?;
        Ok(Fixture {
            home,
            environment,
            alias,
            owner,
            resource,
            bundle,
        })
    }

    fn install_owner(
        fixture: &Fixture,
    ) -> std::result::Result<InstallationReceipt, Box<dyn std::error::Error>> {
        let plan = plan_install(&fixture.resource, &fixture.bundle, &fixture.owner, None)?;
        Ok(apply_install(
            &fixture.resource,
            &fixture.bundle,
            &fixture.owner,
            &plan,
            None,
            INSTALLED_AT,
        )?)
    }

    fn owner_link(
        fixture: &Fixture,
    ) -> std::result::Result<LinkedAlias, Box<dyn std::error::Error>> {
        let owner_receipt = install_owner(fixture)?;
        Ok(link_from_owner(
            &fixture.resource,
            &fixture.bundle,
            &fixture.alias,
            &fixture.owner,
            &owner_receipt,
        )?)
    }

    fn alias_path(fixture: &Fixture) -> std::result::Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(artifact_path(
            &fixture.resource,
            &fixture.bundle,
            &fixture.alias,
        )?)
    }

    fn plan_alias(
        fixture: &Fixture,
        existing: Option<&InstallationReceipt>,
        link: LinkedAlias,
    ) -> Result<InstallPlan> {
        plan_linked_delivery(
            &fixture.resource,
            &fixture.bundle,
            &fixture.alias,
            &fixture.environment,
            existing,
            link,
        )
    }

    fn apply_alias(
        fixture: &Fixture,
        plan: &InstallPlan,
        existing: Option<&InstallationReceipt>,
    ) -> Result<InstallationReceipt> {
        apply_linked_delivery(
            &fixture.resource,
            &fixture.bundle,
            &fixture.alias,
            &fixture.environment,
            plan,
            existing,
            INSTALLED_AT,
        )
    }

    fn inspect_alias(
        fixture: &Fixture,
        receipt: &InstallationReceipt,
    ) -> Result<TargetObservation> {
        inspect_linked_installation(&fixture.alias, &fixture.environment, receipt)
    }

    fn remove_alias(fixture: &Fixture, receipt: &InstallationReceipt) -> Result<()> {
        remove_linked_installation(&fixture.alias, &fixture.environment, receipt)
    }

    fn install_alias(
        fixture: &Fixture,
    ) -> std::result::Result<InstallationReceipt, Box<dyn std::error::Error>> {
        let plan = plan_alias(fixture, None, owner_link(fixture)?)?;
        Ok(apply_alias(fixture, &plan, None)?)
    }

    #[test]
    fn relative_link_text_uses_canonical_ancestors_across_symlinks() -> TestResult {
        let root = TempDir::new()?;
        let real = root.path().join("real");
        fs::create_dir_all(real.join("claude"))?;
        fs::create_dir_all(real.join("codex"))?;
        symlink(&real, root.path().join("link"))?;
        let alias = root.path().join("link/claude/CLAUDE.md");
        let owner = real.join("codex/AGENTS.md");
        assert_eq!(relative_link_text(&alias, &owner)?, "../codex/AGENTS.md");
        // A canonical (`/private/var`) and non-canonical (`/var`) spelling agree.
        let canonical_owner = fs::canonicalize(&real)?.join("codex/AGENTS.md");
        assert_eq!(
            relative_link_text(&alias, &canonical_owner)?,
            "../codex/AGENTS.md"
        );
        assert_eq!(
            relative_link_text(&real.join("codex/CLAUDE.md"), &owner)?,
            "AGENTS.md"
        );
        Ok(())
    }

    #[test]
    fn relative_link_text_plans_through_missing_ancestors() -> TestResult {
        let root = TempDir::new()?;
        let alias = root.path().join("a/b/CLAUDE.md");
        let owner = root.path().join("x/y/AGENTS.md");
        assert_eq!(relative_link_text(&alias, &owner)?, "../../x/y/AGENTS.md");
        fs::write(root.path().join("file"), "not a directory")?;
        assert!(relative_link_text(&root.path().join("file/missing/CLAUDE.md"), &owner).is_err());
        Ok(())
    }

    #[test]
    fn linked_owner_outside_the_owner_root_is_not_trusted() -> TestResult {
        let fixture = fixture(ResourceKind::Instruction)?;
        let receipt = install_alias(&fixture)?;
        assert_eq!(
            inspect_alias(&fixture, &receipt)?,
            TargetObservation::InSync
        );
        let alias = alias_path(&fixture)?;
        let content = fs::read(fixture.home.path().join(".codex/AGENTS.md"))?;
        let evil = fixture.home.path().join("evil/AGENTS.md");
        fs::create_dir_all(fixture.home.path().join("evil"))?;
        fs::write(&evil, content)?;
        fs::remove_file(&alias)?;
        let link_text = relative_link_text(&alias, &evil)?;
        symlink(&link_text, &alias)?;
        let mut tampered = receipt;
        let link = tampered.linked_alias.as_mut().ok_or("missing link")?;
        link.owner_path = evil.to_string_lossy().into_owned();
        link.link_text = link_text;
        tampered.digest = target_fingerprint(&inspect_final_alias(
            &fixture.alias.install_root(ResourceKind::Instruction),
            &alias,
        )?);
        assert!(!matches!(
            inspect_alias(&fixture, &tampered),
            Ok(TargetObservation::InSync)
        ));
        assert!(remove_alias(&fixture, &tampered).is_err());
        assert!(fs::symlink_metadata(&alias)?.file_type().is_symlink());
        let tampered_link = tampered.linked_alias.clone().ok_or("missing link")?;
        assert!(plan_alias(&fixture, Some(&tampered), tampered_link).is_err());
        Ok(())
    }

    #[test]
    fn occupied_unmanaged_alias_is_blocked_at_plan_time() -> TestResult {
        let fixture = fixture(ResourceKind::Instruction)?;
        let link = owner_link(&fixture)?;
        let alias = alias_path(&fixture)?;
        fs::write(&alias, "# User instructions\n")?;
        let refused = plan_alias(&fixture, None, link);
        assert!(
            matches!(&refused, Err(HarnessError::InstructionFileTaken { path }) if *path == alias),
            "{refused:?}"
        );
        assert_eq!(
            refused.err().map(|error| error.to_string()),
            Some(format!("{} already has other content", alias.display()))
        );
        assert_eq!(fs::read_to_string(&alias)?, "# User instructions\n");
        Ok(())
    }

    /// A first linked delivery whose alias already holds the user's own instruction file is
    /// refused as a taken file, and nothing is written.
    #[test]
    fn a_pending_link_over_a_taken_instruction_file_is_refused() -> TestResult {
        let fixture = fixture(ResourceKind::Instruction)?;
        let alias = alias_path(&fixture)?;
        fs::write(&alias, "# Global notes\n")?;
        let owner_plan = plan_install(&fixture.resource, &fixture.bundle, &fixture.owner, None)?;
        let refused = plan_pending_link(
            &fixture.resource,
            &fixture.bundle,
            &fixture.alias,
            &fixture.owner,
            &owner_plan,
        );
        assert!(
            matches!(&refused, Err(HarnessError::InstructionFileTaken { path }) if *path == alias),
            "{refused:?}"
        );
        assert_eq!(fs::read_to_string(&alias)?, "# Global notes\n");
        assert!(!fixture.home.path().join(".codex/AGENTS.md").exists());
        Ok(())
    }

    #[test]
    fn existing_verified_link_without_receipt_plans_and_applies() -> TestResult {
        let fixture = fixture(ResourceKind::Instruction)?;
        let link = owner_link(&fixture)?;
        let alias = alias_path(&fixture)?;
        symlink(&link.link_text, &alias)?;
        let plan = plan_alias(&fixture, None, link)?;
        let receipt = apply_alias(&fixture, &plan, None)?;
        assert_eq!(
            inspect_alias(&fixture, &receipt)?,
            TargetObservation::InSync
        );
        Ok(())
    }

    #[test]
    fn stale_owner_digest_is_refreshed_as_an_update_and_forged_digests_are_rejected() -> TestResult
    {
        let fixture = fixture(ResourceKind::Instruction)?;
        let receipt = install_alias(&fixture)?;
        let current = receipt.linked_alias.clone().ok_or("missing link")?;
        let mut stale = receipt;
        stale
            .linked_alias
            .as_mut()
            .ok_or("missing link")?
            .owner_digest = "stale".to_owned();
        let stale_link = stale.linked_alias.clone().ok_or("missing link")?;
        let plan = plan_alias(&fixture, Some(&stale), stale_link)?;
        assert_eq!(plan.changes.len(), 1);
        assert_eq!(plan.changes[0].kind, ChangeKind::Update);
        assert_eq!(plan.linked_alias.as_ref(), Some(&current));
        let mut forged = plan;
        forged
            .linked_alias
            .as_mut()
            .ok_or("missing link")?
            .owner_digest = "forged".to_owned();
        assert!(apply_alias(&fixture, &forged, Some(&stale)).is_err());
        Ok(())
    }

    #[test]
    fn shared_skill_participants_are_order_independent() -> TestResult {
        assert!(same_harness_set(
            &[HarnessId::Codex, HarnessId::ClaudeCode],
            &[HarnessId::ClaudeCode, HarnessId::Codex]
        ));
        assert!(!same_harness_set(
            &[HarnessId::Codex, HarnessId::ClaudeCode],
            &[HarnessId::Codex, HarnessId::Cursor]
        ));
        let fixture = fixture(ResourceKind::Skill)?;
        let fingerprints = [
            [HarnessId::Codex, HarnessId::ClaudeCode],
            [HarnessId::ClaudeCode, HarnessId::Codex],
        ]
        .map(|participants| {
            plan_shared_skill_install(
                &fixture.resource,
                &fixture.bundle,
                &fixture.owner,
                &participants,
            )
            .map(|plan| crate::workflow::planned_target_fingerprint(&plan))
        });
        let [first, second] = fingerprints;
        assert_eq!(first?, second?);
        Ok(())
    }

    #[test]
    fn project_scope_never_uses_symlink_delivery() -> TestResult {
        let root = TempDir::new()?;
        let project = root.path().join("project");
        fs::create_dir_all(project.join(".claude"))?;
        fs::create_dir_all(project.join(".codex"))?;
        let environment = HarnessEnvironment::for_home(root.path().join("home"));
        let stub = HarnessTarget {
            id: crate::test_id("stub"),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            label: String::new(),
            root_path: project.to_string_lossy().into_owned(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: Some("project".to_owned()),
            available: true,
        };
        let mut alias = linked_owner_target(&environment, &stub, "claude-code:project:project")
            .ok_or("missing alias")?;
        let mut owner = linked_owner_target(&environment, &stub, "codex:project:project")
            .ok_or("missing owner")?;
        alias.available = true;
        owner.available = true;
        let resource = resource(ResourceKind::Instruction)?;
        let bundle = bundle(&resource)?;
        let owner_plan = plan_install(&resource, &bundle, &owner, None)?;
        assert!(plan_pending_link(&resource, &bundle, &alias, &owner, &owner_plan).is_err());
        let owner_receipt =
            apply_install(&resource, &bundle, &owner, &owner_plan, None, INSTALLED_AT)?;
        assert!(link_from_owner(&resource, &bundle, &alias, &owner, &owner_receipt).is_err());
        Ok(())
    }

    /// A Project Target's linked receipt whose folder now leads out of the Project is refused
    /// for inspection and removal, and the link there is left alone.
    #[test]
    fn a_project_linked_receipt_reached_through_a_link_out_is_refused() -> TestResult {
        let root = TempDir::new()?;
        let project = root.path().join("project");
        let outside = root.path().join("outside");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(outside.join("owner"))?;
        let project = project.canonicalize()?;
        fs::write(outside.join("owner/CLAUDE.md"), "# Owner\n")?;
        symlink("owner/CLAUDE.md", outside.join("CLAUDE.md"))?;
        symlink(&outside, project.join(".claude"))?;
        let alias = project.join(".claude/CLAUDE.md");
        let target = HarnessTarget {
            id: crate::test_id("claude-code:project:project"),
            harness: HarnessId::ClaudeCode,
            scope: Scope::Project,
            label: String::new(),
            root_path: project.to_string_lossy().into_owned(),
            install_roots: domain::installation::ResourceInstallRoots::default(),
            project_id: Some("project".to_owned()),
            available: true,
        };
        let receipt = InstallationReceipt {
            id: crate::test_id("receipt"),
            resource_id: crate::test_id("resource-shared"),
            target_id: target.id.clone(),
            harness: target.harness,
            scope: Scope::Project,
            target_label: String::new(),
            absolute_path: alias.to_string_lossy().into_owned(),
            artifact_root: alias.to_string_lossy().into_owned(),
            digest: String::new(),
            files: Vec::new(),
            installed_at: INSTALLED_AT.to_owned(),
            status: domain::installation::InstallationStatus::InSync,
            shared_skill_harnesses: Vec::new(),
            linked_alias: Some(LinkedAlias {
                resource_kind: ResourceKind::Instruction,
                owner_target_id: crate::test_id("codex:project:project"),
                owner_receipt_id: crate::test_id("owner-receipt"),
                owner_path: outside
                    .join("owner/CLAUDE.md")
                    .to_string_lossy()
                    .into_owned(),
                owner_digest: String::new(),
                link_text: "owner/CLAUDE.md".to_owned(),
                shared_skill_harnesses: Vec::new(),
                through_folder: false,
            }),
        };
        let environment = HarnessEnvironment::for_home(root.path().join("home"));
        assert!(inspect_linked_installation(&target, &environment, &receipt).is_err());
        assert!(remove_linked_installation(&target, &environment, &receipt).is_err());
        assert!(
            fs::symlink_metadata(outside.join("CLAUDE.md"))?
                .file_type()
                .is_symlink()
        );
        Ok(())
    }
}
