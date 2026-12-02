//! `git` and the git cache as sources use them: found only when a source is fetched, one fetch
//! at a time, and collected across every Library on this machine.
//!
//! - **`git` is found lazily.** [`GitSources`] looks for `git` the first time a source is
//!   fetched, never when it is built, so opening a Library starts no `git` process (on a Mac
//!   without developer tools, `/usr/bin/git` would open Apple's install prompt). A failed look is
//!   kept for the session, so that prompt cannot appear again on every check.
//! - **One fetch at a time.** Holding the fetch slot is the one-fetch rule. A caller waits for it
//!   only as long as its [`Caller`] allows: the app long enough for another fetch to finish, the
//!   command line and agents a moment (so they cannot hold up the app's own fetches), and a
//!   cancelled caller not at all. A wait that runs out is [`GitError::Busy`].
//! - **Anonymous previews.** A [`Caller`] that is anonymous fetches with none of the user's
//!   authority ([`Git::anonymous`]) and may not name a private or shared address literal.
//! - **Collection.** Each Library keeps one file under the cache (`referenced/`) naming its data
//!   folder and the URLs its sources fetch from, rewritten whenever its sources change
//!   ([`GitSources::record_references`]); [`GitSources::collect`] removes what no Library on this
//!   machine references.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use domain::digest::sha256_hex;
use domain::trust::visible_text;
use domain::upstream::{
    CommitId, ProposedSource, SourceUrl, UpstreamPath, UpstreamPin, UpstreamSourceKind,
};
use engine::operation::Actor;

use super::{Git, GitCache, GitError, GitSnapshot, MAX_CACHE_BYTES, cache_directory};
use crate::private_fs::private_directory;

/// The folder under the git cache holding one file per Library: its data folder and the URLs
/// its sources fetch from.
const REFERENCED_DIRECTORY: &str = "referenced";
/// The empty private folder under the git cache that an anonymous fetch gets as `HOME`, so no
/// `~/.netrc` or other per-user file of the user's is read.
const ANONYMOUS_HOME_DIRECTORY: &str = "anonymous-home";
/// Largest `referenced/` file read; a bigger one is not a file Kitling wrote.
const MAX_REFERENCED_BYTES: u64 = 4 * 1024 * 1024;
/// How long the app waits for another fetch to free the slot: one fetch's commands, a retry,
/// and the local reads around them.
pub const APP_FETCH_WAIT: Duration = Duration::from_mins(3);
/// How long the command line and agents wait for the slot, so they never hold up the app.
pub const CALLER_FETCH_WAIT: Duration = Duration::from_secs(2);
/// Longest one fetch may run for the command line and agents, so a slow or stalled remote they
/// chose holds the one fetch slot well short of the app's own limit.
pub const CALLER_FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// How often a waiting caller looks at the slot again.
const SLOT_RETRY: Duration = Duration::from_millis(20);

type Locate = Box<dyn Fn() -> Result<Git, GitError> + Send + Sync>;

/// Who is fetching, and how: its cancel flag, whether it fetches anonymously, how long it
/// waits for the fetch slot, and how long its fetch may run.
#[derive(Clone, Copy, Debug)]
pub struct Caller<'a> {
    pub cancel: &'a AtomicBool,
    /// Fetches with none of the user's authority (see [`Git::anonymous`]).
    pub anonymous: bool,
    /// Longest wait for another fetch to free the slot.
    pub wait: Duration,
    /// Longest one fetch may run; `None` keeps `git`'s own limit (the app's 60 s).
    pub fetch_timeout: Option<Duration>,
    /// Where a fetch stores the bytes it has received so far, for a progress bar.
    pub progress: Option<&'a AtomicU64>,
}

