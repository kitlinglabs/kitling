//! Reads an upstream archive in memory: a gzip tarball of one commit, as GitHub serves it
//! (`<repo>-<commit>/` holding the repository), streamed and never written to disk.
//!
//! Kitling picks are installed from such an archive instead of `git`. Every entry under the
//! source path passes the shared bundle entry checks ([`EntryChecks`]): UTF-8 plain names, case
//! and normalisation collisions, the file-count and byte limits. A pick must reproduce its
//! reviewed digest exactly, so anything the checks would leave out (a symlink, a hard link, a
//! special file, a version-control folder, an oversized file) refuses the whole archive rather
//! than being skipped. Reading stops at the compressed and unpacked byte caps.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::{self, Read};
use std::rc::Rc;

use domain::upstream::{UpstreamFile, UpstreamPath};
use flate2::read::GzDecoder;
use tar::EntryType;

use crate::bundle_entries::{
    BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
};

/// Largest archive download, compressed (the per-fetch cap).
pub const MAX_ARCHIVE_BYTES: u64 = 200 * 1024 * 1024;
/// Largest archive once unpacked, including files outside the source path.
const MAX_ARCHIVE_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;

/// The bounds one archive read enforces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ArchiveLimits {
    /// Most compressed bytes read.
    pub(crate) compressed_bytes: u64,
    /// Most unpacked bytes read.
    pub(crate) unpacked_bytes: u64,
    /// The bundle limits for the files under the source path.
    pub(crate) bundle: BundleLimits,
}

impl ArchiveLimits {
    /// The limits every pick archive uses.
    pub(crate) const STANDARD: Self = Self {
        compressed_bytes: MAX_ARCHIVE_BYTES,
        unpacked_bytes: MAX_ARCHIVE_UNPACKED_BYTES,
        bundle: BundleLimits::STANDARD,
    };

    /// The limits a Library file is read with: a whole Library, every version of every
    /// Resource, so more files and bytes than one bundle, but each file no larger.
    pub(crate) const LIBRARY: Self = Self {
        compressed_bytes: 1024 * 1024 * 1024,
        unpacked_bytes: 2 * 1024 * 1024 * 1024,
        bundle: BundleLimits {
            file_bytes: BundleLimits::STANDARD.file_bytes,
            total_bytes: 2 * 1024 * 1024 * 1024,
            files: 500_000,
        },
    };
}

/// Why an archive is refused. Nothing from a refused archive is used.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ArchiveRefusal {
    #[error("the archive is larger than the download limit")]
    TooLarge,
    #[error("the archive is damaged")]
    Corrupt,
    #[error("the archive holds an unsafe path")]
    UnsafePath,
    #[error("the archive holds more than one top folder")]
    MixedRoots,
    #[error("the source folder is not in the archive")]
    PathNotFound,
    #[error("the archive holds a link: {0}")]
    Link(String),
    #[error("the archive holds a special file: {0}")]
    Special(String),
    #[error("the archive holds a version-control folder: {0}")]
    VersionControl(String),
    #[error("the archive holds a file over the size limit: {0}")]
    Oversized(String),
    #[error(transparent)]
    Bundle(#[from] BundleRefusal),
}

/// Counts bytes through a reader and fails once `cap` is passed, raising `hit`.
struct CappedReader<R> {
    inner: R,
    remaining: u64,
    hit: Rc<Cell<bool>>,
}

impl<R: Read> Read for CappedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let room = usize::try_from(self.remaining.saturating_add(1)).unwrap_or(usize::MAX);
        let take = buf.len().min(room);
        let read = self.inner.read(&mut buf[..take])?;
        let read_bytes = u64::try_from(read).unwrap_or(u64::MAX);
        if read_bytes > self.remaining {
            self.hit.set(true);
            return Err(io::Error::other("archive byte cap"));
        }
        self.remaining -= read_bytes;
        Ok(read)
    }
}

/// Splits a raw tar path into checked components; a trailing `/` (a directory) is dropped.
fn components(raw: &[u8]) -> Result<Vec<String>, ArchiveRefusal> {
    let raw = raw.strip_suffix(b"/").unwrap_or(raw);
    let mut parts = Vec::new();
    for name in raw.split(|byte| *byte == b'/') {
        parts.push(EntryChecks::join("", name).map_err(|_| ArchiveRefusal::UnsafePath)?);
    }
    Ok(parts)
}

