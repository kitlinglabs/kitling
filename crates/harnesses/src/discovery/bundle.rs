//! Bounded bundle reading and file collection for discovered resources.

use super::candidate_metadata::media_type;
use crate::{
    bundle_entries::{
        BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind, EntryOptions,
        SkipReason,
    },
    error::{HarnessError, Result},
    filesystem::inspection::{
        is_executable, open_regular_file, read_at_most, same_file_observation,
    },
    fingerprint::sha256,
};
use domain::{
    discovery::{DiscoveryDiagnostic, DiscoveryDiagnosticKind, DiscoveryFile},
    resource::ResourceFile,
};
use std::{
    fs,
    path::{Path, PathBuf},
};

struct DiscoveredBundlePath {
    relative_path: String,
    path: PathBuf,
    executable: bool,
    size: u64,
}

/// A bundle refused by the shared entry checks, with the entry that refused it.
#[derive(Debug)]
pub(crate) struct Refused {
    pub(crate) refusal: BundleRefusal,
    pub(crate) path: PathBuf,
}

/// A bundle-level skip; the path stays out of the displayed message (see `DiscoveryDiagnostic`).
fn skipped(kind: DiscoveryDiagnosticKind, path: &Path) -> DiscoveryDiagnostic {
    DiscoveryDiagnostic::new(kind).at(path)
}

pub(super) fn read_bundle(
    root: &Path,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
) -> Result<Vec<DiscoveryFile>> {
    read_bundle_with_limits(root, diagnostics, BundleLimits::STANDARD)
}

/// Reads a discovered bundle, reporting every skipped entry and refusal as a diagnostic. A
/// refused bundle reads as empty.
pub(super) fn read_bundle_with_limits(
    root: &Path,
    diagnostics: &mut Vec<DiscoveryDiagnostic>,
    limits: BundleLimits,
) -> Result<Vec<DiscoveryFile>> {
    let mut checks = EntryChecks::new(limits, EntryOptions::default());
    let outcome = read_checked_bundle(root, &mut checks)?;
    diagnostics.extend(checks.skipped().iter().map(|entry| {
        let kind = match entry.reason {
            SkipReason::Symlink => DiscoveryDiagnosticKind::SymlinkInsideBundle,
            SkipReason::Special if entry.path.is_empty() => {
                DiscoveryDiagnosticKind::SpecialFileAtRoot
            }
            SkipReason::Special => DiscoveryDiagnosticKind::SpecialFileInsideBundle,
            SkipReason::VersionControl => DiscoveryDiagnosticKind::VersionControlFolder,
            SkipReason::Oversized => DiscoveryDiagnosticKind::OversizedFile,
        };
        skipped(kind, &entry_path(root, &entry.path))
    }));
    match outcome {
        Ok(files) => Ok(files),
        Err(Refused { refusal, path }) => {
            let kind = match refusal {
                // Discovery reads native folders as they are; a repository-shaped folder is
                // refused where it would leave the harness (delivery), not here.
                BundleRefusal::NonUtf8Name
                | BundleRefusal::UnsafeName(_)
                | BundleRefusal::RepositoryShaped(_) => DiscoveryDiagnosticKind::UnreadableName,
                BundleRefusal::PathsCollide { .. } => DiscoveryDiagnosticKind::CollidingNames,
                BundleRefusal::TooManyFiles(_) => {
                    diagnostics.push(skipped(
                        DiscoveryDiagnosticKind::FileCountLimitExceeded,
                        root,
                    ));
                    return Ok(Vec::new());
                }
                BundleRefusal::TooLarge(_) => DiscoveryDiagnosticKind::TotalByteLimitExceeded,
            };
            diagnostics.push(skipped(kind, &path));
            Ok(Vec::new())
        }
    }
}

fn entry_path(root: &Path, relative: &str) -> PathBuf {
    if relative.is_empty() || root.is_file() {
        root.to_path_buf()
    } else {
        root.join(relative)
    }
}