impl<'a> Caller<'a> {
    /// The app: the user's credentials and a wait long enough for another fetch to finish.
    #[must_use]
    pub const fn app(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            anonymous: false,
            wait: APP_FETCH_WAIT,
            fetch_timeout: None,
            progress: None,
        }
    }

    /// This caller, storing a fetch's bytes so far in `progress`.
    #[must_use]
    pub const fn with_progress(self, progress: &'a AtomicU64) -> Self {
        Self {
            progress: Some(progress),
            ..self
        }
    }

    /// `actor` checking or reading a source the user added: the user's credentials, and a short
    /// wait and fetch timeout for anyone but the app.
    #[must_use]
    pub fn of(actor: &Actor, cancel: &'a AtomicBool) -> Self {
        if actor == &Actor::app() {
            Self::app(cancel)
        } else {
            Self {
                cancel,
                anonymous: false,
                wait: CALLER_FETCH_WAIT,
                fetch_timeout: Some(CALLER_FETCH_TIMEOUT),
                progress: None,
            }
        }
    }

    /// `actor` previewing a URL it chose: anonymous for anyone but the app.
    #[must_use]
    pub fn previewing(actor: &Actor, cancel: &'a AtomicBool) -> Self {
        Self {
            anonymous: actor != &Actor::app(),
            ..Self::of(actor, cancel)
        }
    }

    /// `actor` checking the source `kind` for updates: as [`Self::of`], except that anyone but
    /// the app checks a marketplace plugin anonymously, its catalog and its plugin alike, since
    /// a catalog chooses where the plugin is (sources plan, Decisions → Access).
    #[must_use]
    pub fn checking(actor: &Actor, kind: &UpstreamSourceKind, cancel: &'a AtomicBool) -> Self {
        if matches!(kind, UpstreamSourceKind::Marketplace { .. }) {
            Self::previewing(actor, cancel)
        } else {
            Self::of(actor, cancel)
        }
    }

    /// This caller without the user's authority, keeping its own wait and fetch limits: how a
    /// repository a catalog names is fetched unless it shares the catalog's host and owner.
    #[must_use]
    pub const fn anonymous(self) -> Self {
        Self {
            anonymous: true,
            ..self
        }
    }
}

/// `git` and the git cache, found and opened only when a source is fetched.
pub struct GitSources {
    /// The cache root; `None` derives it from the Kitling support directory on first use.
    cache_root: Option<PathBuf>,
    locate: Locate,
    /// `git` once looked for, or why it could not be used (kept for the session); holding the
    /// lock is the one-fetch-at-a-time rule.
    git: Mutex<Option<Result<Git, GitError>>>,
    /// Test fixtures: a stored URL fetched from a local `file://` repository instead.
    #[cfg(test)]
    remotes: Mutex<std::collections::BTreeMap<String, String>>,
    /// Test fixtures: the folder of each fetch, in order (`""` for a repository's root).
    #[cfg(test)]
    fetched: Mutex<Vec<String>>,
}

impl std::fmt::Debug for GitSources {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GitSources")
            .field("cache_root", &self.cache_root)
            .finish_non_exhaustive()
    }
}

type Slot<'a> = MutexGuard<'a, Option<Result<Git, GitError>>>;

impl GitSources {
    /// `git` from this process's `PATH`, with its cache under `cache_root` (or, for `None`, under
    /// the Kitling support directory). Looks for nothing until the first fetch.
    #[must_use]
    pub fn new(cache_root: Option<PathBuf>) -> Self {
        Self::with_locator(cache_root, Box::new(Git::locate))
    }

    pub(crate) fn with_locator(cache_root: Option<PathBuf>, locate: Locate) -> Self {
        Self {
            cache_root,
            locate,
            git: Mutex::new(None),
            #[cfg(test)]
            remotes: Mutex::default(),
            #[cfg(test)]
            fetched: Mutex::default(),
        }
    }

    /// A fixture `git` with its cache at `cache_root`.
    #[cfg(test)]
    pub(crate) fn for_tests(git: Git, cache_root: PathBuf) -> Self {
        Self::with_locator(Some(cache_root), Box::new(move || Ok(git.clone())))
    }

    /// Fetches `url` from the fixture repository `remote` in tests.
    #[cfg(test)]
    pub(crate) fn serve(&self, url: &str, remote: String) {
        self.remotes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(url.to_owned(), remote);
    }

