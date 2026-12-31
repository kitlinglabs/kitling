//! Whether Kitling may open a Project's folder, or one a link in a harness folder leads to, yet.
//!
//! macOS asks the person before an app first opens a folder in `~/Documents`, `~/Desktop` or
//! `~/Downloads`, and that open does not return until they answer. So the first open of each
//! Project's folder runs on a thread of its own. While it has not returned the Project is
//! *waiting*: nothing may open what lies in it ([`refuse_waiting`]), and nothing about it may be
//! concluded. Looking at a path (`stat`, resolving links) is not held back by macOS.
//!
//! A link in a harness folder (`~/.claude/skills/x`) or a git worktree can lead into one of those
//! three folders where no Project is. [`refuse_waiting`], which everything opening a path passes,
//! then asks for that folder itself, the same way: macOS asks once for each of the three. A folder
//! in one of them that opened (macOS lets one the person picked open) is not held back by it.
//!
//! macOS gives the permission to the process, so what is known here is the process's too: every
//! Library and lane shares it.

use std::{
    collections::HashMap,
    fmt, io,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, LazyLock, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use crate::read_models::ProjectFolder;

/// How long the first open of a folder may take before its Project counts as waiting. An ordinary
/// folder opens in well under a millisecond, so a reader waits this long only for a folder macOS
/// asks about, and once: whoever asks later is told at once.
const ANSWER_WAIT: Duration = Duration::from_secs(1);

static PROBES: LazyLock<Arc<Probes>> = LazyLock::new(|| {
    Arc::new(
        Probes::new(ANSWER_WAIT, |path| {
            drop(std::fs::read_dir(path));
        })
        .guarding(std::env::home_dir().map_or_else(Vec::new, |home| {
            ["Documents", "Desktop", "Downloads"]
                .iter()
                .filter_map(|folder| home.join(folder).canonicalize().ok())
                .collect()
        })),
    )
});

/// What can be said about the Project folder at `path` now. Can wait briefly for a folder no one
/// opened before, so never on the foreground.
#[must_use]
pub fn observe(path: &Path) -> ProjectFolder {
    PROBES.observe(path)
}

/// [`observe`] for each of `paths`, asked about together: they share one wait.
#[must_use]
pub fn observe_all(paths: &[&Path]) -> Vec<ProjectFolder> {
    PROBES.ask_all(paths);
    paths.iter().map(|path| PROBES.observe(path)).collect()
}

/// Whether the Project folder at `path` is still waiting, asking for it when no one did yet. Can
/// wait briefly, as [`observe`] does.
#[must_use]
pub fn project_waits(path: &Path) -> bool {
    PROBES.project_waits(path)
}

/// Whether `path` is or lies in a folder that is waiting, also through a link. Asks for nothing,
/// so a path that is only looked at makes macOS ask nothing either.
#[must_use]
pub fn is_waiting(path: &Path) -> bool {
    PROBES.is_waiting(path)
}

/// Refuses to open `path` while [`is_waiting`] holds for it, with an error that says why.
///
/// Every read or write of what a Project's or a harness's folder holds passes here first: one that
/// leads into a folder macOS asks about has that folder opened off this thread before. Can wait
/// briefly then, as [`observe`] does.
pub fn refuse_waiting(path: &Path) -> io::Result<()> {
    if PROBES.keeps_waiting(path) {
        Err(io::Error::new(io::ErrorKind::WouldBlock, FolderWaiting))
    } else {
        Ok(())
    }
}

/// [`refuse_waiting`] for a folder the person picked: opens that folder itself first, not the one
/// macOS guards it with.
pub fn refuse_waiting_folder(path: &Path) -> io::Result<()> {
    PROBES.project_waits(path);
    refuse_waiting(path)
}

/// Returns once the folder at `path` was opened or refused, however long macOS waits for an
/// answer. Never polled on the foreground: it can hold its thread briefly, as [`observe`] does.
pub async fn opened(path: &Path) {
    PROBES.opened(path).await;
}

/// Whether `error` is [`refuse_waiting`]'s.
#[must_use]
pub fn is_refusal(error: &io::Error) -> bool {
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<FolderWaiting>())
        .is_some()
}

/// Why something in a waiting folder was not opened.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("Kitling is waiting for permission to read this folder")]
pub struct FolderWaiting;

