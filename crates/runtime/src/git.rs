//! Hardened git fetch (sources plan, Phase 5): the one way Kitling reads a git repository.
//!
//! - **Process** ([`process`]): `git` and `ssh` are found on `PATH` once, by absolute path, and
//!   `git` must be at least [`MIN_GIT_VERSION`]. Each command gets an allowlisted environment,
//!   the command-line configuration in `process::HARDENING`, a fixed ssh command, null stdin,
//!   and its own process group.
//! - **Cache** ([`cache`]): one bare repository per URL under a private directory the caller
//!   names, a per-URL lock file shared by every Library and runtime (two fetches of one URL
//!   serialise), and [`GitCache::collect`] for unreferenced URLs and the whole-cache cap.
//! - **Fetch**: `fetch --no-tags --no-recurse-submodules --no-write-fetch-head --depth 1 --
//!   <url> +<ref>:refs/kitling/fetch`, so a reference can never write another ref. A watchdog
//!   kills the process group on the byte cap (watching the pack directory, where everything a
//!   fetch receives lands), the timeout, or cancellation. A fetch that stops or fails leaves no
//!   temporary pack or stale git lock file, and never removes what the cache already held.
//! - **Read** ([`tree`]): `ls-tree -r -t -l -z` streamed through the shared bundle entry checks
//!   and stopped at the first broken limit; symlinks and gitlinks are skipped and reported;
//!   blobs are read with `cat-file --batch` (no filters, no `textconv`) into an
//!   [`UpstreamSnapshot`]. Reading a pin recomputes its digest.
//! - **A damaged cache heals once.** When local work on an existing cache repository fails
//!   after any fetch succeeded (resolving the ref, `ls-tree`, `cat-file`, a digest mismatch, or
//!   a cache error), the repository is removed and fetched once more; a remote that is itself
//!   bad still fails. A failed fetch never heals: offline, the cache and every pin it holds stay
//!   readable. (A fetch refused because the cache is damaged, such as git's object collision
//!   check, therefore stays refused until the repository is collected.)
//!
//! **References.** A full commit is fetched as itself and the result must be that commit. A
//! name beginning with `refs/` is fetched as written. Any other name is fetched as a branch
//! (`refs/heads/<name>`) and, only when no such branch exists, as a tag (`refs/tags/<name>`):
//! branches are what sources follow, and a name that is both resolves to the branch (pass
//! `refs/tags/<name>` for the tag). `HEAD`, or no reference, is the remote's default branch. A
//! bare name is never passed to git, where an all-digit name could read as an abbreviated
//! commit.
//!
//! **Memory.** `core.bigFileThreshold` and `core.deltaBaseCacheLimit` bound what index-pack
//! holds for large blobs and delta bases, but one delta that inflates to a huge object is still
//! held whole; only the timeout bounds it (a process memory limit needs `unsafe`).
//!
//! Every error carries at most a sanitised excerpt of git's stderr
//! (`domain::trust::remote_text`); raw stderr is never kept.

mod cache;
mod process;
pub mod sources;
#[cfg(test)]
mod tests;
mod tree;

use std::io::BufReader;
use std::os::unix::process::ExitStatusExt as _;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use domain::errors::ValidationError;
use domain::trust::remote_text;
use domain::upstream::{CommitId, GitReference, UpstreamPath, UpstreamPin, UpstreamSnapshot};
use harnesses::bundle_entries::{BundleLimits, SkippedEntry};
use harnesses::upstream_archive::MAX_ARCHIVE_BYTES;

pub use cache::{GitCache, MAX_CACHE_BYTES, cache_directory};
pub use process::{GitVersion, MIN_GIT_VERSION};

use process::{Guard, classify_failure};

