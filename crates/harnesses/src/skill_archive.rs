//! Unpacking a shared skill (`.zip`) into a private folder, to be read as a skill folder.
//!
//! Export a copy writes `<slug>/<path>` entries with 0644/0755 modes; a zip from anywhere else
//! is held to the same shape. Every entry passes the shared bundle entry checks
//! ([`EntryChecks`]): UTF-8 plain names, case- and normalisation-insensitive collisions, and the
//! file-count and byte limits. An absolute path, a `..` component, or a link refuses the whole
//! zip; nothing from a refused zip is used. The executable bit comes from the entry's Unix mode.
//! The zip holds one top folder, or a `SKILL.md` at its root. Finder's `__MACOSX/` folder and
//! `.DS_Store` files are left out.
//!
//! Nothing here reads the unpacked folder: the caller hands it to
//! [`crate::folder_import::read_folder`], the same reader a folder import uses.

use std::collections::BTreeSet;
use std::io::{Read, Write as _};
use std::path::{Path, PathBuf};

use crate::bundle_entries::{BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind};

/// Where entries are written before the skill folder is known.
const UNPACKING: &str = ".unpacking";
/// Finder's resource-fork folder, added to zips it makes; never part of a skill.
const MAC_METADATA_FOLDER: &str = "__MACOSX";
/// Finder's folder view settings; never part of a skill.
const FINDER_FILE: &str = ".DS_Store";
/// The skill folder's name when the zip has no usable file name.
const FALLBACK_FOLDER: &str = "skill";

/// Why a zip is refused, for the sheet to say in plain words. Nothing from it is used.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SkillArchiveRefusal {
    #[error("the file is not a zip")]
    NotAZip,
    #[error("the zip is damaged")]
    Damaged,
    #[error("the zip is larger than {limit_bytes} bytes")]
    TooLarge { limit_bytes: u64 },
    #[error("the zip holds more than {limit} files")]
    TooManyFiles { limit: usize },
    #[error("{path} is larger than {limit_bytes} bytes")]
    FileTooLarge { path: String, limit_bytes: u64 },
    /// An absolute path or one with a `..` component: it would land outside the skill folder.
    #[error("{path} is outside the zip's folder")]
    OutsideFolder { path: String },
    #[error("{path} is a link")]
    Link { path: String },
    #[error("{path} is not a plain file name")]
    UnsafeName { path: String },
    #[error("{first} and {second} would be one file on this disk")]
    NamesCollide { first: String, second: String },
    /// More than one top folder and no `SKILL.md` at the root.
    #[error("the zip holds {count} folders")]
    SeveralFolders { count: usize },
}