/// The path relative to `source`, or `None` when the entry lies outside it.
fn under(path: &str, source: Option<&UpstreamPath>) -> Option<String> {
    let Some(source) = source else {
        return Some(path.to_owned());
    };
    if path == source.as_str() {
        return Some(String::new());
    }
    path.strip_prefix(source.as_str())
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_owned)
}

/// Reads every file of a Library file, a gzip tarball whose entries share one top folder.
///
/// Paths are relative to that folder. The entry checks are a pick archive's, with the
/// [`ArchiveLimits::LIBRARY`] limits: a link, special file, unsafe path, or oversized file
/// refuses the whole file.
///
/// # Errors
///
/// See [`read_tarball_with`].
pub fn read_library_archive(reader: impl Read) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    read_tarball_with(reader, None, ArchiveLimits::LIBRARY)
}

/// Reads the files under `source` from a gzip tarball with the standard limits.
///
/// # Errors
///
/// See [`read_tarball_with`].
pub fn read_tarball(
    reader: impl Read,
    source: Option<&UpstreamPath>,
) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    read_tarball_with(reader, source, ArchiveLimits::STANDARD)
}

/// Reads the files under `source` (paths relative to it, bytes and executable bits verbatim,
/// sorted by path) from a gzip tarball whose entries share one top folder.
///
/// # Errors
///
/// Refuses the whole archive on a passed byte cap, a damaged stream, an unsafe or non-UTF-8
/// path anywhere, a second top folder, a missing source folder, and any entry under the source
/// that the shared entry checks would refuse or leave out.
pub(crate) fn read_tarball_with(
    reader: impl Read,
    source: Option<&UpstreamPath>,
    limits: ArchiveLimits,
) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    let hit = Rc::new(Cell::new(false));
    let compressed = CappedReader {
        inner: reader,
        remaining: limits.compressed_bytes,
        hit: Rc::clone(&hit),
    };
    let unpacked = CappedReader {
        inner: GzDecoder::new(compressed),
        remaining: limits.unpacked_bytes,
        hit: Rc::clone(&hit),
    };
    let mut archive = tar::Archive::new(unpacked);
    let entries = archive.entries().map_err(|_| failed(&hit))?;
    let mut checks = EntryChecks::new(
        limits.bundle,
        EntryOptions {
            skip_version_control: true,
        },
    );
    let mut root: Option<String> = None;
    let mut folders = BTreeSet::new();
    let mut found = false;
    let mut files = Vec::new();
    for entry in entries {
        let mut entry = entry.map_err(|_| failed(&hit))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_pax_global_extensions() {
            continue;
        }
        let parts = components(&entry.path_bytes())?;
        let Some((top, rest)) = parts.split_first() else {
            return Err(ArchiveRefusal::UnsafePath);
        };
        match &root {
            None => root = Some(top.clone()),
            Some(root) if root != top => return Err(ArchiveRefusal::MixedRoots),
            Some(_) => {}
        }
        let Some(relative) = under(&rest.join("/"), source) else {
            continue;
        };
        found = true;
        if relative.is_empty() {
            if entry_type.is_dir() {
                continue;
            }
            // The source path names a file, not a folder.
            return Err(ArchiveRefusal::PathNotFound);
        }
        let kind = match entry_type {
            EntryType::Regular | EntryType::Continuous => EntryKind::File {
                executable: entry.header().mode().map_err(|_| failed(&hit))? & 0o111 != 0,
                size: entry.size(),
            },
            EntryType::Directory => EntryKind::Directory,
            EntryType::Symlink | EntryType::Link => EntryKind::Symlink,
            _ => EntryKind::Special,
        };
        admit_folders(&mut checks, &mut folders, &relative)?;
        match checks.admit(&relative, kind)? {
            EntryDecision::Skip => return Err(skipped(&checks, &relative)),
            EntryDecision::Descend => {
                folders.insert(relative);
            }
            EntryDecision::Read => {
                let EntryKind::File { executable, size } = kind else {
                    return Err(ArchiveRefusal::Corrupt);
                };
                files.push(UpstreamFile {
                    path: relative,
                    content: read_file(&mut entry, size, &hit)?,
                    executable,
                });
            }
        }
    }
    if hit.get() {
        return Err(ArchiveRefusal::TooLarge);
    }
    if !found || (source.is_some() && files.is_empty() && folders.is_empty()) {
        return Err(ArchiveRefusal::PathNotFound);
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

/// Why reading stopped: a passed byte cap, or a damaged stream.
const fn failed(hit: &Cell<bool>) -> ArchiveRefusal {
    if hit.get() {
        ArchiveRefusal::TooLarge
    } else {
        ArchiveRefusal::Corrupt
    }
}

/// Checks every folder above `relative` once, parents first: tarballs may leave them implicit.
fn admit_folders(
    checks: &mut EntryChecks,
    folders: &mut BTreeSet<String>,
    relative: &str,
) -> Result<(), ArchiveRefusal> {
    let mut folder = String::new();
    let depth = relative.split('/').count() - 1;
    for segment in relative.split('/').take(depth) {
        if !folder.is_empty() {
            folder.push('/');
        }
        folder.push_str(segment);
        if folders.insert(folder.clone())
            && checks.admit(&folder, EntryKind::Directory)? == EntryDecision::Skip
        {
            return Err(skipped(checks, &folder));
        }
    }
    Ok(())
}

/// Reads exactly `size` bytes of one admitted file.
fn read_file(
    entry: &mut impl Read,
    size: u64,
    hit: &Cell<bool>,
) -> Result<Vec<u8>, ArchiveRefusal> {
    let capacity = usize::try_from(size).map_err(|_| ArchiveRefusal::TooLarge)?;
    let mut content = Vec::with_capacity(capacity);
    entry
        .take(size.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(|_| failed(hit))?;
    if content.len() != capacity {
        return Err(ArchiveRefusal::Corrupt);
    }
    Ok(content)
}

/// The refusal for the entry the checks just left out.
fn skipped(checks: &EntryChecks, path: &str) -> ArchiveRefusal {
    let path = path.to_owned();
    match checks.skipped().last().map(|entry| entry.reason) {
        Some(SkipReason::Symlink) => ArchiveRefusal::Link(path),
        Some(SkipReason::Special) => ArchiveRefusal::Special(path),
        Some(SkipReason::VersionControl) => ArchiveRefusal::VersionControl(path),
        Some(SkipReason::Oversized) => ArchiveRefusal::Oversized(path),
        None => ArchiveRefusal::Corrupt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle_entries::MAX_BUNDLE_FILE_BYTES;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write as _;

    const ROOT: &str = "skills-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    enum Item<'a> {
        File(&'a str, &'a [u8], u32),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        /// A raw header name, written without the builder's path checks.
        RawFile(&'a [u8], &'a [u8]),
    }

    fn header(kind: EntryType, size: u64, mode: u32) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_mode(mode);
        header
    }

    fn tarball(items: &[Item<'_>]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut global = header(EntryType::XGlobalHeader, 0, 0o644);
        let comment = b"52 comment=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n";
        global.set_size(u64::try_from(comment.len())?);
        builder.append_data(&mut global, "pax_global_header", &comment[..])?;
        for item in items {
            match item {
                Item::File(path, content, mode) => {
                    let mut header =
                        header(EntryType::Regular, u64::try_from(content.len())?, *mode);
                    builder.append_data(&mut header, format!("{ROOT}/{path}"), *content)?;
                }
                Item::Dir(path) => {
                    let mut header = header(EntryType::Directory, 0, 0o755);
                    builder.append_data(&mut header, format!("{ROOT}/{path}/"), io::empty())?;
                }
                Item::Symlink(path, target) => {
                    let mut header = header(EntryType::Symlink, 0, 0o777);
                    builder.append_link(&mut header, format!("{ROOT}/{path}"), target)?;
                }
                Item::RawFile(name, content) => {
                    let mut header =
                        header(EntryType::Regular, u64::try_from(content.len())?, 0o644);
                    let old = header.as_old_mut();
                    old.name = [0; 100];
                    old.name[..name.len()].copy_from_slice(name);
                    header.set_cksum();
                    builder.append(&header, *content)?;
                }
            }
        }
        let mut encoder = builder.into_inner()?;
        encoder.flush()?;
        Ok(encoder.finish()?)
    }

    fn path(value: &str) -> Option<UpstreamPath> {
        UpstreamPath::parse(value).ok()
    }

    #[test]
    fn reads_the_source_folder_with_modes_and_ignores_the_rest()
    -> Result<(), Box<dyn std::error::Error>> {
        let bytes = tarball(&[
            Item::Dir("skills"),
            Item::Dir("skills/notes"),
            Item::File("skills/notes/SKILL.md", b"# Notes\n", 0o644),
            Item::File("skills/notes/scripts/run.sh", b"#!/bin/sh\n", 0o755),
            Item::File("README.md", b"# Repo\n", 0o644),
            Item::Symlink("docs/link", "../README.md"),
        ])?;
        let files = read_tarball(bytes.as_slice(), path("skills/notes").as_ref())?;
        let summary = files
            .iter()
            .map(|file| (file.path.as_str(), file.executable))
            .collect::<Vec<_>>();
        assert_eq!(
            summary,
            vec![("SKILL.md", false), ("scripts/run.sh", true)],
            "a link outside the source folder is never read"
        );
        assert_eq!(files[0].content, b"# Notes\n");
        Ok(())
    }

    #[test]
    fn a_symlink_under_the_source_refuses_the_archive() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = tarball(&[
            Item::File("skill/SKILL.md", b"# Notes\n", 0o644),
            Item::Symlink("skill/secrets", "/Users/me/.ssh/id_ed25519"),
        ])?;
        assert_eq!(
            read_tarball(bytes.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::Link("secrets".into()))
        );
        Ok(())
    }

    #[test]
    fn a_path_escape_refuses_the_archive() -> Result<(), Box<dyn std::error::Error>> {
        for name in [
            format!("{ROOT}/skill/../../etc/passwd"),
            "/etc/passwd".to_owned(),
            format!("{ROOT}//x"),
        ] {
            let bytes = tarball(&[
                Item::File("skill/SKILL.md", b"# Notes\n", 0o644),
                Item::RawFile(name.as_bytes(), b"x"),
            ])?;
            assert_eq!(
                read_tarball(bytes.as_slice(), path("skill").as_ref()),
                Err(ArchiveRefusal::UnsafePath),
                "{name}"
            );
        }
        let other_root = tarball(&[
            Item::File("skill/SKILL.md", b"# Notes\n", 0o644),
            Item::RawFile(b"elsewhere/skill/SKILL.md", b"x"),
        ])?;
        assert_eq!(
            read_tarball(other_root.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::MixedRoots)
        );
        Ok(())
    }

    #[test]
    fn an_oversized_file_refuses_the_archive() -> Result<(), Box<dyn std::error::Error>> {
        let big = vec![0_u8; usize::try_from(MAX_BUNDLE_FILE_BYTES)? + 1];
        let bytes = tarball(&[
            Item::File("skill/SKILL.md", b"# Notes\n", 0o644),
            Item::File("skill/data.bin", &big, 0o644),
        ])?;
        assert_eq!(
            read_tarball(bytes.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::Oversized("data.bin".into()))
        );
        Ok(())
    }

    #[test]
    fn reading_stops_at_the_byte_caps() -> Result<(), Box<dyn std::error::Error>> {
        let bytes = tarball(&[Item::File("skill/SKILL.md", &[b'x'; 4096], 0o644)])?;
        let compressed = ArchiveLimits {
            compressed_bytes: 16,
            ..ArchiveLimits::STANDARD
        };
        assert_eq!(
            read_tarball_with(bytes.as_slice(), path("skill").as_ref(), compressed),
            Err(ArchiveRefusal::TooLarge)
        );
        let unpacked = ArchiveLimits {
            unpacked_bytes: 1024,
            ..ArchiveLimits::STANDARD
        };
        assert_eq!(
            read_tarball_with(bytes.as_slice(), path("skill").as_ref(), unpacked),
            Err(ArchiveRefusal::TooLarge)
        );
        Ok(())
    }

    #[test]
    fn collisions_missing_folders_and_garbage_are_refused() -> Result<(), Box<dyn std::error::Error>>
    {
        let colliding = tarball(&[
            Item::File("skill/SKILL.md", b"a", 0o644),
            Item::File("skill/skill.md", b"b", 0o644),
        ])?;
        assert!(matches!(
            read_tarball(colliding.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::Bundle(BundleRefusal::PathsCollide { .. }))
        ));
        let elsewhere = tarball(&[Item::File("other/SKILL.md", b"a", 0o644)])?;
        assert_eq!(
            read_tarball(elsewhere.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::PathNotFound)
        );
        let git = tarball(&[
            Item::File("skill/SKILL.md", b"a", 0o644),
            Item::File("skill/.git/config", b"token", 0o644),
        ])?;
        assert_eq!(
            read_tarball(git.as_slice(), path("skill").as_ref()),
            Err(ArchiveRefusal::VersionControl(".git".into()))
        );
        assert_eq!(
            read_tarball(&b"not a tarball"[..], None),
            Err(ArchiveRefusal::Corrupt)
        );
        Ok(())
    }
}