    /// The folder of each fetch so far, in order (`""` for a repository's root).
    #[cfg(test)]
    pub(crate) fn fetched_folders(&self) -> Vec<String> {
        self.fetched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether `git` was ever looked for (the slot holds what was found). Opening a Library never
    /// looks. Waits for a fetch in progress.
    #[must_use]
    pub fn looked_for_git(&self) -> bool {
        self.git
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// What a URL is fetched from: the URL itself, except a test fixture.
    #[cfg_attr(not(test), allow(clippy::unused_self))] // Tests map URLs to fixtures here.
    fn remote(&self, url: &SourceUrl) -> String {
        #[cfg(test)]
        if let Some(remote) = self
            .remotes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(url.as_str())
        {
            return remote.clone();
        }
        url.as_str().to_owned()
    }

    fn cache_root(&self) -> Result<PathBuf, GitError> {
        self.cache_root.clone().map_or_else(
            || {
                crate::preferences::support_directory()
                    .map(|support| cache_directory(&support))
                    .ok_or_else(|| GitError::Cache("no Kitling support folder exists".to_owned()))
            },
            Ok,
        )
    }

    /// Takes the fetch slot, waiting at most `caller.wait` and never past a cancellation.
    fn slot(&self, caller: Caller<'_>) -> Result<Slot<'_>, GitError> {
        let started = Instant::now();
        loop {
            match self.git.try_lock() {
                Ok(slot) => return Ok(slot),
                Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => {
                    if caller.cancel.load(Ordering::Relaxed) {
                        return Err(GitError::Cancelled);
                    }
                    if started.elapsed() >= caller.wait {
                        return Err(GitError::Busy);
                    }
                    std::thread::sleep(SLOT_RETRY);
                }
            }
        }
    }

    /// Runs `work` with `git` (looked for now if it was not yet) and the cache, holding the
    /// fetch slot; anonymously when `caller` is.
    fn with_git<T>(
        &self,
        caller: Caller<'_>,
        work: impl FnOnce(&Git, &GitCache) -> Result<T, GitError>,
    ) -> Result<T, GitError> {
        let mut slot = self.slot(caller)?;
        let found = slot.get_or_insert_with(|| (self.locate)());
        let git = found.as_ref().map_err(Clone::clone)?;
        let git = caller.fetch_timeout.map_or_else(
            || git.clone(),
            |timeout| git.with_fetch_timeout_at_most(timeout),
        );
        let cache_root = self.cache_root()?;
        let cache = GitCache::open(cache_root.clone())?;
        let result = if caller.anonymous {
            let home = cache_root.join(ANONYMOUS_HOME_DIRECTORY);
            private_directory(&home, "the git cache").map_err(|error| cache_error(&error))?;
            work(&git.anonymous(&home), &cache)
        } else {
            work(&git, &cache)
        };
        drop(slot);
        result
    }

    /// Fetches `source`'s reference and reads its folder. An anonymous caller may not name a
    /// private or shared address literal.
    ///
    /// # Errors
    ///
    /// Returns the typed [`GitError`].
    pub fn fetch(
        &self,
        source: &ProposedSource,
        caller: Caller<'_>,
    ) -> Result<GitSnapshot, GitError> {
        if caller.anonymous && source.url.is_private_address() {
            return Err(GitError::Refused(
                "A preview from outside Kitling may not reach a private network address".to_owned(),
            ));
        }
        #[cfg(test)]
        self.fetched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(
                source
                    .path
                    .as_ref()
                    .map_or_else(String::new, ToString::to_string),
            );
        let remote = self.remote(&source.url);
        self.with_git(caller, |git, cache| {
            git.fetch_with_progress(
                cache,
                &remote,
                source.reference.as_ref(),
                source.path.as_ref(),
                caller.cancel,
                caller.progress,
            )
        })
    }

    /// Reads a pinned commit, from the cache when it holds it, and refuses files that do not
    /// reproduce the pin's digest.
    ///
    /// # Errors
    ///
    /// Returns the typed [`GitError`].
    pub fn read_pinned(
        &self,
        url: &SourceUrl,
        path: Option<&UpstreamPath>,
        pin: &UpstreamPin,
        caller: Caller<'_>,
    ) -> Result<GitSnapshot, GitError> {
        let remote = self.remote(url);
        self.with_git(caller, |git, cache| {
            git.read_pinned(cache, &remote, path, pin, caller.cancel)
        })
    }

    /// Reads the folder `path` of `commit` of `url` from the cache alone: never fetches, so it
    /// works offline.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::NotCached`] when the cache lacks the commit, or another typed
    /// [`GitError`].
    pub fn read_cached(
        &self,
        url: &SourceUrl,
        path: Option<&UpstreamPath>,
        commit: &CommitId,
        caller: Caller<'_>,
    ) -> Result<GitSnapshot, GitError> {
        let remote = self.remote(url);
        self.with_git(caller, |git, cache| {
            git.read_cached(cache, &remote, path, commit, caller.cancel)
        })
    }

    /// The folders of `source`'s repository (at its reference) that hold a `SKILL.md`, from
    /// tree names alone, so a repository over the bundle limits still lists.
    ///
    /// # Errors
    ///
    /// Returns the typed [`GitError`].
    pub fn list_skill_folders(
        &self,
        source: &ProposedSource,
        caller: Caller<'_>,
    ) -> Result<Vec<String>, GitError> {
        let remote = self.remote(&source.url);
        self.with_git(caller, |git, cache| {
            git.list_skill_folders(cache, &remote, source.reference.as_ref(), caller.cancel)
        })
    }

    /// Rewrites the file naming the URLs the Library at `library_root` references, which
    /// collection by any Library on this machine reads. The file is created owner-only without
    /// following a link and renamed into place. Starts no `git` and takes no fetch slot.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Cache`] when the file cannot be written.
    pub fn record_references(&self, library_root: &Path, urls: &[String]) -> Result<(), GitError> {
        let referenced_root = self.referenced_root()?;
        let library = library_root.to_string_lossy().into_owned();
        let mut record = library.clone();
        for url in urls.iter().filter_map(|url| SourceUrl::parse(url).ok()) {
            record.push('\n');
            record.push_str(&self.remote(&url));
        }
        let name = sha256_hex(library.as_bytes());
        // A unique temporary name: the write lane and `collect` may record the same Library at
        // once.
        crate::private_fs::replace_file(&referenced_root.join(&name), record.as_bytes())
            .map_err(|error| cache_error(&error))
    }

    /// Records the URLs the Library at `library_root` references (see
    /// [`Self::record_references`]), then removes every cached repository no Library on this
    /// machine references, and the least recently used ones over the 2 GiB cap. A Library folder
    /// that no longer exists stops counting, unless it sits on a volume that is not mounted
    /// (`/Volumes/<name>` absent): its URLs are kept until it returns. Only regular files under
    /// `referenced/` are read. Starts no `git`; waits for the fetch slot as `caller` allows.
    ///
    /// # Errors
    ///
    /// Returns [`GitError::Cache`] when the cache cannot be listed or written, and
    /// [`GitError::Busy`] or [`GitError::Cancelled`] when the slot stays taken.
    pub fn collect(
        &self,
        library_root: &Path,
        urls: &[String],
        caller: Caller<'_>,
    ) -> Result<usize, GitError> {
        let slot = self.slot(caller)?;
        let cache = GitCache::open(self.cache_root()?)?;
        self.record_references(library_root, urls)?;
        let referenced_root = self.referenced_root()?;
        let mut referenced = BTreeSet::new();
        for entry in std::fs::read_dir(&referenced_root)
            .map_err(|error| cache_error(&error))?
            .flatten()
        {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "tmp")
                || !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file())
            {
                continue;
            }
            let mut text = String::new();
            if std::fs::File::open(&path)
                .and_then(|file| file.take(MAX_REFERENCED_BYTES).read_to_string(&mut text))
                .is_err()
            {
                continue;
            }
            let mut lines = text.lines();
            let Some(owner) = lines.next() else {
                continue;
            };
            if !Path::new(owner).is_dir() && !on_unmounted_volume(Path::new(owner)) {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            referenced.extend(lines.map(str::to_owned));
        }
        let removed = cache.collect(referenced.iter().map(String::as_str), MAX_CACHE_BYTES);
        drop(slot);
        removed
    }

    /// The private `referenced/` folder under the cache.
    fn referenced_root(&self) -> Result<PathBuf, GitError> {
        let root = self.cache_root()?;
        GitCache::open(root.clone())?;
        let referenced_root = root.join(REFERENCED_DIRECTORY);
        private_directory(&referenced_root, "the git cache")
            .map_err(|error| cache_error(&error))?;
        Ok(referenced_root)
    }
}

/// Whether `path` is under `/Volumes/<name>` and that volume is not mounted now.
fn on_unmounted_volume(path: &Path) -> bool {
    let mut components = path.components();
    let (Some(std::path::Component::RootDir), Some(volumes), Some(name)) =
        (components.next(), components.next(), components.next())
    else {
        return false;
    };
    volumes.as_os_str() == "Volumes" && !Path::new("/Volumes").join(name).exists()
}

fn cache_error(error: &std::io::Error) -> GitError {
    GitError::Cache(visible_text(&error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Barrier};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn source() -> Result<ProposedSource, Box<dyn std::error::Error>> {
        Ok(ProposedSource::parse(
            "https://example.invalid/acme/skills",
            None,
            None,
        )?)
    }

    /// A `git` that could not be used is looked for once per session, so Apple's install
    /// prompt cannot open on every check.
    #[test]
    fn a_failed_git_lookup_is_kept_for_the_session() -> TestResult {
        let temp = tempfile::tempdir()?;
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&looks);
        let sources = GitSources::with_locator(
            Some(temp.path().join("cache")),
            Box::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                Err(GitError::Missing)
            }),
        );
        let never = AtomicBool::new(false);
        for _ in 0..3 {
            assert_eq!(
                sources.fetch(&source()?, Caller::app(&never)),
                Err(GitError::Missing)
            );
        }
        assert_eq!(looks.load(Ordering::Relaxed), 1, "git was looked for again");
        assert!(sources.looked_for_git());
        Ok(())
    }

