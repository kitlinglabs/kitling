//! Bounded, confined inspection and reading of installed artifacts.

use super::artifact_files::canonicalize_parent_preserving_leaf;
use super::confinement::{
    descriptor_error, metadata_if_present, no_follow_directory_flags, open_confined_parent,
    opened_directory_identity, validate_confined_absolute, validate_existing_ancestors,
};
use super::{
    MAX_INSPECTED_DEPTH, MAX_INSPECTED_ENTRIES, MAX_INSPECTED_FILE_BYTES,
    MAX_INSPECTED_TOTAL_BYTES, MAX_OBSERVED_ARTIFACT_FILE_BYTES, MAX_OBSERVED_ARTIFACT_FILES,
    MAX_OBSERVED_ARTIFACT_TOTAL_BYTES, READ_CHUNK_BYTES,
};
use crate::catalog::TargetArtifactFile;
use crate::error::IoContext;
use crate::error::{HarnessError, Result};
use crate::fingerprint::{TargetArtifactEntry, TargetEntryKind, sha256};
#[cfg(unix)]
use rustix::fs::{Mode, OFlags, openat};
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs;
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub(crate) fn is_executable(metadata: &fs::Metadata) -> bool {
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
pub(crate) fn is_executable(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(crate) fn file_identity(metadata: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    (Some(metadata.dev()), Some(metadata.ino()))
}

#[cfg(not(unix))]
pub(crate) fn file_identity(_metadata: &fs::Metadata) -> (Option<u64>, Option<u64>) {
    (None, None)
}

pub(crate) fn same_file_observation(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    if before.len() != after.len() || before.modified().ok() != after.modified().ok() {
        return false;
    }
    #[cfg(unix)]
    {
        (
            before.dev(),
            before.ino(),
            before.ctime(),
            before.ctime_nsec(),
            before.mode(),
        ) == (
            after.dev(),
            after.ino(),
            after.ctime(),
            after.ctime_nsec(),
            after.mode(),
        )
    }
    #[cfg(not(unix))]
    {
        before.file_type() == after.file_type() && before.permissions() == after.permissions()
    }
}

pub(crate) fn read_at_most(
    reader: impl Read,
    max_bytes: u64,
    capacity_hint: u64,
) -> std::io::Result<Vec<u8>> {
    let limit = max_bytes.saturating_add(1);
    let capacity = usize::try_from(capacity_hint.min(limit)).unwrap_or(usize::MAX);
    let mut content = Vec::with_capacity(capacity);
    reader.take(limit).read_to_end(&mut content)?;
    Ok(content)
}

pub(crate) fn path_belongs_to_root(path: &Path, root: &Path) -> bool {
    if path != root && path.starts_with(root) {
        return true;
    }
    match (
        canonicalize_parent_preserving_leaf(path),
        root.canonicalize(),
    ) {
        (Ok(path), Ok(root)) => path != root && path.starts_with(root),
        _ => false,
    }
}

#[cfg(unix)]
pub(super) fn special_digest(metadata: &fs::Metadata) -> String {
    sha256(format!("special\0{}", metadata.mode()))
}

#[cfg(not(unix))]
pub(super) fn special_digest(_metadata: &fs::Metadata) -> String {
    sha256("special\0unknown")
}

pub(crate) fn path_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| HarnessError::UnsafeRelativePath(path.to_string_lossy().into_owned()))
}

#[derive(Default)]
pub(super) struct InspectBudget {
    entries: usize,
    bytes: u64,
}

impl InspectBudget {
    pub(super) const fn visit(&mut self) -> Result<()> {
        self.entries += 1;
        if self.entries > MAX_INSPECTED_ENTRIES {
            return Err(HarnessError::TargetPreviewTooManyFiles(
                MAX_INSPECTED_ENTRIES,
            ));
        }
        Ok(())
    }

    fn add_bytes(&mut self, bytes: u64) -> Result<()> {
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or(HarnessError::TargetPreviewTooLarge)?;
        if self.bytes > MAX_INSPECTED_TOTAL_BYTES {
            return Err(HarnessError::TargetPreviewTooLarge);
        }
        Ok(())
    }
}

