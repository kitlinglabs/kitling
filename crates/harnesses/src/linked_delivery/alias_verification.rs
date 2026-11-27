//! Owner confinement, alias verification, and linked receipt construction.

use super::link_paths::{
    artifact_path, desired_owner_digest, relative_link_text, render_skill_delivery,
};
use crate::error::IoContext as _;
use crate::filesystem::{
    confinement::{safe_relative, validate_confined_absolute},
    inspect_artifact,
    inspection::inspect_final_alias,
    validate_symlink_alias,
};
use crate::inventory::linked_owner_target;
use crate::{
    error::{HarnessError, Result},
    fingerprint::{TargetEntryKind, sha256, target_fingerprint},
    inventory::HarnessEnvironment,
};
use domain::{
    installation::{
        HarnessTarget, InstallationReceipt, InstallationStatus, LinkedAlias, ReceiptFile,
    },
    resource::{Resource, ResourceKind},
};
use engine::canonical_bundle::CanonicalBundle;
use std::fs;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

/// Resolves the owner target from the environment and re-confines the recorded owner path.
///
/// Receipt and plan paths are persisted data, so the owner must sit below the owner target's
/// approved install root and pass the same ancestor checks as any other tracked artifact.
pub(super) fn confined_owner(
    environment: &HarnessEnvironment,
    target: &HarnessTarget,
    link: &LinkedAlias,
) -> Result<HarnessTarget> {
    let owner_target = linked_owner_target(environment, target, &link.owner_target_id)
        .ok_or(HarnessError::ReceiptTargetMismatch)?;
    if owner_target.id == target.id
        || owner_target.scope != target.scope
        || owner_target.project_id != target.project_id
    {
        return Err(HarnessError::ReceiptTargetMismatch);
    }
    let owner = Path::new(&link.owner_path);
    if owner
        .components()
        .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
    {
        return Err(HarnessError::UnsafeRelativePath(link.owner_path.clone()));
    }
    validate_confined_absolute(&owner_target.install_root(link.resource_kind), owner)?;
    Ok(owner_target)
}

pub(super) fn validate_owner(owner_target: &HarnessTarget, link: &LinkedAlias) -> Result<()> {
    let owner = Path::new(&link.owner_path);
    let observed = inspect_artifact(&owner_target.install_root(link.resource_kind), owner)?;
    let matches = if link.resource_kind == ResourceKind::Skill {
        !observed.is_empty()
            && observed
                .iter()
                .all(|entry| entry.kind == TargetEntryKind::File)
            && target_fingerprint(&observed) == link.owner_digest
    } else {
        observed.len() == 1
            && observed[0].kind == TargetEntryKind::File
            && observed[0].digest == link.owner_digest
    };
    if !matches {
        return Err(HarnessError::TargetChanged(owner.to_path_buf()));
    }
    Ok(())
}

/// Verifies the alias path, link text, and on-disk owner for an already-trusted owner digest.
pub(super) fn verified_alias(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
    link: &LinkedAlias,
) -> Result<PathBuf> {
    let owner = Path::new(&link.owner_path);
    if resource.kind != link.resource_kind
        || artifact_path(resource, bundle, owner_target)? != owner
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let alias = artifact_path(resource, bundle, target)?;
    if link.through_folder {
        if !link.link_text.is_empty() {
            return Err(HarnessError::RenderedResourceChanged);
        }
        verify_through_folder(target, owner_target, &alias, owner)?;
    } else if relative_link_text(&alias, owner)? != link.link_text {
        return Err(HarnessError::RenderedResourceChanged);
    }
    validate_owner(owner_target, link)?;
    Ok(alias)
}