/// Longest one fetch, or one local command, may run.
const TIMEOUT: Duration = Duration::from_mins(1);
/// Most tree entries of any kind (files, folders, links) read under one source path.
const MAX_TREE_ENTRIES: usize = 5_000;
/// Most names listed when looking for skill folders (names only; no blob is read).
const MAX_LISTED_NAMES: usize = 200_000;
/// Longest one listed name may be.
const MAX_LISTED_NAME_BYTES: usize = 4_096;
/// Most `rev-parse` output read (one object id).
const MAX_OBJECT_ID_BYTES: usize = 256;
/// The one ref a fetch writes.
const FETCH_REF: &str = "refs/kitling/fetch";
/// What every fetch asks for: the commit alone, no history (sources plan, Decisions).
const FETCH_DEPTH: u32 = 1;

/// A limit a fetch or read broke.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum Limit {
    #[error("the download is larger than {0} bytes")]
    FetchBytes(u64),
    #[error("the source has more than {0} entries")]
    TreeEntries(usize),
    #[error("the source has more than {0} files")]
    Files(usize),
    #[error("a file is larger than {0} bytes")]
    FileBytes(u64),
    #[error("the files are larger than {0} bytes in total")]
    TotalBytes(u64),
}

/// Why a fetch or read failed. Every text field is sanitised remote text.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum GitError {
    #[error("git is not installed")]
    Missing,
    #[error("git ({found}) is too old; Kitling needs git {minimum} or later")]
    TooOld { found: String, minimum: GitVersion },
    /// The URL, reference, or path failed validation; git never ran.
    #[error("{0}")]
    Refused(String),
    #[error("git could not sign in to the source: {excerpt}")]
    AuthenticationFailed { excerpt: String },
    /// The host could not be reached: no network, DNS, or a refused or timed-out connection.
    #[error("the source could not be reached: {excerpt}")]
    Offline { excerpt: String },
    /// The repository does not exist, or it is private and gave no sign-in prompt.
    #[error("the repository was not found: {excerpt}")]
    RepositoryNotFound { excerpt: String },
    #[error("the reference was not found: {excerpt}")]
    ReferenceNotFound { excerpt: String },
    #[error("the folder {path} is not in the source")]
    PathNotFound { path: String },
    #[error("{0}")]
    LimitExceeded(Limit),
    #[error("git took longer than {0:?}")]
    Timeout(Duration),
    #[error("the fetch was cancelled")]
    Cancelled,
    /// Another fetch of the same URL held the cache lock for too long.
    #[error("another fetch of this source is still running")]
    Busy,
    /// The files read do not reproduce the pinned `upstream_digest`.
    #[error("the source files do not match the pinned digest")]
    DigestMismatch,
    /// A tree entry failed the shared bundle checks (a collision, an unsafe or non-UTF-8 name).
    #[error("the source files were refused: {0}")]
    BundleRefused(String),
    #[error("git failed: {excerpt}")]
    Failed { excerpt: String },
    #[error("the git cache is unusable: {0}")]
    Cache(String),
    /// A read from the cache alone found no copy of the commit; nothing was fetched.
    #[error("the commit is not in the git cache")]
    NotCached,
}

impl GitError {
    /// A source that failed validation (`ProposedSource::parse`): git never runs for it.
    #[must_use]
    pub fn refused(error: &ValidationError) -> Self {
        Self::Refused(remote_text(&error.message))
    }

    /// Whether `git` ran against the remote before this failure: it timed out, could not reach
    /// or sign in to the host, or what the host sent was refused. A failure before `git` runs
    /// (refused input, no or an old `git`, a busy slot, the cache, a cancellation) is `false`.
    #[must_use]
    pub const fn reached_the_remote(&self) -> bool {
        matches!(
            self,
            Self::AuthenticationFailed { .. }
                | Self::Offline { .. }
                | Self::RepositoryNotFound { .. }
                | Self::ReferenceNotFound { .. }
                | Self::PathNotFound { .. }
                | Self::LimitExceeded(_)
                | Self::Timeout(_)
                | Self::DigestMismatch
                | Self::BundleRefused(_)
                | Self::Failed { .. }
        )
    }