    /// While one caller holds the fetch slot, another gives up as `Busy` within its wait, and
    /// a command-line or agent caller waits only a moment.
    #[test]
    fn a_held_slot_makes_a_second_caller_busy_within_its_wait() -> TestResult {
        let temp = tempfile::tempdir()?;
        let sources = GitSources::with_locator(
            Some(temp.path().join("cache")),
            Box::new(|| Err(GitError::Missing)),
        );
        let never = AtomicBool::new(false);
        let held = Barrier::new(2);
        let release = Barrier::new(2);
        std::thread::scope(|scope| -> TestResult {
            scope.spawn(|| {
                let slot = sources.slot(Caller::app(&never));
                held.wait();
                release.wait();
                drop(slot);
            });
            held.wait();
            let wait = Duration::from_millis(150);
            let started = Instant::now();
            let second = sources.fetch(
                &source()?,
                Caller {
                    cancel: &never,
                    anonymous: false,
                    wait,
                    fetch_timeout: None,
                    progress: None,
                },
            );
            let waited = started.elapsed();
            assert_eq!(second, Err(GitError::Busy));
            assert!(waited >= wait, "{waited:?}");
            assert!(waited < wait + Duration::from_secs(2), "{waited:?}");
            assert_eq!(
                Caller::of(&Actor::agent("codex")?, &never).wait,
                CALLER_FETCH_WAIT
            );
            assert_eq!(
                Caller::of(&Actor::cli("terminal")?, &never).wait,
                CALLER_FETCH_WAIT
            );
            assert_eq!(Caller::of(&Actor::app(), &never).wait, APP_FETCH_WAIT);
            // A cancelled caller stops waiting at once.
            let cancelled = AtomicBool::new(true);
            let started = Instant::now();
            assert_eq!(
                sources.fetch(&source()?, Caller::app(&cancelled)),
                Err(GitError::Cancelled)
            );
            assert!(started.elapsed() < Duration::from_secs(1));
            release.wait();
            Ok(())
        })?;
        Ok(())
    }

