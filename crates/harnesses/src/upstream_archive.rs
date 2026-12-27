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

use domain::portable_package::MAX_PACKAGE_STATE_BYTES;
use domain::upstream::{UpstreamFile, UpstreamPath};
use flate2::read::GzDecoder;
use tar::EntryType;

use crate::bundle_entries::{
    BundleLimits, BundleRefusal, EntryChecks, EntryDecision, EntryKind, EntryOptions, SkipReason,
};

pub const MAX_ARCHIVE_BYTES: u64 = 200 * 1024 * 1024;
const MAX_ARCHIVE_UNPACKED_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ArchiveLimits {
    pub(crate) compressed_bytes: u64,
    pub(crate) unpacked_bytes: u64,
    pub(crate) bundle: BundleLimits,
}

impl ArchiveLimits {
    pub(crate) const STANDARD: Self = Self {
        compressed_bytes: MAX_ARCHIVE_BYTES,
        unpacked_bytes: MAX_ARCHIVE_UNPACKED_BYTES,
        bundle: BundleLimits::STANDARD,
    };

    pub(crate) const LIBRARY: Self = Self {
        compressed_bytes: 1024 * 1024 * 1024,
        unpacked_bytes: 2 * 1024 * 1024 * 1024,
        bundle: BundleLimits {
            // The state file is the largest; the package reader holds every other file to its
            // manifest and the bundle limits.
            file_bytes: MAX_PACKAGE_STATE_BYTES,
            total_bytes: 2 * 1024 * 1024 * 1024,
            files: 500_000,
        },
    };
}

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

impl ArchiveRefusal {
    /// Whether the archive is sound but holds more than its reader takes.
    #[must_use]
    pub const fn is_size_limit(&self) -> bool {
        matches!(
            self,
            Self::TooLarge
                | Self::Oversized(_)
                | Self::Bundle(BundleRefusal::TooManyFiles(_) | BundleRefusal::TooLarge(_))
        )
    }
}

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

fn components(raw: &[u8]) -> Result<Vec<String>, ArchiveRefusal> {
    let raw = raw.strip_suffix(b"/").unwrap_or(raw);
    let mut parts = Vec::new();
    for name in raw.split(|byte| *byte == b'/') {
        parts.push(EntryChecks::join("", name).map_err(|_| ArchiveRefusal::UnsafePath)?);
    }
    Ok(parts)
}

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
pub fn read_library_archive(reader: impl Read) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    read_tarball_with(reader, None, ArchiveLimits::LIBRARY)
}

/// Reads a finished Library file as [`read_library_archive`] would, keeping none of it.
pub fn check_library_archive(reader: impl Read) -> Result<(), ArchiveRefusal> {
    check_tarball_with(reader, ArchiveLimits::LIBRARY)
}

fn check_tarball_with(reader: impl Read, limits: ArchiveLimits) -> Result<(), ArchiveRefusal> {
    visit_tarball(reader, None, limits, |_, _, size, entry| {
        match io::copy(entry, &mut io::sink()) {
            Ok(read) if read == size => Ok(()),
            _ => Err(ArchiveRefusal::Corrupt),
        }
    })
}

pub fn read_tarball(
    reader: impl Read,
    source: Option<&UpstreamPath>,
) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    read_tarball_with(reader, source, ArchiveLimits::STANDARD)
}

pub(crate) fn read_tarball_with(
    reader: impl Read,
    source: Option<&UpstreamPath>,
    limits: ArchiveLimits,
) -> Result<Vec<UpstreamFile>, ArchiveRefusal> {
    let mut files = Vec::new();
    visit_tarball(reader, source, limits, |path, executable, size, entry| {
        files.push(UpstreamFile {
            path,
            content: read_file(entry, size)?,
            executable,
        });
        Ok(())
    })?;
    files.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(files)
}

/// Checks every entry and hands each file under `source` to `take`: its path, whether it is
/// executable, its size, and its bytes.
fn visit_tarball(
    reader: impl Read,
    source: Option<&UpstreamPath>,
    limits: ArchiveLimits,
    mut take: impl FnMut(String, bool, u64, &mut dyn Read) -> Result<(), ArchiveRefusal>,
) -> Result<(), ArchiveRefusal> {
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
    let mut any_file = false;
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
                any_file = true;
                take(relative, executable, size, &mut entry).map_err(|refusal| {
                    if hit.get() {
                        ArchiveRefusal::TooLarge
                    } else {
                        refusal
                    }
                })?;
            }
        }
    }
    if hit.get() {
        return Err(ArchiveRefusal::TooLarge);
    }
    if !found || (source.is_some() && !any_file && folders.is_empty()) {
        return Err(ArchiveRefusal::PathNotFound);
    }
    Ok(())
}