/// Why a zip could not be unpacked.
#[derive(Debug, thiserror::Error)]
pub enum SkillArchiveError {
    #[error(transparent)]
    Refused(#[from] SkillArchiveRefusal),
    #[error(transparent)]
    Harness(#[from] crate::error::HarnessError),
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> SkillArchiveError + '_ {
    move |source| {
        SkillArchiveError::Harness(crate::error::HarnessError::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// Unpacks the zip at `archive` into `into`, an empty private folder, and returns the skill
/// folder inside it: the zip's one top folder, or (for a `SKILL.md` at the root) a folder named
/// after the zip.
///
/// # Errors
///
/// [`SkillArchiveError::Refused`] for a zip that breaks a rule (see the module docs), and
/// [`SkillArchiveError::Harness`] when `archive` cannot be read or `into` cannot be written.
pub fn unpack_skill_archive(
    archive: &Path,
    into: &Path,
    limits: BundleLimits,
) -> Result<PathBuf, SkillArchiveError> {
    // Only the central directory is read up front; each entry is read up to its checked size.
    let file = std::fs::File::open(archive).map_err(io_error(archive))?;
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(file))
        .map_err(|_| SkillArchiveRefusal::NotAZip)?;
    let staging = into.join(UNPACKING);
    std::fs::create_dir(&staging).map_err(io_error(&staging))?;
    let mut checks = EntryChecks::new(limits, crate::bundle_entries::EntryOptions::default());
    let mut folders = BTreeSet::new();
    let mut files = BTreeSet::new();
    let mut tops = BTreeSet::new();
    let mut root_files = false;
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|_| SkillArchiveRefusal::Damaged)?;
        let raw = entry.name_raw().to_vec();
        let shown = String::from_utf8_lossy(&raw).into_owned();
        let Some(parts) = components(&raw, &shown)? else {
            continue;
        };
        let path = parts.join("/");
        if entry.is_symlink() {
            return Err(SkillArchiveRefusal::Link { path }.into());
        }
        let is_dir = entry.is_dir();
        if parts.len() > 1 || is_dir {
            tops.insert(parts[0].clone());
        } else {
            root_files = true;
        }
        // Parents first: zips may leave folders implicit.
        let depth = if is_dir { parts.len() } else { parts.len() - 1 };
        for end in 1..=depth {
            let folder = parts[..end].join("/");
            if folders.insert(folder.clone()) {
                checks
                    .admit(&folder, EntryKind::Directory)
                    .map_err(|refusal| refused(refusal, &folder))?;
                let target = staging.join(&folder);
                std::fs::create_dir_all(&target).map_err(io_error(&target))?;
            }
        }
        if is_dir {
            continue;
        }
        if !files.insert(path.clone()) {
            return Err(SkillArchiveRefusal::NamesCollide {
                first: path.clone(),
                second: path,
            }
            .into());
        }
        let size = entry.size();
        let executable = entry.unix_mode().is_some_and(|mode| mode & 0o111 != 0);
        match checks
            .admit(&path, EntryKind::File { executable, size })
            .map_err(|refusal| refused(refusal, &path))?
        {
            EntryDecision::Read => {}
            // Only an oversized file is left out here: links and special files never reach
            // `admit`, and version-control folders are the folder reader's to leave out.
            EntryDecision::Skip | EntryDecision::Descend => {
                return Err(SkillArchiveRefusal::FileTooLarge {
                    path,
                    limit_bytes: limits.file_bytes,
                }
                .into());
            }
        }
        let capacity = usize::try_from(size).map_err(|_| SkillArchiveRefusal::Damaged)?;
        let mut content = Vec::with_capacity(capacity);
        (&mut entry)
            .take(size.saturating_add(1))
            .read_to_end(&mut content)
            .map_err(|_| SkillArchiveRefusal::Damaged)?;
        if content.len() != capacity {
            return Err(SkillArchiveRefusal::Damaged.into());
        }
        write_file(&staging.join(&path), &content, executable)?;
    }
    if root_files {
        let name = archive
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| EntryChecks::join("", stem.as_bytes()).is_ok() && *stem != UNPACKING)
            .unwrap_or(FALLBACK_FOLDER);
        let folder = into.join(name);
        std::fs::rename(&staging, &folder).map_err(io_error(&folder))?;
        return Ok(folder);
    }
    let mut tops = tops.into_iter();
    match (tops.next(), tops.len()) {
        (Some(top), 0) => Ok(staging.join(top)),
        (Some(_), more) => Err(SkillArchiveRefusal::SeveralFolders { count: more + 1 }.into()),
        // An empty zip: the folder reader finds no SKILL.md.
        (None, _) => Ok(staging),
    }
}

/// The checked components of one entry name, or `None` for an entry Finder adds.
fn components(raw: &[u8], shown: &str) -> Result<Option<Vec<String>>, SkillArchiveRefusal> {
    let outside = || SkillArchiveRefusal::OutsideFolder {
        path: shown.to_owned(),
    };
    let trimmed = raw.strip_suffix(b"/").unwrap_or(raw);
    if trimmed
        .first()
        .is_some_and(|byte| *byte == b'/' || *byte == b'\\')
        || trimmed.get(1) == Some(&b':')
    {
        return Err(outside());
    }
    let pieces = trimmed.split(|byte| *byte == b'/').collect::<Vec<_>>();
    if pieces
        .iter()
        .flat_map(|piece| piece.split(|byte| *byte == b'\\'))
        .any(|piece| piece == b"..")
    {
        return Err(outside());
    }
    if pieces.first() == Some(&MAC_METADATA_FOLDER.as_bytes())
        || pieces.last() == Some(&FINDER_FILE.as_bytes())
    {
        return Ok(None);
    }
    pieces
        .into_iter()
        .map(|piece| {
            EntryChecks::join("", piece).map_err(|_| SkillArchiveRefusal::UnsafeName {
                path: shown.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

/// The refusal for a bundle rule `path` broke.
fn refused(refusal: BundleRefusal, path: &str) -> SkillArchiveRefusal {
    match refusal {
        BundleRefusal::NonUtf8Name | BundleRefusal::UnsafeName(_) => {
            SkillArchiveRefusal::UnsafeName {
                path: path.to_owned(),
            }
        }
        BundleRefusal::PathsCollide { first, second } => {
            SkillArchiveRefusal::NamesCollide { first, second }
        }
        BundleRefusal::TooManyFiles(limit) => SkillArchiveRefusal::TooManyFiles { limit },
        BundleRefusal::TooLarge(limit_bytes) => SkillArchiveRefusal::TooLarge { limit_bytes },
        // Only a folder reader judges a repository's shape.
        BundleRefusal::RepositoryShaped(_) => SkillArchiveRefusal::Damaged,
    }
}

/// Writes one new file, 0755 when `executable` and 0644 otherwise.
fn write_file(path: &Path, content: &[u8], executable: bool) -> Result<(), SkillArchiveError> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if executable { 0o755 } else { 0o644 })
        .open(path)
        .map_err(io_error(path))?;
    file.write_all(content).map_err(io_error(path))?;
    // The process umask may have narrowed the mode; the bundle reads the executable bit.
    std::fs::set_permissions(
        path,
        std::os::unix::fs::PermissionsExt::from_mode(if executable { 0o755 } else { 0o644 }),
    )
    .map_err(io_error(path))
}

#[cfg(test)]
#[path = "skill_archive_tests.rs"]
mod tests;
