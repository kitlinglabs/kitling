//! What each file of an artifact looked like on disk just after it was moved aside, so its
//! removal can tell it is untouched from its stat instead of reading every file again.
//!
//! The artifact's digests are checked against its review first; the stat is taken after the
//! quarantine rename. A file changed after that check gets a change time at or after it, so a
//! fingerprint is only taken when every file was last changed at least [`RACY_WINDOW`] before
//! the check began (a filesystem with coarse timestamps could otherwise hide an edit made in the
//! same tick). Anything else, a fresh copy included, is read and digested again as before.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How long before the digest check a file must have last changed for its stat to stand in for
/// its bytes.
const RACY_WINDOW: Duration = Duration::from_secs(2);

#[cfg(test)]
thread_local! {
    /// Tests shorten the window: a file written by the test cannot be made older.
    pub(crate) static TEST_RACY_WINDOW: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn racy_window() -> Duration {
    TEST_RACY_WINDOW
        .with(std::cell::Cell::get)
        .unwrap_or(RACY_WINDOW)
}

#[cfg(not(test))]
const fn racy_window() -> Duration {
    RACY_WINDOW
}

/// Device, inode, size, modification and change times (seconds, nanoseconds), and mode.
type FileStat = (u64, u64, u64, i64, i64, i64, i64, u32);

fn file_stat(metadata: &fs::Metadata) -> FileStat {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
        metadata.mode(),
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StatFingerprint(HashMap<PathBuf, FileStat>);

impl StatFingerprint {
    /// The stat of each of `files` (the artifact's files at their quarantined paths), or `None`
    /// when one is missing, not a regular file, or changed too close to `checked_from`, the time
    /// the digest check began.
    pub(crate) fn take<'a>(
        files: impl IntoIterator<Item = &'a Path>,
        checked_from: SystemTime,
    ) -> Option<Self> {
        let settled_before = checked_from.checked_sub(racy_window())?;
        let mut stats = HashMap::new();
        for file in files {
            let metadata = fs::symlink_metadata(file).ok()?;
            if !metadata.file_type().is_file() {
                return None;
            }
            let changed = SystemTime::UNIX_EPOCH
                + Duration::new(
                    u64::try_from(metadata.ctime()).ok()?,
                    u32::try_from(metadata.ctime_nsec()).ok()?,
                );
            if changed >= settled_before || metadata.modified().ok()? >= settled_before {
                return None;
            }
            stats.insert(file.to_path_buf(), file_stat(&metadata));
        }
        Some(Self(stats))
    }

    /// Whether the tree at `quarantine` holds exactly the fingerprinted files, each with the
    /// stat it had: no file added, removed, replaced, or changed, and no link or special file.
    pub(crate) fn holds(&self, quarantine: &Path) -> bool {
        let mut found = 0_usize;
        self.holds_below(quarantine, &mut found) && found == self.0.len()
    }

    fn holds_below(&self, path: &Path, found: &mut usize) -> bool {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        let kind = metadata.file_type();
        if kind.is_file() {
            *found += 1;
            return self.0.get(path) == Some(&file_stat(&metadata));
        }
        if !kind.is_dir() {
            return false;
        }
        let Ok(entries) =
            engine::folder_access::refuse_waiting(path).and_then(|()| fs::read_dir(path))
        else {
            return false;
        };
        entries
            .into_iter()
            .all(|entry| entry.is_ok_and(|entry| self.holds_below(&entry.path(), found)))
    }
}