    /// Whether this error from local work on an existing cache repository may mean the cache
    /// is damaged, so a fresh fetch is worth one more try.
    const fn may_be_damage(&self) -> bool {
        matches!(
            self,
            Self::DigestMismatch | Self::Cache(_) | Self::Failed { .. }
        )
    }
}

/// Where an attempt failed: talking to the remote (never healed, so a network failure keeps
/// the cache), or local work on the cache after that (healed once when it may be damage).
enum Failure {
    Fetch(GitError),
    Local(GitError),
}

impl From<Failure> for GitError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Fetch(error) | Failure::Local(error) => error,
        }
    }
}

/// The bounds of one fetch and read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GitLimits {
    pub fetch_bytes: u64,
    pub fetch_timeout: Duration,
    pub tree_entries: usize,
    pub bundle: BundleLimits,
}

impl GitLimits {
    /// The sources plan's caps: 60 s and 200 MiB per fetch (the archive download's cap), 5,000
    /// tree entries, and the bundle limits.
    pub const STANDARD: Self = Self {
        fetch_bytes: MAX_ARCHIVE_BYTES,
        fetch_timeout: TIMEOUT,
        tree_entries: MAX_TREE_ENTRIES,
        bundle: BundleLimits::STANDARD,
    };
}

/// The files at one commit, and the entries left out of them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitSnapshot {
    pub snapshot: UpstreamSnapshot,
    /// Symlinks, gitlinks, and version-control folders, by path relative to the source folder.
    /// Paths are remote text: show them through `domain::trust::visible_text`.
    pub skipped: Vec<SkippedEntry>,
}

/// The `git` program, found once.
#[derive(Clone, Debug)]
pub struct Git {
    program: process::GitProgram,
    limits: GitLimits,
}

impl Git {
    /// Finds `git` and `ssh` on this process's `PATH` and checks git's version. Call once and
    /// keep it.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Missing`] or [`GitError::TooOld`].
    pub fn locate() -> Result<Self, GitError> {
        Ok(Self {
            program: process::GitProgram::locate(std::env::vars_os(), None, false)?,
            limits: GitLimits::STANDARD,
        })
    }

    /// A `git` for tests: `parent` stands in for the inherited environment and `ssh` for the
    /// `ssh` found on its `PATH`; `allow_file` admits `file://` fixtures. Only test builds have
    /// it, so no production configuration can allow the `file` protocol.
    #[cfg(test)]
    pub(crate) fn for_tests(
        parent: Vec<(std::ffi::OsString, std::ffi::OsString)>,
        ssh: Option<std::path::PathBuf>,
        allow_file: bool,
        limits: GitLimits,
    ) -> Result<Self, GitError> {
        Ok(Self {
            program: process::GitProgram::locate(parent, ssh, allow_file)?,
            limits,
        })
    }

    /// This `git` with none of the user's authority: their git configuration is not read, every
    /// credential helper and extra header is reset, `HOME` is `empty_home` (an empty private
    /// folder, so no `~/.netrc` is read), and ssh offers no key and uses no agent. Previews from
    /// anything but the app run this way (sources plan, Access).
    #[must_use]
    pub fn anonymous(&self, empty_home: &Path) -> Self {
        Self {
            program: self.program.anonymous(empty_home),
            limits: self.limits,
        }
    }

    /// This `git` with its fetch timeout cut to `timeout` when that is shorter.
    #[must_use]
    pub fn with_fetch_timeout_at_most(&self, timeout: Duration) -> Self {
        let mut limits = self.limits;
        limits.fetch_timeout = limits.fetch_timeout.min(timeout);
        Self {
            program: self.program.clone(),
            limits,
        }
    }

    /// This `git` admitting plain `http`, for a local test server.
    #[cfg(test)]
    pub(crate) fn allowing_http(&self) -> Self {
        Self {
            program: self.program.allowing_http(),
            limits: self.limits,
        }
    }