/// Reads the bundle at `root` (a file or a folder) through the shared entry checks. Skipped
/// entries are left in `checks`; a refusal names the entry that caused it.
///
/// # Errors
///
/// Returns an I/O error when the tree cannot be walked or a file changes while it is read.
pub(crate) fn read_checked_bundle(
    root: &Path,
    checks: &mut EntryChecks,
) -> Result<std::result::Result<Vec<DiscoveryFile>, Refused>> {
    let limits = checks.limits();
    let metadata = fs::metadata(root).map_err(|source| HarnessError::Io {
        path: root.to_path_buf(),
        source,
    })?;
    let mut paths = Vec::new();
    if metadata.is_file() {
        let name = root
            .file_name()
            .ok_or_else(|| HarnessError::UnsafeRelativePath(root.display().to_string()))?;
        let relative_path = match EntryChecks::join("", name_bytes(name)) {
            Ok(relative_path) => relative_path,
            Err(refusal) => {
                return Ok(Err(Refused {
                    refusal,
                    path: root.to_path_buf(),
                }));
            }
        };
        let kind = entry_kind(&metadata);
        match checks.admit(&relative_path, kind) {
            Err(refusal) => {
                return Ok(Err(Refused {
                    refusal,
                    path: root.to_path_buf(),
                }));
            }
            Ok(EntryDecision::Read) => paths.push(DiscoveredBundlePath {
                relative_path,
                path: root.to_path_buf(),
                executable: is_executable(&metadata),
                size: metadata.len(),
            }),
            Ok(EntryDecision::Descend | EntryDecision::Skip) => {}
        }
    } else if metadata.is_dir() {
        if let Err(refused) = collect_files(root, "", &mut paths, checks)? {
            return Ok(Err(refused));
        }
    } else {
        checks.record_skip("", SkipReason::Special);
        return Ok(Ok(Vec::new()));
    }
    paths.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let mut files = Vec::with_capacity(paths.len());
    let mut total_bytes = 0_u64;
    let too_large = |path: &Path| Refused {
        refusal: BundleRefusal::TooLarge(limits.total_bytes),
        path: path.to_path_buf(),
    };
    for discovered in paths {
        let DiscoveredBundlePath {
            relative_path,
            path,
            executable,
            size,
        } = discovered;
        let remaining = limits.total_bytes.saturating_sub(total_bytes);
        if size > remaining {
            return Ok(Err(too_large(&path)));
        }
        let read_limit = limits.file_bytes.min(remaining);
        let content = read_bounded(&path, read_limit, size, path == root)?;
        let actual_size = u64::try_from(content.len()).unwrap_or(u64::MAX);
        if actual_size > limits.file_bytes {
            checks.record_skip(&relative_path, SkipReason::Oversized);
            continue;
        }
        match total_bytes.checked_add(actual_size) {
            Some(next_total) if next_total <= limits.total_bytes => total_bytes = next_total,
            _ => return Ok(Err(too_large(&path))),
        }
        files.push(DiscoveryFile {
            manifest: ResourceFile {
                relative_path,
                digest: sha256(&content),
                size: actual_size,
                media_type: media_type(&path),
                executable,
            },
            content,
        });
    }
    Ok(Ok(files))
}

fn entry_kind(metadata: &fs::Metadata) -> EntryKind {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        EntryKind::Symlink
    } else if file_type.is_dir() {
        EntryKind::Directory
    } else if file_type.is_file() {
        EntryKind::File {
            executable: is_executable(metadata),
            size: metadata.len(),
        }
    } else {
        EntryKind::Special
    }
}

#[cfg(unix)]
fn name_bytes(name: &std::ffi::OsStr) -> &[u8] {
    std::os::unix::ffi::OsStrExt::as_bytes(name)
}

#[cfg(not(unix))]
fn name_bytes(name: &std::ffi::OsStr) -> &[u8] {
    // A name that is not Unicode becomes invalid UTF-8, which the checks refuse.
    name.to_str().map_or(&[0xff][..], str::as_bytes)
}

/// Reads at most `max_bytes + 1` bytes. The file is opened with `O_NONBLOCK` so a FIFO cannot hang
/// discovery, and with `O_NOFOLLOW` unless `follow` is set (only a symlinked single-file discovery
/// root is read through its link).
pub(crate) fn read_bounded(
    path: &Path,
    max_bytes: u64,
    expected_bytes: u64,
    follow: bool,
) -> Result<Vec<u8>> {
    let io_error = |source| HarnessError::Io {
        path: path.to_path_buf(),
        source,
    };
    let file = open_regular_file(path, follow)?;
    let before = file.metadata().map_err(io_error)?;
    let content = read_at_most(&file, max_bytes, expected_bytes).map_err(io_error)?;
    let after = file.metadata().map_err(io_error)?;
    let current = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    }
    .map_err(io_error)?;
    if !same_file_observation(&before, &after) || !same_file_observation(&after, &current) {
        return Err(HarnessError::SourceChanged(path.to_path_buf()));
    }
    Ok(content)
}

fn collect_files(
    current: &Path,
    parent: &str,
    paths: &mut Vec<DiscoveredBundlePath>,
    checks: &mut EntryChecks,
) -> Result<std::result::Result<(), Refused>> {
    for entry in fs::read_dir(current).map_err(|source| HarnessError::Io {
        path: current.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| HarnessError::Io {
            path: current.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let relative_path = match EntryChecks::join(parent, name_bytes(&entry.file_name())) {
            Ok(relative_path) => relative_path,
            Err(refusal) => return Ok(Err(Refused { refusal, path })),
        };
        let metadata = fs::symlink_metadata(&path).map_err(|source| HarnessError::Io {
            path: path.clone(),
            source,
        })?;
        match checks.admit(&relative_path, entry_kind(&metadata)) {
            Err(refusal) => return Ok(Err(Refused { refusal, path })),
            Ok(EntryDecision::Skip) => {}
            Ok(EntryDecision::Descend) => {
                if let Err(refused) = collect_files(&path, &relative_path, paths, checks)? {
                    return Ok(Err(refused));
                }
            }
            Ok(EntryDecision::Read) => paths.push(DiscoveredBundlePath {
                relative_path,
                path,
                executable: is_executable(&metadata),
                size: metadata.len(),
            }),
        }
    }
    Ok(Ok(()))
}