/// Verifies that the alias Target's artifact `alias` is the owner's `owner`, reached through
/// the alias's own Project folder: that folder is a link inside the Project into the owner
/// Target's own folder, which is reached through no link.
pub(super) fn verify_through_folder(
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
    alias: &Path,
    owner: &Path,
) -> Result<()> {
    let changed = || HarnessError::TargetChanged(alias.to_path_buf());
    let (Some(alias_folder), Some(owner_folder)) = (alias.parent(), owner.parent()) else {
        return Err(changed());
    };
    if target.scope != domain::resource::Scope::Project
        || owner_target.scope != target.scope
        || owner_target.project_id != target.project_id
        || owner_target.root_path != target.root_path
        || alias.file_name() != owner.file_name()
    {
        return Err(changed());
    }
    match crate::filesystem::confinement::project_folder_owner(
        target.harness,
        Path::new(&target.root_path),
        alias_folder,
    )? {
        Some((harness, folder)) if harness == owner_target.harness && folder == owner_folder => {
            Ok(())
        }
        _ => Err(changed()),
    }
}

/// Verifies a reviewed link, including that its owner digest still matches the rendering.
pub(super) fn expected_link(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    link: &LinkedAlias,
) -> Result<PathBuf> {
    let owner_target = confined_owner(environment, target, link)?;
    if desired_owner_digest(resource, bundle, target, &owner_target, link)? != link.owner_digest {
        return Err(HarnessError::RenderedResourceChanged);
    }
    verified_alias(resource, bundle, target, &owner_target, link)
}

pub(super) fn receipt(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    environment: &HarnessEnvironment,
    existing: Option<&InstallationReceipt>,
    link: LinkedAlias,
    installed_at: &str,
) -> Result<InstallationReceipt> {
    let alias = expected_link(resource, bundle, target, environment, &link)?;
    let digest = if link.through_folder {
        // Nothing of the alias's own: it reads the owner's verified copy.
        link.owner_digest.clone()
    } else {
        validate_symlink_alias(
            &target.install_root(resource.kind),
            &alias,
            Path::new(&link.owner_path),
        )?;
        if fs::read_link(&alias).at(&alias)? != Path::new(&link.link_text) {
            return Err(HarnessError::TargetChanged(alias));
        }
        target_fingerprint(&inspect_final_alias(
            &target.install_root(resource.kind),
            &alias,
        )?)
    };
    let files = if resource.kind == ResourceKind::Skill {
        render_skill_delivery(
            resource,
            bundle,
            target,
            &link.shared_skill_harnesses,
            Path::new(&link.owner_path),
        )?
        .files
        .into_iter()
        .map(|file| {
            let relative = safe_relative(&file.target_relative_path)?;
            Ok(ReceiptFile {
                relative_path: file.target_relative_path,
                absolute_path: alias.join(relative).to_string_lossy().into_owned(),
                digest: sha256(&file.content),
                executable: file.executable,
            })
        })
        .collect::<Result<Vec<_>>>()?
    } else {
        vec![ReceiptFile {
            relative_path: alias
                .file_name()
                .ok_or_else(|| HarnessError::TargetShape(alias.clone()))?
                .to_string_lossy()
                .into_owned(),
            absolute_path: alias.to_string_lossy().into_owned(),
            digest: link.owner_digest.clone(),
            executable: false,
        }]
    };
    let absolute_path = files
        .iter()
        .find(|file| file.relative_path == resource.entrypoint_path)
        .or_else(|| files.first())
        .map_or_else(
            || alias.to_string_lossy().into_owned(),
            |file| file.absolute_path.clone(),
        );
    Ok(InstallationReceipt {
        id: existing.map_or_else(
            || domain::identifiers::InstallationId::try_new(Uuid::new_v4().to_string()),
            |receipt| Ok(receipt.id.clone()),
        )?,
        resource_id: resource.id.clone(),
        target_id: target.id.clone(),
        harness: target.harness,
        scope: target.scope,
        target_label: target.label.clone(),
        absolute_path,
        artifact_root: alias.to_string_lossy().into_owned(),
        digest,
        files,
        installed_at: installed_at.to_owned(),
        status: InstallationStatus::InSync,
        shared_skill_harnesses: link.shared_skill_harnesses.clone(),
        linked_alias: Some(link),
    })
}
