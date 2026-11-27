//! Symlink aliases, artifact shape checks, and new-file writes.

use super::confinement::{
    descriptor_error, ensure_parent_directories, metadata_if_present, open_confined_parent,
    raw_mode, relaxed_device_flush, sync_directory, validate_confined_absolute,
};
use super::validate_symlink_alias;
use crate::catalog::TargetArtifactFile;
use crate::error::IoContext;
use crate::error::{HarnessError, Result};
use crate::fingerprint::{TargetArtifactEntry, TargetEntryKind};
#[cfg(unix)]
use rustix::fs::{OFlags, fchmod, openat, symlinkat};
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Publishes one final-path alias without replacing any existing directory entry.
pub(crate) fn create_symlink_alias(
    root: &Path,
    alias: &Path,
    target: &Path,
    link_text: &Path,
) -> Result<()> {
    validate_confined_absolute(root, alias)?;
    ensure_parent_directories(root, alias)?;
    if metadata_if_present(alias)?.is_some() {
        return Err(HarnessError::TargetChanged(alias.to_path_buf()));
    }
    #[cfg(unix)]
    {
        let (parent, name) = open_confined_parent(root, alias)?;
        symlinkat(link_text, &parent, &name).map_err(|error| descriptor_error(alias, error))?;
        sync_directory(&parent, alias)?;
    }
    #[cfg(not(unix))]
    {
        let _ = link_text;
        return Err(HarnessError::TargetUnavailable(
            "symbolic links require a Unix filesystem".to_owned(),
        ));
    }
    validate_symlink_alias(root, alias, target)
}

pub(super) fn resolve_symlink_target(path: &Path) -> Result<PathBuf> {
    let target = fs::read_link(path).at(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(path.to_path_buf()))?;
    let resolved = if target.is_absolute() {
        target
    } else {
        parent.join(target)
    };
    canonicalize_parent_preserving_leaf(&resolved)
}

pub(crate) fn canonicalize_parent_preserving_leaf(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| HarnessError::TargetShape(path.to_path_buf()))?;
    let parent = path
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(path.to_path_buf()))?;
    Ok(fs::canonicalize(parent).at(parent)?.join(name))
}

pub(crate) fn reject_non_files(entries: &[TargetArtifactEntry]) -> Result<()> {
    for entry in entries {
        match entry.kind {
            TargetEntryKind::File => {}
            TargetEntryKind::Symlink => {
                return Err(HarnessError::SymbolicLink(PathBuf::from(&entry.path)));
            }
            TargetEntryKind::Special => {
                return Err(HarnessError::SpecialFile(PathBuf::from(&entry.path)));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_shape(artifact_root: &Path, directory: bool) -> Result<()> {
    let Some(metadata) = metadata_if_present(artifact_root)? else {
        return Ok(());
    };
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(artifact_root.to_path_buf()));
    }
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(HarnessError::TargetShape(artifact_root.to_path_buf()));
    }
    Ok(())
}

/// Chooses the mode for a staged file.
///
/// New files get the historical `0644`/`0755`. When a file replaces an existing one, its
/// permission bits are preserved (so a user's stricter `0600` survives an update) and only the
/// execute bits are adjusted to the rendered flag.
pub(super) const fn file_mode(previous: Option<u32>, executable: bool) -> u32 {
    let Some(previous) = previous else {
        return if executable { 0o755 } else { 0o644 };
    };
    let base = previous & 0o777;
    if !executable {
        return base & !0o111;
    }
    let with_execute = base | ((base & 0o444) >> 2);
    if with_execute & 0o111 == 0 {
        with_execute | 0o100
    } else {
        with_execute
    }
}

/// Permission bits of an existing regular file or directory, when present and not a symlink.
pub(super) fn existing_mode(path: &Path, directory: bool) -> Result<Option<u32>> {
    #[cfg(unix)]
    {
        Ok(metadata_if_present(path)?
            .filter(|metadata| {
                !metadata.file_type().is_symlink()
                    && if directory {
                        metadata.is_dir()
                    } else {
                        metadata.is_file()
                    }
            })
            .map(|metadata| metadata.permissions().mode() & 0o777))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, directory);
        Ok(None)
    }
}

/// Creates one staged file relative to its confined parent with `O_CREAT | O_EXCL | O_NOFOLLOW`
/// and sets its mode on the descriptor.
pub(crate) fn write_new_file(
    root: &Path,
    path: &Path,
    file: &TargetArtifactFile,
    previous_mode: Option<u32>,
) -> Result<()> {
    #[cfg(unix)]
    let mut handle = {
        let mode = raw_mode(file_mode(previous_mode, file.executable));
        let (parent, name) = open_confined_parent(root, path)?;
        let descriptor = openat(
            &parent,
            &name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            mode,
        )
        .map_err(|error| descriptor_error(path, error))?;
        fchmod(&descriptor, mode).map_err(|error| descriptor_error(path, error))?;
        fs::File::from(descriptor)
    };
    #[cfg(not(unix))]
    let mut handle = {
        let _ = previous_mode;
        validate_confined_absolute(root, path)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .at(path)?
    };
    handle.write_all(&file.content).at(path)?;
    if relaxed_device_flush() {
        return rustix::fs::fsync(&handle).map_err(|error| descriptor_error(path, error));
    }
    handle.sync_all().at(path)
}
