//! The machine-local git cache: one bare repository per URL under a private directory, a lock
//! file per URL shared by every Library and runtime on the machine, and collection.
//!
//! ```text
//! <cache root>/                 0700, owned by this user (checked like the socket directory)
//!   <sha256 of url>.git/        bare repository, created with no template (no sample hooks)
//!   <sha256 of url>.lock        advisory lock; its modified time is the URL's last use
//! ```
//!
//! The root is always given by the caller ([`GitCache::open`]); [`cache_directory`] derives it
//! from a support directory, so a scratch build passes its own and never touches the real one.

use std::collections::HashSet;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use domain::digest::sha256_hex;

use super::GitError;
use crate::private_fs::{open_private_file, private_directory};

/// Largest the whole git cache may grow before the least recently used URLs are collected.
pub const MAX_CACHE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// How often a waiting fetch retries a held URL lock.
const LOCK_RETRY: Duration = Duration::from_millis(20);
/// Length of a cache key: the hex SHA-256 of a URL.
const KEY_LENGTH: usize = 64;

/// The git cache under a Kitling support directory: `<support>/cache/git`.
#[must_use]
pub fn cache_directory(support_directory: &Path) -> PathBuf {
    support_directory.join("cache").join("git")
}

/// The git cache at one root.
#[derive(Clone, Debug)]
pub struct GitCache {
    root: PathBuf,
}

/// One URL's repository, locked for as long as this lives.
pub(super) struct LockedRepository {
    pub(super) repository: PathBuf,
    // Closing the file releases the lock.
    _lock: File,
}

impl GitCache {
    /// Opens (creating owner-only) the cache at `root`.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Cache`] when the directory cannot be created, is not a directory, is
    /// owned by another user, or is reachable by other users.
    pub fn open(root: PathBuf) -> Result<Self, GitError> {
        private_directory(&root, "the git cache").map_err(|error| cache_error(&error))?;
        Ok(Self { root })
    }

    /// The cache root.
    #[cfg(test)]
    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    /// Locks the repository of `url`, waiting up to `wait` while another fetch of the same URL
    /// (in any process) holds it, and marks the URL used now.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Busy`] when the wait runs out, [`GitError::Cancelled`], or
    /// [`GitError::Cache`] when the lock file is a link, not this user's, or unusable.
    pub(super) fn lock(
        &self,
        url: &str,
        cancel: &AtomicBool,
        wait: Duration,
    ) -> Result<LockedRepository, GitError> {
        let key = sha256_hex(url.as_bytes());
        let file = open_private_file(&self.root.join(format!("{key}.lock")))
            .map_err(|error| cache_error(&error))?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) => {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(GitError::Cancelled);
                    }
                    if started.elapsed() > wait {
                        return Err(GitError::Busy);
                    }
                    std::thread::sleep(LOCK_RETRY);
                }
                Err(TryLockError::Error(error)) => return Err(cache_error(&error)),
            }
        }
        // The lock file's modified time orders collection; a failure only makes it look older.
        let _ = file.set_modified(SystemTime::now());
        let repository = self.root.join(format!("{key}.git"));
        if fs::symlink_metadata(&repository).is_ok_and(|metadata| !metadata.is_dir()) {
            return Err(GitError::Cache(format!(
                "{} is not a directory",
                repository.display()
            )));
        }
        Ok(LockedRepository {
            repository,
            _lock: file,
        })
    }

    /// Removes the repositories of URLs no Library references, then, while the cache holds more
    /// than `max_bytes` ([`MAX_CACHE_BYTES`] in production), the least recently used ones, and
    /// returns how many it removed. A repository whose URL is being fetched right now is left
    /// alone. Lock files stay (they are empty), so a fetch waiting on one never races a new file
    /// at the same path.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Cache`] when the cache cannot be listed.
    pub fn collect<'a>(
        &self,
        referenced: impl IntoIterator<Item = &'a str>,
        max_bytes: u64,
    ) -> Result<usize, GitError> {
        let referenced = referenced
            .into_iter()
            .map(|url| sha256_hex(url.as_bytes()))
            .collect::<HashSet<_>>();
        let mut kept = Vec::new();
        let mut removed = 0;
        for entry in fs::read_dir(&self.root).map_err(|error| cache_error(&error))? {
            let entry = entry.map_err(|error| cache_error(&error))?;
            let name = entry.file_name();
            let Some(key) = name
                .to_str()
                .and_then(|name| name.strip_suffix(".git"))
                .filter(|key| {
                    key.len() == KEY_LENGTH && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            else {
                continue;
            };
            let repository = entry.path();
            if !referenced.contains(key) {
                if self.remove_unless_busy(key, &repository)? {
                    removed += 1;
                }
                continue;
            }
            let used = fs::metadata(self.root.join(format!("{key}.lock")))
                .or_else(|_| fs::symlink_metadata(&repository))
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            kept.push((
                used,
                key.to_owned(),
                directory_bytes(&repository),
                repository,
            ));
        }
        kept.sort_by_key(|(used, ..)| *used);
        let mut total = kept
            .iter()
            .map(|(_, _, bytes, _)| *bytes)
            .fold(0_u64, u64::saturating_add);
        for (_, key, bytes, repository) in &kept {
            if total <= max_bytes {
                break;
            }
            if self.remove_unless_busy(key, repository)? {
                removed += 1;
                total = total.saturating_sub(*bytes);
            }
        }
        Ok(removed)
    }

    /// Removes one repository if its URL lock is free.
    fn remove_unless_busy(&self, key: &str, repository: &Path) -> Result<bool, GitError> {
        let lock = match open_private_file(&self.root.join(format!("{key}.lock"))) {
            Ok(lock) => lock,
            Err(error) => return Err(cache_error(&error)),
        };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Error(error)) => return Err(cache_error(&error)),
        }
        remove_repository(repository)?;
        Ok(true)
    }
}

/// The pack directory a fetch writes everything it receives into (`fetch.unpackLimit=1`).
pub(super) fn pack_directory(repository: &Path) -> PathBuf {
    repository.join("objects").join("pack")
}

/// The bytes of the files directly in `directory` (one listing, for the fetch watchdog).
pub(super) fn listed_bytes(directory: &Path) -> u64 {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .fold(0, u64::saturating_add)
}

/// The bytes of every regular file under `directory`, links not followed. Files that vanish
/// while it is walked count as nothing.
pub(super) fn directory_bytes(directory: &Path) -> u64 {
    let mut total = 0_u64;
    let mut pending = vec![directory.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(entry.path());
            } else if metadata.is_file() {
                total = total.saturating_add(metadata.len());
            }
        }
    }
    total
}

/// Clears what a stopped or failed fetch can leave: temporary packs and indexes in the pack
/// directory (`tmp_*`), and git's `*.lock` files outside the object store (`shallow.lock`,
/// `refs/kitling/fetch.lock`, …) that would refuse the next fetch. Everything else stays.
pub(super) fn clear_interrupted_fetch(repository: &Path) {
    for entry in fs::read_dir(pack_directory(repository))
        .into_iter()
        .flatten()
        .flatten()
    {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("tmp_"))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
    let mut pending = vec![repository.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && path != repository.join("objects") {
                pending.push(path);
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "lock")
            {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Removes a repository directory (links inside are removed, never followed).
pub(super) fn remove_repository(repository: &Path) -> Result<(), GitError> {
    match fs::remove_dir_all(repository) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(cache_error(&error)),
    }
}

fn cache_error(error: &std::io::Error) -> GitError {
    GitError::Cache(domain::trust::visible_text(&error.to_string()))
}