/// Opens a regular file for reading without blocking on FIFOs and, unless `follow` is set,
/// without following a final symlink. The opened descriptor is verified to be a regular file.
pub(crate) fn open_regular_file(path: &Path, follow: bool) -> Result<fs::File> {
    #[cfg(unix)]
    let file = {
        let mut flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC;
        if !follow {
            flags |= OFlags::NOFOLLOW;
        }
        let descriptor = rustix::fs::open(path, flags, Mode::empty()).map_err(|error| {
            if error == rustix::io::Errno::LOOP {
                HarnessError::SymbolicLink(path.to_path_buf())
            } else {
                descriptor_error(path, error)
            }
        })?;
        fs::File::from(descriptor)
    };
    #[cfg(not(unix))]
    let file = {
        let _ = follow;
        fs::File::open(path).at(path)?
    };
    if !file.metadata().at(path)?.is_file() {
        return Err(HarnessError::SpecialFile(path.to_path_buf()));
    }
    Ok(file)
}

/// Opens `path` relative to its confined parent descriptor with `O_NOFOLLOW | O_NONBLOCK` and
/// confirms it is the same regular file that `expected` described.
pub(super) fn open_confined_file(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
) -> Result<fs::File> {
    #[cfg(unix)]
    let file = {
        let (parent, name) = open_confined_parent(root, path)?;
        let descriptor = openat(
            &parent,
            &name,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )
        .map_err(|error| descriptor_error(path, error))?;
        fs::File::from(descriptor)
    };
    #[cfg(not(unix))]
    let file = {
        validate_confined_absolute(root, path)?;
        fs::File::open(path).at(path)?
    };
    let opened = file.metadata().at(path)?;
    if !opened.is_file() || !same_file_observation(expected, &opened) {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    Ok(file)
}

pub(super) fn stream_file(
    mut file: fs::File,
    path: &Path,
    max_bytes: u64,
    mut sink: impl FnMut(&[u8]),
) -> Result<u64> {
    let before = file.metadata().at(path)?;
    if before.len() > max_bytes {
        return Err(HarnessError::TargetPreviewFileTooLarge(path.to_path_buf()));
    }
    let mut buffer = vec![0_u8; READ_CHUNK_BYTES];
    let mut total = 0_u64;
    let mut limited = (&mut file).take(max_bytes.saturating_add(1));
    loop {
        let read = match limited.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(HarnessError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        };
        total = total.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        if total > max_bytes {
            return Err(HarnessError::TargetPreviewFileTooLarge(path.to_path_buf()));
        }
        sink(&buffer[..read]);
    }
    let after = file.metadata().at(path)?;
    if total != before.len() || !same_file_observation(&before, &after) {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    Ok(total)
}

/// Hashes one confined regular file without loading it into memory.
pub(super) fn confined_file_digest(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
    budget: &mut InspectBudget,
) -> Result<String> {
    let file = open_confined_file(root, path, expected)?;
    let mut hasher = Sha256::new();
    let size = stream_file(file, path, MAX_INSPECTED_FILE_BYTES, |chunk| {
        hasher.update(chunk);
    })?;
    budget.add_bytes(size)?;
    Ok(domain::digest::finalize_hex(hasher))
}

/// Reads one small confined regular file, such as a transaction journal.
pub(super) fn read_confined_file(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
    max: u64,
) -> Result<Vec<u8>> {
    let file = open_confined_file(root, path, expected)?;
    let mut content = Vec::new();
    stream_file(file, path, max, |chunk| content.extend_from_slice(chunk))?;
    Ok(content)
}

/// Lists a confined directory through a no-follow descriptor whose identity matches `expected`.
/// Names are sorted and capped at [`MAX_INSPECTED_ENTRIES`].
pub(super) fn list_confined_directory(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
) -> Result<Vec<OsString>> {
    #[cfg(unix)]
    {
        read_directory_names(&open_confined_directory(root, path, expected)?, path)
    }
    #[cfg(not(unix))]
    {
        let _ = expected;
        validate_confined_absolute(root, path)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(path).at(path)? {
            if names.len() >= MAX_INSPECTED_ENTRIES {
                return Err(HarnessError::TargetPreviewTooManyFiles(
                    MAX_INSPECTED_ENTRIES,
                ));
            }
            names.push(entry.at(path)?.file_name());
        }
        names.sort();
        Ok(names)
    }
}

/// Opens the confined directory `path` without following links, as the directory `expected`
/// described.
#[cfg(unix)]
pub(super) fn open_confined_directory(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
) -> Result<rustix::fd::OwnedFd> {
    open_confined_directory_in_parent(root, path, expected).map(|(_, _, directory)| directory)
}

/// [`open_confined_directory`] with the confined parent it was opened through and its name in
/// it, so the caller can also remove it without walking from the root again.
#[cfg(unix)]
pub(super) fn open_confined_directory_in_parent(
    root: &Path,
    path: &Path,
    expected: &fs::Metadata,
) -> Result<(rustix::fd::OwnedFd, PathBuf, rustix::fd::OwnedFd)> {
    let (parent, name) = open_confined_parent(root, path)?;
    let directory = openat(&parent, &name, no_follow_directory_flags(), Mode::empty())
        .map_err(|error| descriptor_error(path, error))?;
    if opened_directory_identity(&directory, path)? != (expected.dev(), expected.ino()) {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    Ok((parent, name, directory))
}

/// The names in an opened directory (`path` names it in errors), sorted and capped at
/// [`MAX_INSPECTED_ENTRIES`].
#[cfg(unix)]
pub(super) fn read_directory_names(
    directory: &rustix::fd::OwnedFd,
    path: &Path,
) -> Result<Vec<OsString>> {
    use std::os::unix::ffi::OsStringExt as _;

    let mut reader =
        rustix::fs::Dir::read_from(directory).map_err(|error| descriptor_error(path, error))?;
    let mut names = Vec::new();
    while let Some(entry) = reader.read() {
        let entry = entry.map_err(|error| descriptor_error(path, error))?;
        let bytes = entry.file_name().to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        if names.len() >= MAX_INSPECTED_ENTRIES {
            return Err(HarnessError::TargetPreviewTooManyFiles(
                MAX_INSPECTED_ENTRIES,
            ));
        }
        names.push(OsString::from_vec(bytes.to_vec()));
    }
    names.sort();
    Ok(names)
}

pub(super) fn check_depth(path: &Path, depth: usize) -> Result<()> {
    if depth > MAX_INSPECTED_DEPTH {
        return Err(HarnessError::TargetShape(path.to_path_buf()));
    }
    Ok(())
}

pub(super) fn inspect_one(
    root: &Path,
    path: &Path,
    entries: &mut Vec<TargetArtifactEntry>,
    budget: &mut InspectBudget,
    depth: usize,
) -> Result<()> {
    let Some(metadata) = metadata_if_present(path)? else {
        return Ok(());
    };
    budget.visit()?;
    if metadata.file_type().is_symlink() {
        let destination = fs::read_link(path).at(path)?;
        entries.push(TargetArtifactEntry {
            path: path_string(path)?,
            digest: sha256(format!("symlink\0{}", destination.to_string_lossy())),
            executable: false,
            kind: TargetEntryKind::Symlink,
            size: metadata.len(),
        });
    } else if metadata.is_dir() {
        check_depth(path, depth)?;
        #[cfg(unix)]
        inspect_children(
            root,
            path,
            &open_confined_directory(root, path, &metadata)?,
            entries,
            budget,
            depth,
        )?;
        #[cfg(not(unix))]
        for child in list_confined_directory(root, path, &metadata)? {
            inspect_one(root, &path.join(child), entries, budget, depth + 1)?;
        }
    } else if metadata.is_file() {
        entries.push(TargetArtifactEntry {
            path: path_string(path)?,
            digest: confined_file_digest(root, path, &metadata, budget)?,
            executable: is_executable(&metadata),
            kind: TargetEntryKind::File,
            size: metadata.len(),
        });
    } else {
        entries.push(TargetArtifactEntry {
            path: path_string(path)?,
            digest: special_digest(&metadata),
            executable: is_executable(&metadata),
            kind: TargetEntryKind::Special,
            size: metadata.len(),
        });
    }
    Ok(())
}

/// [`inspect_one`] for each child of the directory `path` at `depth`, already opened through
/// confinement as `directory`: a child is opened relative to it, never by walking its path
/// from the root again. A child that cannot be opened as a file or folder (a link, a special
/// file) takes [`inspect_one`]'s path instead.
#[cfg(unix)]
fn inspect_children(
    root: &Path,
    path: &Path,
    directory: &rustix::fd::OwnedFd,
    entries: &mut Vec<TargetArtifactEntry>,
    budget: &mut InspectBudget,
    depth: usize,
) -> Result<()> {
    for child in read_directory_names(directory, path)? {
        let child_path = path.join(&child);
        let Ok(opened) = openat(
            directory,
            &child,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        ) else {
            inspect_one(root, &child_path, entries, budget, depth + 1)?;
            continue;
        };
        let file = fs::File::from(opened);
        let metadata = file.metadata().at(&child_path)?;
        if metadata.is_dir() {
            budget.visit()?;
            check_depth(&child_path, depth + 1)?;
            let child_directory = rustix::fd::OwnedFd::from(file);
            inspect_children(
                root,
                &child_path,
                &child_directory,
                entries,
                budget,
                depth + 1,
            )?;
        } else if metadata.is_file() {
            budget.visit()?;
            let mut hasher = Sha256::new();
            let size = stream_file(file, &child_path, MAX_INSPECTED_FILE_BYTES, |chunk| {
                hasher.update(chunk);
            })?;
            budget.add_bytes(size)?;
            entries.push(TargetArtifactEntry {
                path: path_string(&child_path)?,
                digest: domain::digest::finalize_hex(hasher),
                executable: is_executable(&metadata),
                kind: TargetEntryKind::File,
                size: metadata.len(),
            });
        } else {
            drop(file);
            inspect_one(root, &child_path, entries, budget, depth + 1)?;
        }
    }
    Ok(())
}

/// Inspects one final artifact entry while allowing that entry itself to be a symlink.
pub(crate) fn inspect_final_alias(root: &Path, alias: &Path) -> Result<Vec<TargetArtifactEntry>> {
    validate_confined_absolute(root, alias)?;
    let parent = alias
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(alias.to_path_buf()))?;
    if parent != root {
        validate_existing_ancestors(root, parent)?;
    }
    let mut entries = Vec::new();
    inspect_one(root, alias, &mut entries, &mut InspectBudget::default(), 0)?;
    Ok(entries)
}

pub(super) fn collect_observed_directory(
    root: &Path,
    current: &Path,
    files: &mut Vec<TargetArtifactFile>,
    entries: &mut Vec<TargetArtifactEntry>,
    total_bytes: &mut u64,
) -> Result<()> {
    for entry in fs::read_dir(current).at(current)? {
        let entry = entry.at(current)?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).at(&path)?;
        if metadata.file_type().is_symlink() {
            return Err(HarnessError::SymbolicLink(path));
        }
        if metadata.is_dir() {
            collect_observed_directory(root, &path, files, entries, total_bytes)?;
        } else if metadata.is_file() {
            collect_observed_file(root, &path, files, entries, total_bytes)?;
        } else {
            return Err(HarnessError::SpecialFile(path));
        }
    }
    Ok(())
}

pub(super) fn collect_observed_file(
    root: &Path,
    path: &Path,
    files: &mut Vec<TargetArtifactFile>,
    entries: &mut Vec<TargetArtifactEntry>,
    total_bytes: &mut u64,
) -> Result<()> {
    if files.len() >= MAX_OBSERVED_ARTIFACT_FILES {
        return Err(HarnessError::TargetPreviewTooManyFiles(
            MAX_OBSERVED_ARTIFACT_FILES,
        ));
    }
    let metadata = fs::symlink_metadata(path).at(path)?;
    let followed = if metadata.file_type().is_symlink() {
        if path != root {
            return Err(HarnessError::SymbolicLink(path.to_path_buf()));
        }
        fs::metadata(path).at(path)?
    } else {
        metadata
    };
    if !followed.is_file() {
        return Err(HarnessError::SpecialFile(path.to_path_buf()));
    }
    let file = open_regular_file(path, path == root)?;
    let mut content = Vec::new();
    let size = stream_file(file, path, MAX_OBSERVED_ARTIFACT_FILE_BYTES, |chunk| {
        content.extend_from_slice(chunk);
    })?;
    *total_bytes = total_bytes
        .checked_add(size)
        .ok_or(HarnessError::TargetPreviewTooLarge)?;
    if *total_bytes > MAX_OBSERVED_ARTIFACT_TOTAL_BYTES {
        return Err(HarnessError::TargetPreviewTooLarge);
    }

    let relative = path
        .strip_prefix(root)
        .ok()
        .filter(|value| !value.as_os_str().is_empty())
        .map_or_else(
            || {
                path.file_name()
                    .map_or_else(|| PathBuf::from("artifact"), PathBuf::from)
            },
            PathBuf::from,
        );
    let relative_path = relative
        .to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/");
    let logical_path = if path == root {
        root.to_path_buf()
    } else {
        root.join(&relative)
    };
    let executable = is_executable(&followed);
    let digest = sha256(&content);
    files.push(TargetArtifactFile {
        relative_path: relative_path.clone(),
        target_relative_path: relative_path,
        content,
        executable,
        media_type: crate::discovery::candidate_metadata::media_type(&logical_path),
    });
    entries.push(TargetArtifactEntry {
        path: path_string(&logical_path)?,
        digest,
        executable,
        kind: TargetEntryKind::File,
        size,
    });
    Ok(())
}