/// Which folder that waited was answered for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnsweredFolder {
    Project,
    /// One a link or a git worktree can lead into, a Project's or not: harness folders can hold
    /// what was skipped for it.
    Linked,
}

/// Calls `answered` with each folder reported as waiting once it was opened or refused.
///
/// Until the subscription drops, on the thread that opened the folder. Every Library in the
/// process hears of every folder, so a subscriber passes over the ones that are not its own.
#[must_use]
pub fn on_answer(
    answered: impl Fn(&Path, AnsweredFolder) + Send + Sync + 'static,
) -> AnswerSubscription {
    Probes::subscribe(&PROBES, answered)
}

/// Holds the folder at `path` as macOS does while its prompt is open, until the result is
/// answered or dropped, also when it was opened before.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn hold(path: &Path) -> HeldFolder {
    PROBES.lock().folders.remove(path);
    assert!(PROBES.start(path, Instant::now()), "the folder is opening");
    let mut modes = Vec::new();
    close(path, &mut modes);
    HeldFolder {
        path: path.to_path_buf(),
        modes,
    }
}

/// Takes the permission to read or write from everything in the folder at `path`, so whatever
/// opens it without asking here fails. Looking at it still works, as while macOS asks.
#[cfg(any(test, feature = "test-support"))]
fn close(path: &Path, modes: &mut Vec<(PathBuf, std::fs::Permissions)>) {
    use std::os::unix::fs::PermissionsExt as _;
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.is_symlink() {
        return;
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            close(&entry.path(), modes);
        }
    }
    let permissions = metadata.permissions();
    let looked_at = std::fs::Permissions::from_mode(permissions.mode() & !0o666);
    let closed = std::fs::set_permissions(path, looked_at);
    assert!(closed.is_ok(), "{}: {closed:?}", path.display());
    modes.push((path.to_path_buf(), permissions));
}

/// [`hold`] for a folder no Project has, which only a link leads into.
#[cfg(any(test, feature = "test-support"))]
#[must_use]
pub fn hold_linked(path: &Path) -> HeldFolder {
    PROBES.lock().held_links.push(path.to_path_buf());
    hold(path)
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Debug)]
pub struct HeldFolder {
    path: PathBuf,
    /// What each path in it allowed before, folders after what is in them.
    modes: Vec<(PathBuf, std::fs::Permissions)>,
}

#[cfg(any(test, feature = "test-support"))]
impl HeldFolder {
    /// The prompt is answered: whoever subscribed was called when this returns.
    pub fn answer(self) {
        drop(self);
    }
}

#[cfg(any(test, feature = "test-support"))]
impl Drop for HeldFolder {
    fn drop(&mut self) {
        for (path, permissions) in self.modes.drain(..).rev() {
            let _ = std::fs::set_permissions(path, permissions);
        }
        PROBES.finish(&self.path);
    }
}

type Listener = Arc<dyn Fn(&Path, AnsweredFolder) + Send + Sync>;

#[derive(Default)]
struct State {
    folders: HashMap<PathBuf, Folder>,
    listeners: Vec<(u64, Listener)>,
    last_listener: u64,
    #[cfg(any(test, feature = "test-support"))]
    held_links: Vec<PathBuf>,
}

enum Folder {
    Opening {
        /// The folder with its links resolved, which is how some paths in it are spelled.
        resolved: PathBuf,
        due: Instant,
        /// Someone was told it waits, so its answer is news.
        reported: bool,
        /// A thread is opening it. Without one it waits until the next read asks again.
        started: bool,
    },
    /// Its open returned, whatever it said. macOS asks once, so later opens return at once.
    Answered { resolved: PathBuf },
}

impl Folder {
    fn resolved(&self) -> &Path {
        match self {
            Self::Opening { resolved, .. } | Self::Answered { resolved } => resolved,
        }
    }
}

type Job = Box<dyn FnOnce() + Send>;

struct Probes {
    state: Mutex<State>,
    answered: Condvar,
    /// How many folders are opening: nearly always none, which a reader learns without the lock.
    opening: AtomicUsize,
    wait: Duration,
    open: Box<dyn Fn(&Path) + Send + Sync>,
    spawn: Box<dyn Fn(Job) -> io::Result<()> + Send + Sync>,
    /// The folders macOS asks about, with their links resolved.
    guarded: Vec<PathBuf>,
    /// How many of `guarded` were not opened yet. Once it is 0 nothing has to be resolved to
    /// learn that a path leads into none of them.
    unanswered: AtomicUsize,
}

