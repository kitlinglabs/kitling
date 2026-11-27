//! Artifact paths, intended content, and relative link text for linked delivery.

use crate::catalog::{TargetArtifact, render, render_shared_skill};
use crate::error::IoContext as _;
use crate::filesystem::{
    confinement::{safe_relative, validate_confined_absolute},
    inspect_artifact,
};
use crate::spec::linked_delivery_eligible;
use crate::{
    error::{HarnessError, Result},
    fingerprint::{TargetEntryKind, sha256, target_fingerprint},
};
use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, LinkedAlias},
    resource::{Resource, ResourceKind, Scope},
};
use engine::canonical_bundle::CanonicalBundle;
use std::fs;
use std::path::{Component, Path, PathBuf};

pub(super) fn artifact_path(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<PathBuf> {
    let rendered = render(resource, bundle, target)?;
    if !matches!(
        resource.kind,
        ResourceKind::Instruction | ResourceKind::Skill
    ) || rendered.directory != (resource.kind == ResourceKind::Skill)
        || rendered.files.is_empty()
    {
        return Err(HarnessError::RenderedResourceChanged);
    }
    let root = target.install_root(resource.kind);
    let path = root.join(safe_relative(&rendered.artifact_relative_path)?);
    validate_confined_absolute(&root, &path)?;
    Ok(path)
}

pub(super) fn intended_content(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
) -> Result<Vec<u8>> {
    let rendered = render(resource, bundle, target)?;
    let [file] = rendered.files.as_slice() else {
        return Err(HarnessError::InvalidFileBundle);
    };
    if rendered.directory || file.executable {
        return Err(HarnessError::RenderedResourceChanged);
    }
    Ok(file.content.clone())
}

pub(super) fn skill_entries_match(
    owner: &Path,
    entries: &[crate::fingerprint::TargetArtifactEntry],
    rendered: &TargetArtifact,
) -> bool {
    if entries.len() != rendered.files.len() {
        return false;
    }
    rendered.files.iter().all(|file| {
        safe_relative(&file.target_relative_path).is_ok_and(|relative| {
            entries.iter().any(|entry| {
                Path::new(&entry.path) == owner.join(&relative)
                    && entry.kind == TargetEntryKind::File
                    && entry.digest == sha256(&file.content)
                    && entry.executable == file.executable
            })
        })
    })
}

pub(super) fn render_skill_delivery(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    harnesses: &[HarnessId],
    owner: &Path,
) -> Result<TargetArtifact> {
    if harnesses.is_empty() {
        render(resource, bundle, target)
    } else if let [first, second] = *harnesses
        && (linked_delivery_eligible(first, second, ResourceKind::Skill)
            || linked_delivery_eligible(second, first, ResourceKind::Skill))
    {
        render_shared_skill(
            resource,
            bundle,
            target,
            harnesses,
            &owner.to_string_lossy(),
        )
    } else {
        Err(HarnessError::RenderedResourceChanged)
    }
}

pub(super) fn desired_owner_digest(
    resource: &Resource,
    bundle: &CanonicalBundle,
    target: &HarnessTarget,
    owner_target: &HarnessTarget,
    link: &LinkedAlias,
) -> Result<String> {
    if resource.kind == ResourceKind::Instruction {
        return Ok(sha256(intended_content(resource, bundle, target)?));
    }
    let owner = Path::new(&link.owner_path);
    let rendered = render_skill_delivery(
        resource,
        bundle,
        target,
        &link.shared_skill_harnesses,
        owner,
    )?;
    let entries = inspect_artifact(&owner_target.install_root(resource.kind), owner)?;
    if !skill_entries_match(owner, &entries, &rendered) {
        return Err(HarnessError::TargetChanged(owner.to_path_buf()));
    }
    Ok(target_fingerprint(&entries))
}

pub(super) fn relative_link_text(alias: &Path, owner: &Path) -> Result<String> {
    let alias_parent = alias
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    let owner_parent = owner
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(owner.to_path_buf()))?;
    let alias_parent = canonicalized_planned_directory(alias_parent)?;
    let owner_parent = canonicalized_planned_directory(owner_parent)?;
    let owner = owner_parent.join(
        owner
            .file_name()
            .ok_or_else(|| HarnessError::TargetShape(owner.to_path_buf()))?,
    );
    let mut left = alias_parent.components().peekable();
    let mut right = owner.components().peekable();
    while left.peek().is_some() && left.peek() == right.peek() {
        left.next();
        right.next();
    }
    let mut relative = PathBuf::new();
    for component in left {
        if matches!(component, Component::Normal(_)) {
            relative.push("..");
        }
    }
    for component in right {
        relative.push(component.as_os_str());
    }
    relative
        .to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| HarnessError::UnsafeRelativePath(relative.to_string_lossy().into_owned()))
}

pub(super) fn canonicalized_planned_directory(path: &Path) -> Result<PathBuf> {
    let mut missing = Vec::new();
    let mut cursor = path;
    loop {
        match fs::symlink_metadata(cursor) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => break,
            Ok(_) => return Err(HarnessError::NonDirectoryAncestor(cursor.to_path_buf())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                missing.push(
                    cursor
                        .file_name()
                        .ok_or_else(|| HarnessError::TargetShape(cursor.to_path_buf()))?,
                );
                cursor = cursor
                    .parent()
                    .ok_or_else(|| HarnessError::TargetShape(cursor.to_path_buf()))?;
            }
            Err(source) => {
                return Err(HarnessError::Io {
                    path: cursor.to_path_buf(),
                    source,
                });
            }
        }
    }
    let mut canonical = fs::canonicalize(cursor).at(cursor)?;
    for component in missing.into_iter().rev() {
        canonical.push(component);
    }
    Ok(canonical)
}

/// Symlink delivery is limited to user scope: project files are committed and shared, and
/// symlinks break for teammates on Windows or without `core.symlinks`, so project scope always
/// uses regular-file delivery.
pub(super) const fn linked_scope_allowed(target: &HarnessTarget) -> bool {
    matches!(target.scope, Scope::User)
}