    /// Fetches `reference` of `remote` into the cache and reads its folder `path`. `remote` is
    /// a validated source URL (tests pass a `file://` fixture for a stored URL).
    ///
    /// # Errors
    ///
    /// Returns a [`GitError`]; see the module documentation.
    #[cfg(test)]
    pub(crate) fn fetch(
        &self,
        cache: &GitCache,
        remote: &str,
        reference: Option<&GitReference>,
        path: Option<&UpstreamPath>,
        cancel: &AtomicBool,
    ) -> Result<GitSnapshot, GitError> {
        self.fetch_with_progress(cache, remote, reference, path, cancel, None)
    }

    /// [`Self::fetch`], storing the bytes the fetch has written so far in `progress` as it
    /// runs (read from the pack directory the byte cap already watches; git's own progress
    /// output is never parsed).
    pub(crate) fn fetch_with_progress(
        &self,
        cache: &GitCache,
        remote: &str,
        reference: Option<&GitReference>,
        path: Option<&UpstreamPath>,
        cancel: &AtomicBool,
        progress: Option<&AtomicU64>,
    ) -> Result<GitSnapshot, GitError> {
        let attempt = |repository: &Path| {
            let commit =
                self.fetch_reference(repository, remote, reference, cancel, progress, FETCH_DEPTH)?;
            self.read(repository, &commit, path, cancel)
                .map_err(Failure::Local)
        };
        cache
            .lock(remote, cancel, self.lock_wait())
            .and_then(|locked| heal_once(&locked.repository, attempt))
            // The error is sanitised remote text; raw stderr never reaches a log.
            .inspect_err(|error| tracing::info!(%error, "git fetch failed"))
    }

    /// Reads a pinned commit's folder, fetching the commit only when the cache lacks it, and
    /// refuses files that do not reproduce the pin's `upstream_digest`. The cache is never
    /// trusted: the digest is recomputed from the bytes read. `remote` as in [`Self::fetch`].
    ///
    /// # Errors
    ///
    /// Returns [`GitError::DigestMismatch`] when the files differ from the pin, or another
    /// [`GitError`].
    pub(crate) fn read_pinned(
        &self,
        cache: &GitCache,
        remote: &str,
        path: Option<&UpstreamPath>,
        pin: &UpstreamPin,
        cancel: &AtomicBool,
    ) -> Result<GitSnapshot, GitError> {
        let attempt = |repository: &Path| {
            let cached = repository.join("HEAD").is_file()
                && self
                    .has_commit(repository, &pin.commit, cancel)
                    .map_err(Failure::Local)?;
            if !cached {
                let fetched = self.fetch_into(
                    repository,
                    remote,
                    pin.commit.as_str(),
                    cancel,
                    None,
                    FETCH_DEPTH,
                )?;
                if fetched != pin.commit {
                    return Err(Failure::Fetch(another_commit()));
                }
            }
            let read = self
                .read(repository, &pin.commit, path, cancel)
                .map_err(Failure::Local)?;
            if read.snapshot.upstream_digest == pin.upstream_digest {
                Ok(read)
            } else {
                Err(Failure::Local(GitError::DigestMismatch))
            }
        };
        cache
            .lock(remote, cancel, self.lock_wait())
            .and_then(|locked| heal_once(&locked.repository, attempt))
            .inspect_err(|error| tracing::info!(%error, "git read of a pinned commit failed"))
    }

    /// Reads the folder `path` of `commit` from the cache alone, never fetching, so it works
    /// offline. `remote` as in [`Self::fetch`]; it only names the cache entry.
    ///
    /// A damaged cache is not healed here: healing removes the cached repository, and with no
    /// fetch there would be nothing left to read.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::NotCached`] when the cache lacks `commit`, or another [`GitError`].
    pub(crate) fn read_cached(
        &self,
        cache: &GitCache,
        remote: &str,
        path: Option<&UpstreamPath>,
        commit: &CommitId,
        cancel: &AtomicBool,
    ) -> Result<GitSnapshot, GitError> {
        let locked = cache.lock(remote, cancel, self.lock_wait())?;
        let repository = &locked.repository;
        if !(repository.join("HEAD").is_file() && self.has_commit(repository, commit, cancel)?) {
            return Err(GitError::NotCached);
        }
        self.read(repository, commit, path, cancel)
            .inspect_err(|error| tracing::info!(%error, "git read from the cache failed"))
    }