    /// Only the app previews with the user's authority; an anonymous caller may not reach a
    /// private or shared address literal, and git never runs for it.
    #[test]
    fn an_anonymous_caller_may_not_reach_a_private_address() -> TestResult {
        let temp = tempfile::tempdir()?;
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&looks);
        let sources = GitSources::with_locator(
            Some(temp.path().join("cache")),
            Box::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                Err(GitError::Missing)
            }),
        );
        let never = AtomicBool::new(false);
        let agent = Actor::agent("codex")?;
        assert!(Caller::previewing(&agent, &never).anonymous);
        assert!(Caller::previewing(&Actor::cli("terminal")?, &never).anonymous);
        assert!(!Caller::previewing(&Actor::app(), &never).anonymous);
        assert!(!Caller::of(&agent, &never).anonymous);
        // A check of a marketplace plugin by anyone but the app is anonymous, catalog and
        // plugin alike; a git source keeps the user's credentials for its owner's checks.
        let plugin = UpstreamSourceKind::Marketplace {
            catalog: source()?,
            plugin: domain::upstream::UpstreamName::parse("tool")?,
            location: source()?,
            definition: None,
        };
        for actor in [agent.clone(), Actor::cli("terminal")?] {
            let checking = Caller::checking(&actor, &plugin, &never);
            assert!(checking.anonymous, "{actor:?}");
            assert_eq!(checking.fetch_timeout, Some(CALLER_FETCH_TIMEOUT));
            assert!(!Caller::checking(&actor, &source()?.kind(), &never).anonymous);
        }
        assert!(!Caller::checking(&Actor::app(), &plugin, &never).anonymous);
        // Anonymous for a catalog's other owners, the app keeps its own limits.
        let app = Caller::app(&never).anonymous();
        assert!(app.anonymous);
        assert_eq!((app.wait, app.fetch_timeout), (APP_FETCH_WAIT, None));
        for url in [
            "https://10.1.2.3/acme/skills",
            "https://172.20.0.5/acme/skills",
            "ssh://git@192.168.0.2/acme/skills",
            "https://100.100.100.100/acme/skills",
        ] {
            let source = ProposedSource::parse(url, None, None)?;
            assert!(
                matches!(
                    sources.fetch(&source, Caller::previewing(&agent, &never)),
                    Err(GitError::Refused(_))
                ),
                "{url}"
            );
        }
        assert_eq!(
            looks.load(Ordering::Relaxed),
            0,
            "git ran for a private address"
        );
        // Positive control: the app's own preview of the same address reaches git.
        let private = ProposedSource::parse("https://10.1.2.3/acme/skills", None, None)?;
        assert_eq!(
            sources.fetch(&private, Caller::previewing(&Actor::app(), &never)),
            Err(GitError::Missing)
        );
        assert_eq!(looks.load(Ordering::Relaxed), 1);
        Ok(())
    }

    /// The `referenced/` file is written owner-only and never through a link; collection reads
    /// only regular files there, so a link or a folder planted beside them counts for nothing.
    #[test]
    fn referenced_files_are_private_and_links_are_skipped() -> TestResult {
        use std::os::unix::fs::PermissionsExt as _;
        let temp = tempfile::tempdir()?;
        let cache = temp.path().join("cache");
        let sources =
            GitSources::with_locator(Some(cache.clone()), Box::new(|| Err(GitError::Missing)));
        let library = temp.path().join("library");
        std::fs::create_dir_all(&library)?;
        let referenced = cache.join(REFERENCED_DIRECTORY);
        let name = sha256_hex(library.to_string_lossy().as_bytes());
        // A link planted where a temporary file could go is never written through.
        GitCache::open(cache.clone())?;
        std::fs::create_dir_all(&referenced)?;
        std::fs::set_permissions(&referenced, std::fs::Permissions::from_mode(0o700))?;
        let victim = temp.path().join("victim");
        std::fs::write(&victim, "untouched")?;
        std::os::unix::fs::symlink(&victim, referenced.join(format!("{name}.tmp")))?;
        sources.record_references(&library, &["https://github.com/acme/skills".to_owned()])?;
        assert_eq!(std::fs::read_to_string(&victim)?, "untouched");
        let written = referenced.join(&name);
        let metadata = std::fs::symlink_metadata(&written)?;
        assert!(metadata.is_file());
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

        // A link to a file naming a URL, under a name collection would read, counts for nothing.
        let other = temp.path().join("other-library");
        std::fs::create_dir_all(&other)?;
        let planted = temp.path().join("planted");
        std::fs::write(
            &planted,
            format!("{}\nhttps://github.com/acme/kept", other.display()),
        )?;
        std::os::unix::fs::symlink(&planted, referenced.join("linked"))?;
        std::fs::create_dir_all(referenced.join("folder"))?;
        // A cached repository for the planted URL, and one for this Library's URL.
        let key = |url: &str| sha256_hex(url.as_bytes());
        for url in [
            "https://github.com/acme/kept",
            "https://github.com/acme/skills",
        ] {
            std::fs::create_dir_all(cache.join(format!("{}.git", key(url))))?;
        }
        let never = AtomicBool::new(false);
        sources.collect(
            &library,
            &["https://github.com/acme/skills".to_owned()],
            Caller::app(&never),
        )?;
        assert!(
            !cache
                .join(format!("{}.git", key("https://github.com/acme/kept")))
                .exists(),
            "a linked file kept a repository"
        );
        assert!(
            cache
                .join(format!("{}.git", key("https://github.com/acme/skills")))
                .exists(),
            "positive control: a regular file keeps its URLs"
        );
        Ok(())
    }
}