const fn failed(hit: &Cell<bool>) -> ArchiveRefusal {
    if hit.get() {
        ArchiveRefusal::TooLarge
    } else {
        ArchiveRefusal::Corrupt
    }
}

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

fn read_file(entry: &mut dyn Read, size: u64) -> Result<Vec<u8>, ArchiveRefusal> {
    let capacity = usize::try_from(size).map_err(|_| ArchiveRefusal::TooLarge)?;
    let mut content = Vec::with_capacity(capacity);
    entry
        .take(size.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(|_| ArchiveRefusal::Corrupt)?;
    if content.len() != capacity {
        return Err(ArchiveRefusal::Corrupt);
    }
    Ok(content)
}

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
    use crate::test_fixtures::TestResult;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write as _;

    const ROOT: &str = "skills-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    enum Item<'a> {
        File(&'a str, &'a [u8], u32),
        Dir(&'a str),
        Symlink(&'a str, &'a str),
        RawFile(&'a [u8], &'a [u8]),
    }

    fn header(kind: EntryType, size: u64, mode: u32) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(kind);
        header.set_size(size);
        header.set_mode(mode);
        header
    }

    fn tarball(items: &[Item<'_>]) -> TestResult<Vec<u8>> {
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
    fn reads_the_source_folder_with_modes_and_ignores_the_rest() -> TestResult {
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
    fn a_symlink_under_the_source_refuses_the_archive() -> TestResult {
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
    fn a_path_escape_refuses_the_archive() -> TestResult {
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
    fn an_archive_over_a_limit_is_refused() -> TestResult {
        let standard = ArchiveLimits::STANDARD;
        let big = vec![0_u8; usize::try_from(MAX_BUNDLE_FILE_BYTES)? + 1];
        for (data, limits, refusal) in [
            (
                big.as_slice(),
                standard,
                ArchiveRefusal::Oversized("data.bin".into()),
            ),
            (
                &[b'x'; 4096],
                ArchiveLimits {
                    compressed_bytes: 16,
                    ..standard
                },
                ArchiveRefusal::TooLarge,
            ),
            (
                &[b'x'; 4096],
                ArchiveLimits {
                    unpacked_bytes: 1024,
                    ..standard
                },
                ArchiveRefusal::TooLarge,
            ),
        ] {
            let bytes = tarball(&[
                Item::File("skill/SKILL.md", b"# Notes\n", 0o644),
                Item::File("skill/data.bin", data, 0o644),
            ])?;
            assert_eq!(
                read_tarball_with(bytes.as_slice(), path("skill").as_ref(), limits),
                Err(refusal)
            );
        }
        Ok(())
    }

    #[test]
    fn a_finished_library_file_is_checked_with_the_limits_its_reader_has() -> TestResult {
        let library = ArchiveLimits::LIBRARY;
        let bytes = tarball(&[
            Item::File("state.json", &[b' '; 4096], 0o644),
            Item::File("resources/one/canonical/SKILL.md", b"# One\n", 0o644),
        ])?;
        assert_eq!(check_library_archive(bytes.as_slice()), Ok(()));
        for (limits, refusal) in [
            (
                ArchiveLimits {
                    compressed_bytes: 16,
                    ..library
                },
                ArchiveRefusal::TooLarge,
            ),
            (
                ArchiveLimits {
                    unpacked_bytes: 4096,
                    ..library
                },
                ArchiveRefusal::TooLarge,
            ),
            (
                ArchiveLimits {
                    bundle: BundleLimits {
                        files: 1,
                        ..library.bundle
                    },
                    ..library
                },
                ArchiveRefusal::Bundle(BundleRefusal::TooManyFiles(1)),
            ),
        ] {
            let checked = check_tarball_with(bytes.as_slice(), limits);
            assert_eq!(checked, Err(refusal));
            assert!(checked.is_err_and(|refusal| refusal.is_size_limit()));
            assert_eq!(
                read_tarball_with(bytes.as_slice(), None, limits).map(|_| ()),
                check_tarball_with(bytes.as_slice(), limits)
            );
        }
        assert_eq!(
            check_library_archive(&bytes[..bytes.len() / 2]),
            Err(ArchiveRefusal::Corrupt)
        );
        Ok(())
    }

    #[test]
    fn collisions_missing_folders_and_garbage_are_refused() -> TestResult {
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