    /// Fetches `reference` and lists the folders that hold a `SKILL.md`, anywhere in the
    /// repository, from tree names alone: no blob is read, so a repository over the bundle limits
    /// still lists. `remote` as in [`Self::fetch`].
    pub(crate) fn list_skill_folders(
        &self,
        cache: &GitCache,
        remote: &str,
        reference: Option<&GitReference>,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>, GitError> {
        let attempt = |repository: &Path| {
            let commit =
                self.fetch_reference(repository, remote, reference, cancel, None, FETCH_DEPTH)?;
            self.skill_folders(repository, &commit, cancel)
                .map_err(Failure::Local)
        };
        cache
            .lock(remote, cancel, self.lock_wait())
            .and_then(|locked| heal_once(&locked.repository, attempt))
    }

    /// The folders of `commit` holding a `SKILL.md` (any case), `""` for the root.
    fn skill_folders(
        &self,
        repository: &Path,
        commit: &CommitId,
        cancel: &AtomicBool,
    ) -> Result<Vec<String>, GitError> {
        use std::io::BufRead as _;
        let mut command = self.program.command(Some(repository));
        command
            .args(["ls-tree", "-r", "--name-only", "-z"])
            .arg(commit.as_str())
            .stdout(Stdio::piped());
        read_with(&mut command, cancel, |child| {
            let stdout = child.stdout.take().ok_or(GitError::Cancelled)?;
            let mut reader = BufReader::new(stdout);
            let mut folders = std::collections::BTreeSet::new();
            let mut name = Vec::new();
            for listed in 0.. {
                name.clear();
                let read = std::io::Read::take(
                    &mut reader,
                    u64::try_from(MAX_LISTED_NAME_BYTES).unwrap_or(u64::MAX),
                )
                .read_until(0, &mut name)
                .map_err(|error| GitError::Failed {
                    excerpt: remote_text(&error.to_string()),
                })?;
                if read == 0 {
                    break;
                }
                if listed >= MAX_LISTED_NAMES || name.last() != Some(&0) {
                    return Err(GitError::LimitExceeded(Limit::TreeEntries(
                        MAX_LISTED_NAMES,
                    )));
                }
                let Ok(path) = std::str::from_utf8(&name[..name.len() - 1]) else {
                    continue;
                };
                let (folder, leaf) = path.rsplit_once('/').unwrap_or(("", path));
                if leaf.eq_ignore_ascii_case("SKILL.md") {
                    folders.insert(folder.to_owned());
                }
            }
            Ok(folders.into_iter().collect())
        })
    }

    /// Fetches `reference` (see the module documentation) with `depth` commits of history and
    /// returns its commit. A full commit the cache already holds is not fetched again.
    fn fetch_reference(
        &self,
        repository: &Path,
        remote: &str,
        reference: Option<&GitReference>,
        cancel: &AtomicBool,
        progress: Option<&AtomicU64>,
        depth: u32,
    ) -> Result<CommitId, Failure> {
        let fetch =
            |source: &str| self.fetch_into(repository, remote, source, cancel, progress, depth);
        let Some(reference) = reference.filter(|reference| reference.as_str() != "HEAD") else {
            return fetch("HEAD");
        };
        let name = reference.as_str();
        if let Some(commit) = reference.commit() {
            // A commit never changes, so one the cache already holds needs no network: a plugin
            // pinned to the catalog commit that was just fetched reads straight from the cache.
            if repository.join("HEAD").is_file()
                && self
                    .has_commit(repository, &commit, cancel)
                    .map_err(Failure::Local)?
            {
                return Ok(commit);
            }
            let fetched = fetch(name)?;
            return if fetched == commit {
                Ok(fetched)
            } else {
                Err(Failure::Fetch(another_commit()))
            };
        }
        if name.starts_with("refs/") {
            return fetch(name);
        }
        match fetch(&format!("refs/heads/{name}")) {
            Err(Failure::Fetch(GitError::ReferenceNotFound { .. })) => {
                fetch(&format!("refs/tags/{name}"))
            }
            other => other,
        }
    }

    /// Fetches `source` (a full commit or a qualified ref) with `depth` commits of history into
    /// `refs/kitling/fetch` and returns the commit it names. A stop or failure leaves the
    /// repository as it was, minus the temporary packs and git lock files the fetch left.
    fn fetch_into(
        &self,
        repository: &Path,
        remote: &str,
        source: &str,
        cancel: &AtomicBool,
        progress: Option<&AtomicU64>,
        depth: u32,
    ) -> Result<CommitId, Failure> {
        if !repository.join("HEAD").is_file() {
            self.init(repository, cancel).map_err(Failure::Local)?;
        }
        let pack = cache::pack_directory(repository);
        let held = cache::listed_bytes(&pack);
        let limit = held.saturating_add(self.limits.fetch_bytes);
        // The watchdog's look at the pack directory also reports how much has arrived.
        let over = || {
            let listed = cache::listed_bytes(&pack);
            if let Some(progress) = progress {
                progress.store(listed.saturating_sub(held), Ordering::Relaxed);
            }
            listed > limit
        };
        let depth = depth.to_string();
        let mut command = self.program.command(Some(repository));
        command
            .args([
                "fetch",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--depth",
                depth.as_str(),
                "--",
                remote,
            ])
            .arg(format!("+{source}:{FETCH_REF}"));
        let cap = Limit::FetchBytes(self.limits.fetch_bytes);
        let guard = Guard {
            timeout: self.limits.fetch_timeout,
            cancel,
            cap: Some((&over, cap)),
        };
        // A fetch that finished between two looks may still have gone over.
        let finished = process::run(&mut command, &guard, |_| ()).and_then(|finished| {
            if over() {
                Err(GitError::LimitExceeded(cap))
            } else {
                Ok(finished)
            }
        });
        let failure = match finished {
            Ok(finished) if finished.status.success() => {
                return self.resolve(repository, cancel).map_err(Failure::Local);
            }
            Ok(finished) => classify_failure(&finished.stderr),
            Err(stop) => stop,
        };
        cache::clear_interrupted_fetch(repository);
        Err(Failure::Fetch(failure))
    }

    /// Creates an empty bare repository with no template, so no sample hook is ever copied.
    fn init(&self, repository: &Path, cancel: &AtomicBool) -> Result<(), GitError> {
        let mut command = self.program.command(None);
        command
            .args(["init", "--bare", "--quiet", "--template="])
            .arg("--")
            .arg(repository);
        read_with(&mut command, cancel, |_| Ok(()))
    }

    /// The commit `refs/kitling/fetch` names (a tag is peeled to its commit).
    fn resolve(&self, repository: &Path, cancel: &AtomicBool) -> Result<CommitId, GitError> {
        let mut command = self.program.command(Some(repository));
        command
            .args(["rev-parse", "--verify", "--quiet"])
            .arg(format!("{FETCH_REF}^{{commit}}"))
            .stdout(Stdio::piped());
        let output = read_with(&mut command, cancel, |child| {
            Ok(process::read_all(child.stdout.take(), MAX_OBJECT_ID_BYTES))
        })?;
        CommitId::parse(String::from_utf8_lossy(&output).trim()).map_err(|_| {
            GitError::ReferenceNotFound {
                excerpt: "the reference does not name a commit".to_owned(),
            }
        })
    }

    /// Whether the cache holds `commit` (as a commit).
    fn has_commit(
        &self,
        repository: &Path,
        commit: &CommitId,
        cancel: &AtomicBool,
    ) -> Result<bool, GitError> {
        let mut command = self.program.command(Some(repository));
        command
            .args(["cat-file", "-e"])
            .arg(format!("{commit}^{{commit}}"));
        Ok(process::run(&mut command, &local_guard(cancel), |_| ())?
            .status
            .success())
    }

    /// Reads the folder `path` of `commit` from the cache.
    fn read(
        &self,
        repository: &Path,
        commit: &CommitId,
        path: Option<&UpstreamPath>,
        cancel: &AtomicBool,
    ) -> Result<GitSnapshot, GitError> {
        let mut command = self.program.command(Some(repository));
        command
            .args(["--literal-pathspecs", "ls-tree", "-r", "-t", "-l", "-z"])
            .arg(commit.as_str())
            .arg("--");
        if let Some(path) = path {
            command.arg(path.as_str());
        }
        command.stdout(Stdio::piped());
        let tree = read_with(&mut command, cancel, |child| {
            let stdout = child.stdout.take().ok_or(GitError::Cancelled)?;
            tree::read_tree(
                BufReader::new(stdout),
                path.map(UpstreamPath::as_str),
                self.limits.bundle,
                self.limits.tree_entries,
            )
        })?;
        let mut command = self.program.command(Some(repository));
        command
            .args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        let files = read_with(&mut command, cancel, |child| {
            let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
                return Err(GitError::Cancelled);
            };
            tree::read_blobs(&tree.files, &mut stdin, &mut BufReader::new(stdout))
        })?;
        let snapshot = UpstreamSnapshot::new(commit.clone(), files)
            .map_err(|error| GitError::BundleRefused(remote_text(&error.message)))?;
        Ok(GitSnapshot {
            snapshot,
            skipped: tree.skipped,
        })
    }

