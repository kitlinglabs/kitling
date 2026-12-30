//! Files a copy gathers by being looked at or run, never part of an edit: Finder's `.DS_Store` and
//! Python's `__pycache__/`.

use std::path::Path;

use crate::filesystem::inspect_artifact;
use crate::fingerprint::{TargetArtifactEntry, TargetEntryKind};

/// Whether the file at `relative` in a copy is a leftover.
#[must_use]
pub fn is_leftover(relative: &Path) -> bool {
    relative.components().any(|component| {
        matches!(
            component.as_os_str().to_str(),
            Some(".DS_Store" | "__pycache__")
        )
    })
}

/// `entries` of the copy at `artifact` without its leftovers.
pub(crate) fn without(
    artifact: &Path,
    entries: Vec<TargetArtifactEntry>,
) -> Vec<TargetArtifactEntry> {
    entries
        .into_iter()
        .filter(|entry| {
            Path::new(&entry.path)
                .strip_prefix(artifact)
                .is_ok_and(|relative| !is_leftover(relative))
        })
        .collect()
}

/// What `receipt` records of its copy once [`clear_copy`] has run: a Library item taken in with
/// leftovers is delivered with them.
#[must_use]
pub fn receipt_without(
    receipt: &domain::installation::InstallationReceipt,
) -> domain::installation::InstallationReceipt {
    let artifact = Path::new(&receipt.artifact_root);
    let mut receipt = receipt.clone();
    let files = std::mem::take(&mut receipt.files);
    receipt.files = files
        .into_iter()
        .filter(|file| {
            Path::new(&file.absolute_path)
                .strip_prefix(artifact)
                .map_or(true, |relative| !is_leftover(relative))
        })
        .collect();
    receipt
}

/// Deletes the leftovers in the copy at `artifact` of `target` before its verified removal.
pub fn clear_copy(target: &domain::installation::HarnessTarget, artifact: &Path) {
    if let Some(root) = target.confinement_root_for(artifact) {
        clear(&root, artifact);
    }
}

/// Deletes the leftovers in the folder `artifact`, which lies under `root`, so a verified removal
/// finds only what Kitling wrote. Never follows a link. Best effort: one that stays stops the
/// removal as any added file does.
pub(crate) fn clear(root: &Path, artifact: &Path) {
    let Ok(entries) = inspect_artifact(root, artifact) else {
        return;
    };
    for entry in entries
        .iter()
        .filter(|entry| entry.kind == TargetEntryKind::File)
    {
        let path = Path::new(&entry.path);
        let Ok(relative) = path.strip_prefix(artifact) else {
            continue;
        };
        if is_leftover(relative) && std::fs::remove_file(path).is_ok() {
            // Only a cache folder left empty goes; `remove_dir` refuses any other.
            for folder in path
                .ancestors()
                .skip(1)
                .take_while(|folder| *folder != artifact && folder.starts_with(artifact))
            {
                if std::fs::remove_dir(folder).is_err() {
                    break;
                }
            }
        }
    }
}