impl Probes {
    fn new(wait: Duration, open: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        Self {
            state: Mutex::default(),
            answered: Condvar::new(),
            opening: AtomicUsize::new(0),
            wait,
            open: Box::new(open),
            spawn: Box::new(|job| {
                std::thread::Builder::new()
                    .name("kitling-folder-access".to_owned())
                    .spawn(job)
                    .map(drop)
            }),
            guarded: Vec::new(),
            unanswered: AtomicUsize::new(0),
        }
    }

    fn guarding(mut self, folders: Vec<PathBuf>) -> Self {
        self.unanswered = AtomicUsize::new(folders.len());
        self.guarded = folders;
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn observe(self: &Arc<Self>, path: &Path) -> ProjectFolder {
        if self.project_waits(path) {
            ProjectFolder::Waiting
        } else {
            ProjectFolder::read(path)
        }
    }

    fn ask_all(self: &Arc<Self>, paths: &[&Path]) {
        for path in paths {
            self.ask(path);
        }
    }

    fn project_waits(self: &Arc<Self>, path: &Path) -> bool {
        self.ask(path);
        self.waits_on(|folders| {
            folders
                .get_key_value(path)
                .map(|(folder, _)| folder.clone())
        })
    }

    async fn opened(self: &Arc<Self>, path: &Path) {
        let (answered, answer) = async_channel::bounded(1);
        let folder = path.to_path_buf();
        let _subscription = Self::subscribe(self, move |answer, _| {
            if answer == folder {
                let _ = answered.try_send(());
            }
        });
        // Without a thread opening it no answer comes: whoever reads it next asks again.
        if self.project_waits(path) && self.is_known(path) {
            let _ = answer.recv().await;
        }
    }

    /// [`Self::is_waiting`] for a path about to be opened: asks for the folder macOS guards it
    /// with first, unless that or a folder in it that holds the path was asked for before.
    fn keeps_waiting(self: &Arc<Self>, path: &Path) -> bool {
        if self.unanswered.load(Ordering::Acquire) == 0 {
            return self.is_waiting(path);
        }
        // What does not resolve is not there to open.
        let Ok(resolved) = path.canonicalize() else {
            return self.is_waiting(path);
        };
        let guarded = self
            .guarded
            .iter()
            .find(|folder| resolved.starts_with(folder));
        if let Some(guarded) = guarded {
            let folder = match deepest(&self.lock().folders, |_, folder| {
                resolved.starts_with(folder)
            }) {
                None => Some(guarded.clone()),
                Some((folder, Folder::Opening { started: false, .. })) => Some(folder.clone()),
                Some(_) => None,
            };
            if let Some(folder) = folder {
                self.ask(&folder);
            }
        }
        self.waits(path, Some(&resolved))
    }

    fn is_waiting(&self, path: &Path) -> bool {
        if self.opening.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.waits(path, path.canonicalize().ok().as_deref())
    }

    fn waits(&self, path: &Path, resolved: Option<&Path>) -> bool {
        if self.opening.load(Ordering::Acquire) == 0 {
            return false;
        }
        let real = resolved.map_or_else(|| resolve_existing(path), Path::to_path_buf);
        self.waits_on(|folders| {
            // Where the path is spelled and where it leads each have to be open.
            let spelled = deepest(folders, |folder, resolved| {
                path.starts_with(folder) || path.starts_with(resolved)
            });
            let led_to = deepest(folders, |_, resolved| real.starts_with(resolved));
            [spelled, led_to]
                .into_iter()
                .flatten()
                .find(|(_, folder)| matches!(folder, Folder::Opening { .. }))
                .map(|(path, _)| path.clone())
        })
    }

    /// Opens the folder at `path` on a thread of its own unless it was opened before or is
    /// opening. There is nothing to ask about a path that is not a folder.
    fn ask(self: &Arc<Self>, path: &Path) {
        if self.is_known(path) || !path.is_dir() {
            return;
        }
        if !self.start(path, Instant::now() + self.wait) {
            return;
        }
        let probes = Arc::clone(self);
        let folder = path.to_path_buf();
        let spawned = (self.spawn)(Box::new(move || {
            (probes.open)(&folder);
            probes.finish(&folder);
        }));
        if let Err(error) = spawned {
            tracing::warn!(%error, "could not start a thread to open a folder");
            if let Some(Folder::Opening { due, started, .. }) = self.lock().folders.get_mut(path) {
                *due = Instant::now();
                *started = false;
            }
            self.answered.notify_all();
        }
    }

    /// Whether the folder at `path` was opened before or is opening.
    fn is_known(&self, path: &Path) -> bool {
        self.lock()
            .folders
            .get(path)
            .is_some_and(|folder| !matches!(folder, Folder::Opening { started: false, .. }))
    }

    /// Whether the folder at `path` is opening from now on, rather than known already.
    fn start(&self, path: &Path, due: Instant) -> bool {
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut state = self.lock();
        match state.folders.get_mut(path) {
            Some(Folder::Opening {
                due: waits_until,
                started: started @ false,
                ..
            }) => {
                *waits_until = due;
                *started = true;
                return true;
            }
            Some(_) => return false,
            None => {}
        }
        state.folders.insert(
            path.to_path_buf(),
            Folder::Opening {
                resolved,
                due,
                reported: false,
                started: true,
            },
        );
        self.opening.fetch_add(1, Ordering::AcqRel);
        drop(state);
        true
    }

    fn finish(&self, path: &Path) {
        let mut state = self.lock();
        let resolved = state
            .folders
            .get(path)
            .map_or(path, Folder::resolved)
            .to_path_buf();
        // A link can lead there too, whether or not a Project has it.
        let is_linked = self
            .guarded
            .iter()
            .any(|folder| resolved.starts_with(folder));
        let before = state
            .folders
            .insert(path.to_path_buf(), Folder::Answered { resolved });
        self.opening.fetch_sub(1, Ordering::AcqRel);
        let is_guarded = self.guarded.iter().any(|folder| folder == path);
        if is_guarded && !matches!(before, Some(Folder::Answered { .. })) {
            self.unanswered.fetch_sub(1, Ordering::AcqRel);
        }
        #[cfg(any(test, feature = "test-support"))]
        let is_linked = is_linked || state.held_links.iter().any(|folder| folder == path);
        let listeners = if matches!(before, Some(Folder::Opening { reported: true, .. })) {
            tracing::info!("a folder that waited for permission can be checked");
            state
                .listeners
                .iter()
                .map(|(_, listener)| Arc::clone(listener))
                .collect()
        } else {
            Vec::new()
        };
        drop(state);
        self.answered.notify_all();
        let answered = if is_linked {
            AnsweredFolder::Linked
        } else {
            AnsweredFolder::Project
        };
        for listener in listeners {
            listener(path, answered);
        }
    }

    /// Whether the folder `chosen` picks is still opening once its time is up.
    fn waits_on(&self, chosen: impl Fn(&HashMap<PathBuf, Folder>) -> Option<PathBuf>) -> bool {
        let mut state = self.lock();
        loop {
            let folder = chosen(&state.folders).and_then(|path| state.folders.get_mut(&path));
            let Some(Folder::Opening { due, reported, .. }) = folder else {
                return false;
            };
            let left = due.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if !std::mem::replace(reported, true) {
                    tracing::info!("waiting for permission to read a folder");
                }
                return true;
            }
            state = self
                .answered
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn subscribe(
        probes: &Arc<Self>,
        answered: impl Fn(&Path, AnsweredFolder) + Send + Sync + 'static,
    ) -> AnswerSubscription {
        let mut state = probes.lock();
        state.last_listener += 1;
        let id = state.last_listener;
        state.listeners.push((id, Arc::new(answered)));
        drop(state);
        AnswerSubscription {
            probes: Arc::clone(probes),
            id,
        }
    }
}

/// The innermost of `folders` that `holds` a path, given each one's path as registered and as
/// resolved.
fn deepest(
    folders: &HashMap<PathBuf, Folder>,
    holds: impl Fn(&Path, &Path) -> bool,
) -> Option<(&PathBuf, &Folder)> {
    folders
        .iter()
        .filter(|(path, folder)| holds(path, folder.resolved()))
        .max_by_key(|(_, folder)| folder.resolved().components().count())
}

/// `path` with the links in what is there of it resolved.
fn resolve_existing(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|there| Some((there.canonicalize().ok()?, path.strip_prefix(there).ok()?)))
        .map_or_else(
            || path.to_path_buf(),
            |(resolved, rest)| resolved.join(rest),
        )
}

/// See [`on_answer`].
pub struct AnswerSubscription {
    probes: Arc<Probes>,
    id: u64,
}

impl fmt::Debug for AnswerSubscription {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnswerSubscription")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for AnswerSubscription {
    fn drop(&mut self) {
        self.probes
            .lock()
            .listeners
            .retain(|(id, _)| *id != self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn a_folder_whose_open_does_not_return_waits_until_it_does() -> TestResult {
        let project = tempfile::tempdir()?;
        let skill = project.path().join("skill.md");
        std::fs::write(&skill, "# Skill\n")?;
        let link = tempfile::tempdir()?;
        let linked = link.path().join("linked.md");
        std::os::unix::fs::symlink(&skill, &linked)?;
        let (answer, prompt) = mpsc::channel::<()>();
        let prompt = Mutex::new(prompt);
        let opens = Arc::new(AtomicUsize::new(0));
        let probes = Arc::new(Probes::new(Duration::ZERO, {
            let opens = Arc::clone(&opens);
            move |_| {
                opens.fetch_add(1, Ordering::SeqCst);
                let _ = prompt.lock().map(|prompt| prompt.recv());
            }
        }));
        let (heard, answers) = mpsc::channel();
        let _subscription = Probes::subscribe(&probes, move |folder, answered| {
            let _ = heard.send((folder.to_path_buf(), answered));
        });

        assert_eq!(probes.observe(project.path()), ProjectFolder::Waiting);
        assert_eq!(probes.observe(project.path()), ProjectFolder::Waiting);
        assert!(probes.is_waiting(&skill));
        assert!(probes.is_waiting(&linked), "a link into it opens it too");
        assert!(!probes.is_waiting(link.path()));

        answer.send(())?;
        assert_eq!(
            answers.recv()?,
            (project.path().to_path_buf(), AnsweredFolder::Project)
        );
        assert_eq!(opens.load(Ordering::SeqCst), 1, "one open per folder");
        assert_eq!(probes.observe(project.path()), ProjectFolder::Present);
        assert!(!probes.is_waiting(&skill));
        Ok(())
    }

    #[test]
    fn a_link_into_a_guarded_folder_waits_without_opening_it_here() -> TestResult {
        let documents = tempfile::tempdir()?;
        let documents = documents.path().canonicalize()?;
        std::fs::create_dir_all(documents.join("notes/skill"))?;
        let harness = tempfile::tempdir()?;
        let linked = harness.path().join("skill");
        std::os::unix::fs::symlink(documents.join("notes/skill"), &linked)?;
        let own = harness.path().join("own");
        std::fs::create_dir(&own)?;
        let (answer, prompt) = mpsc::channel::<()>();
        let prompt = Mutex::new(prompt);
        let (opened, opens) = mpsc::channel();
        let probes = Arc::new(
            Probes::new(Duration::ZERO, move |path| {
                let _ = opened.send((path.to_path_buf(), std::thread::current().id()));
                let _ = prompt.lock().map(|prompt| prompt.recv());
            })
            .guarding(vec![documents.clone()]),
        );
        let (heard, answers) = mpsc::channel();
        let _subscription = Probes::subscribe(&probes, move |folder, answered| {
            let _ = heard.send((folder.to_path_buf(), answered));
        });

        assert!(!probes.is_waiting(&linked), "looking at it asks nothing");
        assert!(!probes.keeps_waiting(&own));
        assert!(!probes.keeps_waiting(&documents.join("gone")));
        assert_eq!(opens.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert!(probes.keeps_waiting(&linked));
        assert!(probes.keeps_waiting(&linked.join(".")));
        assert!(probes.is_waiting(&linked));
        assert!(!probes.keeps_waiting(&own), "the rest is read meanwhile");
        let (path, thread) = opens.recv()?;
        assert_eq!(path, documents);
        assert_ne!(thread, std::thread::current().id());

        answer.send(())?;
        assert_eq!(answers.recv()?, (documents, AnsweredFolder::Linked));
        assert!(!probes.keeps_waiting(&linked));
        assert_eq!(
            opens.try_recv(),
            Err(mpsc::TryRecvError::Empty),
            "macOS asks once"
        );
        Ok(())
    }

    #[test]
    fn a_folder_that_opened_is_read_while_the_one_around_it_waits() -> TestResult {
        let documents = tempfile::tempdir()?;
        let documents = documents.path().canonicalize()?;
        let project = documents.join("project");
        std::fs::create_dir_all(project.join("skills"))?;
        std::fs::create_dir(documents.join("other"))?;
        let (answer, prompt) = mpsc::channel::<()>();
        let prompt = Mutex::new(prompt);
        let (opened, opens) = mpsc::channel();
        // macOS lets a folder the person picked open without asking about the one around it.
        let probes = Arc::new(
            Probes::new(Duration::from_millis(50), {
                let documents = documents.clone();
                move |path| {
                    let _ = opened.send(path.to_path_buf());
                    if *path == *documents {
                        let _ = prompt.lock().map(|prompt| prompt.recv());
                    }
                }
            })
            .guarding(vec![documents.clone()]),
        );
        assert_eq!(probes.observe(&project), ProjectFolder::Present);
        assert!(!probes.keeps_waiting(&project.join("skills")));
        assert_eq!(opens.try_iter().collect::<Vec<_>>(), [project.as_path()]);

        assert!(probes.keeps_waiting(&documents.join("other")));
        assert!(!probes.keeps_waiting(&project.join("skills")));
        assert!(!probes.is_waiting(&project.join("new.md")), "not there yet");
        std::os::unix::fs::symlink(documents.join("other"), project.join("link"))?;
        assert!(probes.keeps_waiting(&project.join("link")));
        assert!(probes.is_waiting(&project.join("link/new.md")));
        answer.send(())?;
        Ok(())
    }

    #[test]
    fn a_folder_no_thread_could_open_waits_until_one_can() -> TestResult {
        let documents = tempfile::tempdir()?;
        let documents = documents.path().canonicalize()?;
        let linked = documents.join("skill");
        std::fs::create_dir(&linked)?;
        let project = tempfile::tempdir()?;
        let has_thread = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut probes = Probes::new(Duration::from_secs(600), |_| {}).guarding(vec![documents]);
        probes.spawn = Box::new({
            let has_thread = Arc::clone(&has_thread);
            move |job| {
                if !has_thread.load(Ordering::SeqCst) {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                std::thread::spawn(job);
                Ok(())
            }
        });
        let probes = Arc::new(probes);
        assert_eq!(probes.observe(project.path()), ProjectFolder::Waiting);
        assert!(probes.is_waiting(&project.path().join("skill.md")));
        assert!(probes.keeps_waiting(&linked));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            std::pin::pin!(probes.opened(project.path()))
                .poll(&mut context)
                .is_ready(),
            "no answer comes from a thread that never started"
        );

        has_thread.store(true, Ordering::SeqCst);
        assert_eq!(probes.observe(project.path()), ProjectFolder::Present);
        assert!(!probes.is_waiting(project.path()));
        assert!(!probes.keeps_waiting(&linked), "asked for again");
        Ok(())
    }

    #[test]
    fn a_project_in_a_guarded_folder_is_answered_for_links_too() -> TestResult {
        let documents = tempfile::tempdir()?;
        let documents = documents.path().canonicalize()?;
        let project = documents.join("dotfiles");
        std::fs::create_dir(&project)?;
        let (answer, prompt) = mpsc::channel::<()>();
        let prompt = Mutex::new(prompt);
        let probes = Arc::new(
            Probes::new(Duration::ZERO, move |_| {
                let _ = prompt.lock().map(|prompt| prompt.recv());
            })
            .guarding(vec![documents]),
        );
        let (heard, answers) = mpsc::channel();
        let _subscription = Probes::subscribe(&probes, move |folder, answered| {
            let _ = heard.send((folder.to_path_buf(), answered));
        });
        assert_eq!(probes.observe(&project), ProjectFolder::Waiting);
        assert!(probes.keeps_waiting(&project), "a link into it is skipped");
        answer.send(())?;
        assert_eq!(answers.recv()?, (project, AnsweredFolder::Linked));
        Ok(())
    }

    #[test]
    fn an_ordinary_folder_is_reported_by_the_read_that_asks_first() -> TestResult {
        let project = tempfile::tempdir()?;
        let gone = project.path().join("gone");
        // Never waited out: the open returns first and ends the wait.
        let probes = Arc::new(Probes::new(Duration::from_secs(600), |_| {}));
        assert_eq!(probes.observe(project.path()), ProjectFolder::Present);
        assert_eq!(probes.observe(&gone), ProjectFolder::Missing);
        std::fs::create_dir(&gone)?;
        assert_eq!(probes.observe(&gone), ProjectFolder::Present);
        Ok(())
    }
}