    /// How long a fetch waits for another fetch of the same URL.
    fn lock_wait(&self) -> Duration {
        self.limits.fetch_timeout.saturating_mul(2) + TIMEOUT
    }
}

/// Runs a local command under [`TIMEOUT`] with `reader` on its pipes. When the reader stops
/// early it kills the command and its error stands, also when closing the pipe killed the command
/// first; otherwise a failed exit is classified from git's stderr (so `fatal: not a tree object`
/// is never read as a missing path).
fn read_with<T>(
    command: &mut Command,
    cancel: &AtomicBool,
    reader: impl FnOnce(&mut Child) -> Result<T, GitError>,
) -> Result<T, GitError> {
    let finished = process::run(command, &local_guard(cancel), |child| {
        let value = reader(child);
        if value.is_err() {
            let _ = rustix::process::kill_process_group(
                rustix::process::Pid::from_child(child),
                rustix::process::Signal::KILL,
            );
        }
        value
    })?;
    if finished.status.success() {
        return finished.value;
    }
    let stopped = [rustix::process::Signal::KILL, rustix::process::Signal::PIPE]
        .map(rustix::process::Signal::as_raw);
    match finished.value {
        Err(error)
            if finished
                .status
                .signal()
                .is_some_and(|signal| stopped.contains(&signal)) =>
        {
            Err(error)
        }
        _ => Err(classify_failure(&finished.stderr)),
    }
}

/// Runs `attempt` against `repository`; when local work on a repository that existed
/// beforehand fails in a way a damaged cache could explain, removes it and tries once more. A
/// fetch failure is returned as is, so a network failure never costs the cache.
fn heal_once<T>(
    repository: &Path,
    attempt: impl Fn(&Path) -> Result<T, Failure>,
) -> Result<T, GitError> {
    let existed = repository.join("HEAD").is_file();
    match attempt(repository) {
        Err(Failure::Local(error)) if existed && error.may_be_damage() => {
            tracing::warn!(%error, "the cached git repository failed; fetching it again");
            cache::remove_repository(repository)?;
            attempt(repository).map_err(GitError::from)
        }
        other => other.map_err(GitError::from),
    }
}

/// The guard of a local command: [`TIMEOUT`] and cancellation.
const fn local_guard(cancel: &AtomicBool) -> Guard<'_> {
    Guard {
        timeout: TIMEOUT,
        cancel,
        cap: None,
    }
}

fn another_commit() -> GitError {
    GitError::ReferenceNotFound {
        excerpt: "the source answered with another commit".to_owned(),
    }
}
