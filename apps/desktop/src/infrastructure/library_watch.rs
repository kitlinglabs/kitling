use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

use async_channel::{Receiver, Sender};
#[cfg(test)]
use domain::library::Project;
use engine::usage::UsageEvidenceGateway;
#[cfg(test)]
use engine::usage::UsageSourceKey;
#[cfg(test)]
use engine::usage::{UsageChangedPath, UsageSourceChange};
#[cfg(test)]
use harnesses::discovery::discovery_watch_roots_for_harnesses;
#[cfg(test)]
use harnesses::inventory::supported_harnesses;
use harnesses::{
    configuration::HarnessConfiguration,
    inventory::{DetectionWatch, DetectionWatchRoot, HarnessEnvironment},
    usage::NativeUsageEvidenceGateway,
};
#[cfg(test)]
use notify::EventKind;
use notify::{Event, RecursiveMode};

pub mod watch_invalidation;
use desktop_app::library_watch::{
    LibraryWatch, LibraryWatchChange, LibraryWatcher, PendingWatch, RootedRequest,
    WatchInvalidation, WatchMessage, WatchRoots, lock_unpoisoned,
};
use watch_invalidation::ActivityWatchRoot;

#[derive(Debug, thiserror::Error)]
pub enum LibraryWatchError {
    #[error("could not resolve {}: {source}", path.display())]
    ResolvePath {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("the library root {} does not have a watchable parent", .0.display())]
    NoWatchableParent(PathBuf),
    #[error("could not start filesystem watching: {0}")]
    Start(#[source] notify::Error),
    #[error("could not watch {}: {source}", path.display())]
    Watch {
        path: PathBuf,
        source: notify::Error,
    },
    #[error("could not apply filesystem watches: {0}")]
    Commit(#[source] notify::Error),
}

/// What the event callback shares with the runtime.
#[derive(Debug, Default)]
struct WatchShared {
    pending: Mutex<PendingWatch>,
    /// What the running watch covers.
    watched: Mutex<Vec<(PathBuf, RecursiveMode)>>,
}

impl WatchShared {
    /// Whether the watch on `root` still covers what is there now. `FSEvents` watches a path, so
    /// it follows a file or folder replaced by another of its kind; other systems watch the old
    /// file.
    fn is_still_watched(&self, root: &Path) -> bool {
        if !cfg!(target_os = "macos") {
            return false;
        }
        let mode = lock_unpoisoned(&self.watched)
            .iter()
            .find(|(path, _)| path == root)
            .map(|(_, mode)| *mode);
        mode.is_some_and(|mode| {
            std::fs::metadata(root)
                .is_ok_and(|metadata| metadata.is_dir() == (mode == RecursiveMode::Recursive))
        })
    }
}

type WatchMailbox = Arc<WatchShared>;

fn drain_pending(mailbox: &WatchMailbox) -> Vec<WatchMessage> {
    lock_unpoisoned(&mailbox.pending).take_messages()
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WatchPlan {
    pub watches: Vec<(PathBuf, RecursiveMode)>,
    pub root_watched: bool,
    pub source_roots_watched: HashSet<PathBuf>,
    pub activity_roots_watched: HashSet<PathBuf>,
    pub watched_parents: HashSet<PathBuf>,
}

/// Only the Library root is also watched through its nearest existing parent, unless that parent
/// is broad. A missing source or activity root is polled for instead
/// ([`LibraryWatchRuntime::poll_presence`]): its parent would watch a whole project.
pub fn plan_watches(
    root: &Path,
    source_roots: &[PathBuf],
    activity_roots: &[ActivityWatchRoot],
    home: Option<&Path>,
) -> WatchPlan {
    let mut plan = WatchPlan::default();
    let mut recursive: Vec<PathBuf> = Vec::new();
    // Observes creation, rename, or replacement of the library root itself.
    if let Some(parent) = nearest_existing_parent(root)
        && parent.parent().is_some()
        && !home.is_some_and(|home| home.starts_with(parent))
    {
        plan.watched_parents.insert(parent.to_path_buf());
        plan.watches
            .push((parent.to_path_buf(), RecursiveMode::NonRecursive));
    }
    if root.is_dir() {
        plan.watches
            .push((root.to_path_buf(), RecursiveMode::Recursive));
        plan.root_watched = true;
        recursive.push(root.to_path_buf());
    }
    for source_root in source_roots {
        if source_root.starts_with(root) {
            // The recursive library watch covers this root. A second recursive watch can fail
            // or downgrade the native backend's watch.
            continue;
        }
        if !source_root.exists()
            || recursive
                .iter()
                .any(|watched| source_root.starts_with(watched))
        {
            continue;
        }
        let mode = if source_root.is_dir() {
            recursive.push(source_root.clone());
            RecursiveMode::Recursive
        } else {
            RecursiveMode::NonRecursive
        };
        plan.watches.push((source_root.clone(), mode));
        plan.source_roots_watched.insert(source_root.clone());
    }
    for activity_root in activity_roots {
        let path = &activity_root.path;
        if path.is_dir() && !recursive.iter().any(|watched| path.starts_with(watched)) {
            plan.watches.push((path.clone(), RecursiveMode::Recursive));
            plan.activity_roots_watched.insert(path.clone());
            recursive.push(path.clone());
        }
    }
    plan
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Watching {
    Native,
    #[cfg(test)]
    Inert,
}

type NativeWatcher = Box<dyn notify::Watcher + Send>;

#[derive(Clone, Copy, Debug)]
pub struct NativeLibraryWatcher {
    watching: Watching,
}

impl NativeLibraryWatcher {
    pub const fn native() -> Self {
        Self {
            watching: Watching::Native,
        }
    }
}

impl LibraryWatcher for NativeLibraryWatcher {
    fn start(
        &self,
        roots: &WatchRoots<'_>,
    ) -> Result<Option<Box<dyn LibraryWatch>>, desktop_app::library_watch::LibraryWatchError> {
        start_with_configuration(
            roots.root,
            roots.sources,
            roots.plugins,
            roots.host.environment(),
            roots.host.configuration(),
            self.watching,
        )
        .map(|runtime| Some(Box::new(runtime) as Box<dyn LibraryWatch>))
        .map_err(|error| desktop_app::library_watch::LibraryWatchError(error.to_string()))
    }
}

impl LibraryWatch for LibraryWatchRuntime {
    fn receiver(&self) -> Receiver<()> {
        Self::receiver(self)
    }

    fn drain_messages(&self) -> Vec<WatchMessage> {
        Self::drain_messages(self)
    }

    fn rearm(&mut self) -> Result<(), desktop_app::library_watch::LibraryWatchError> {
        Self::rearm(self)
            .map_err(|error| desktop_app::library_watch::LibraryWatchError(error.to_string()))
    }

    fn catch_up_invalidation(&self) -> WatchInvalidation {
        Self::catch_up_invalidation(self)
    }

    fn poll_presence(&mut self) -> Option<WatchInvalidation> {
        Self::poll_presence(self)
    }
}

pub struct LibraryWatchRuntime {
    watcher: NativeWatcher,
    #[cfg_attr(not(test), allow(dead_code, reason = "read by tests"))]
    watching: Watching,
    receiver: Receiver<()>,
    mailbox: WatchMailbox,
    root: PathBuf,
    home: Option<PathBuf>,
    source_roots: Vec<PathBuf>,
    plugin_roots: Vec<PathBuf>,
    activity_roots: Vec<ActivityWatchRoot>,
    detection_roots: Vec<DetectionWatchRoot>,
    plan: WatchPlan,
    presence: Vec<PathState>,
    /// Whether the last rearm found a harness installed or removed since the poll before it.
    detection_changed: bool,
}

impl LibraryWatchRuntime {
    pub fn receiver(&self) -> Receiver<()> {
        self.receiver.clone()
    }

    pub fn drain_messages(&self) -> Vec<WatchMessage> {
        drain_pending(&self.mailbox)
    }

    #[cfg(test)]
    pub const fn watching(&self) -> Watching {
        self.watching
    }

    #[cfg(test)]
    pub const fn root_watched(&self) -> bool {
        self.plan.root_watched
    }

    /// Each `FSEvents` `watch`/`unwatch` call restarts the native stream, so the change is one
    /// batch. Events between the stop and the restart are lost, so callers must follow a rearm
    /// with [`Self::catch_up_invalidation`].
    pub fn rearm(&mut self) -> Result<(), LibraryWatchError> {
        let plan = plan_watches(
            &self.root,
            &[self.source_roots.as_slice(), self.plugin_roots.as_slice()].concat(),
            &self.activity_roots,
            self.home.as_deref(),
        );
        let result = apply_watch_plan(&mut self.watcher, &self.plan, &plan);
        self.plan = plan;
        // After an error some of the plan is not watched, so any replaced root re-arms again.
        *lock_unpoisoned(&self.mailbox.watched) = if result.is_ok() {
            self.plan.watches.clone()
        } else {
            Vec::new()
        };
        let presence = self.current_presence();
        let detection = self.detection_start()..;
        // The first rearm starts the watch: there is nothing before it to compare with.
        self.detection_changed =
            !self.presence.is_empty() && presence[detection.clone()] != self.presence[detection];
        self.presence = presence;
        result
    }

    pub fn catch_up_invalidation(&self) -> WatchInvalidation {
        WatchInvalidation {
            library: Some(LibraryWatchChange {
                resource_ids: None,
                root_changed: false,
                rescan: true,
            }),
            sources: (!self.source_roots.is_empty()).then(RootedRequest::source_rescan),
            activity: (!self.activity_roots.is_empty())
                .then(|| RootedRequest::activity_rescan(false)),
            harness_detection_changed: self.detection_changed,
            plugins: !self.plugin_roots.is_empty(),
            plugin_root_changed: false,
        }
    }

    pub fn poll_presence(&mut self) -> Option<WatchInvalidation> {
        let presence = self.current_presence();
        let previous = std::mem::replace(&mut self.presence, presence);
        let changed = |range: std::ops::Range<usize>| {
            range
                .into_iter()
                .any(|index| previous.get(index) != self.presence.get(index))
        };
        let sources_start = 1;
        let plugins_start = sources_start + self.source_roots.len();
        let activity_start = plugins_start + self.plugin_roots.len();
        let detection_start = self.detection_start();
        let library_changed = changed(0..sources_start);
        let sources_changed = changed(sources_start..plugins_start);
        let plugins_changed = changed(plugins_start..activity_start);
        let activity_changed = changed(activity_start..detection_start);
        let detection_changed = changed(detection_start..self.presence.len());
        if !(library_changed
            || sources_changed
            || plugins_changed
            || activity_changed
            || detection_changed)
        {
            return None;
        }
        Some(WatchInvalidation {
            library: (library_changed || detection_changed).then_some(LibraryWatchChange {
                resource_ids: None,
                root_changed: library_changed,
                rescan: false,
            }),
            sources: sources_changed.then(RootedRequest::sources_root_changed),
            activity: activity_changed.then(|| RootedRequest::activity_rescan(true)),
            harness_detection_changed: detection_changed,
            plugins: plugins_changed,
            plugin_root_changed: plugins_changed,
        })
    }

    /// Where the detection roots begin in [`Self::current_presence`].
    const fn detection_start(&self) -> usize {
        1 + self.source_roots.len() + self.plugin_roots.len() + self.activity_roots.len()
    }

    fn current_presence(&self) -> Vec<PathState> {
        std::iter::once(self.root.as_path())
            .chain(self.source_roots.iter().map(PathBuf::as_path))
            .chain(self.plugin_roots.iter().map(PathBuf::as_path))
            .chain(self.activity_roots.iter().map(|root| root.path.as_path()))
            .map(PathState::presence)
            .chain(self.detection_roots.iter().map(|root| match root.watch {
                DetectionWatch::Presence => PathState::presence(&root.path),
                DetectionWatch::Entries => PathState::entries(&root.path),
            }))
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PathState {
    Missing,
    Present,
    /// Adding, removing or renaming an entry updates a folder's modification time, one `stat`.
    Listed(Option<SystemTime>),
}

impl PathState {
    fn presence(path: &Path) -> Self {
        if path.exists() {
            Self::Present
        } else {
            Self::Missing
        }
    }

    fn entries(path: &Path) -> Self {
        std::fs::metadata(path).map_or(Self::Missing, |metadata| {
            Self::Listed(metadata.modified().ok())
        })
    }
}

/// The batch is always committed, so one vanished path cannot leave the stream stopped.
fn apply_watch_plan(
    watcher: &mut NativeWatcher,
    current: &WatchPlan,
    next: &WatchPlan,
) -> Result<(), LibraryWatchError> {
    let mut paths = watcher.paths_mut();
    for (path, _) in &current.watches {
        // A vanished or never-installed watch has nothing left to remove.
        if let Err(error) = paths.remove(path) {
            tracing::debug!(path = %path.display(), error = %error, "watch removal skipped");
        }
    }
    let mut first_error = None;
    for (path, mode) in &next.watches {
        if let Err(error) = paths.add(path, *mode) {
            first_error.get_or_insert_with(|| LibraryWatchError::Watch {
                path: path.clone(),
                source: error,
            });
        }
    }
    if let Err(error) = paths.commit() {
        first_error.get_or_insert(LibraryWatchError::Commit(error));
    }
    first_error.map_or(Ok(()), Err)
}

pub fn start_with_configuration(
    data_root: &Path,
    source_roots: &[PathBuf],
    plugin_roots: &[PathBuf],
    harness_environment: &HarnessEnvironment,
    harness_configuration: &HarnessConfiguration,
    watching: Watching,
) -> Result<LibraryWatchRuntime, LibraryWatchError> {
    start_with_sources_activity_and_detection(
        data_root,
        WatchedRoots {
            sources: source_roots,
            plugins: plugin_roots,
        },
        &activity_watch_roots_for_harnesses(
            harness_environment,
            harness_configuration.active_harnesses(harness_environment),
        ),
        &harness_detection_watch_roots(harness_environment),
        harness_environment.home_dir(),
        watching,
    )
}

#[derive(Clone, Copy, Default)]
struct WatchedRoots<'a> {
    sources: &'a [PathBuf],
    plugins: &'a [PathBuf],
}

fn start_with_sources_activity_and_detection(
    data_root: &Path,
    roots: WatchedRoots<'_>,
    activity_roots: &[ActivityWatchRoot],
    detection_roots: &[DetectionWatchRoot],
    home: Option<&Path>,
    watching: Watching,
) -> Result<LibraryWatchRuntime, LibraryWatchError> {
    let root = absolute_path(data_root)?;
    if nearest_existing_parent(&root).is_none() {
        return Err(LibraryWatchError::NoWatchableParent(root));
    }
    // notify callbacks must never block; the mailbox coalesces flags until the task runs.
    let (sender, receiver) = async_channel::bounded(1);
    let mailbox = WatchMailbox::default();
    let normalized_source_roots = normalize_source_roots(&root, roots.sources)?;
    let normalized_plugin_roots = normalize_source_roots(&root, roots.plugins)?;
    let normalized_activity_roots = normalize_activity_roots(&root, activity_roots)?;
    let normalized_detection_roots = normalize_detection_roots(&root, detection_roots)?;
    let callback_mailbox = Arc::clone(&mailbox);
    let callback_root = root.clone();
    let callback_source_roots = normalized_source_roots.clone();
    let callback_plugin_roots = normalized_plugin_roots.clone();
    let callback_activity_roots = normalized_activity_roots.clone();
    let callback_detection_roots = normalized_detection_roots.clone();
    let handler = move |result| {
        forward_watch_result_with_sources(
            &callback_root,
            WatchedRoots {
                sources: &callback_source_roots,
                plugins: &callback_plugin_roots,
            },
            &callback_activity_roots,
            &callback_detection_roots,
            &sender,
            &callback_mailbox,
            result,
        );
    };
    let watcher: NativeWatcher = match watching {
        Watching::Native => {
            Box::new(notify::recommended_watcher(handler).map_err(LibraryWatchError::Start)?)
        }
        #[cfg(test)]
        Watching::Inert => Box::new(notify::NullWatcher),
    };

    let mut runtime = LibraryWatchRuntime {
        watcher,
        watching,
        receiver,
        mailbox,
        root,
        home: home.map(Path::to_path_buf),
        source_roots: normalized_source_roots,
        plugin_roots: normalized_plugin_roots,
        activity_roots: normalized_activity_roots,
        detection_roots: normalized_detection_roots,
        plan: WatchPlan::default(),
        presence: Vec::new(),
        detection_changed: false,
    };
    runtime.rearm()?;
    Ok(runtime)
}

fn normalize_source_roots(
    root: &Path,
    source_roots: &[PathBuf],
) -> Result<Vec<PathBuf>, LibraryWatchError> {
    let mut normalized = Vec::new();
    for source_root in source_roots {
        let source_root = absolute_path(source_root)?;
        if source_root != root && !normalized.contains(&source_root) {
            normalized.push(source_root);
        }
    }
    Ok(normalized)
}

fn normalize_detection_roots(
    root: &Path,
    detection_roots: &[DetectionWatchRoot],
) -> Result<Vec<DetectionWatchRoot>, LibraryWatchError> {
    let mut normalized = Vec::new();
    for detection_root in detection_roots {
        let path = absolute_path(&detection_root.path)?;
        let detection_root = DetectionWatchRoot {
            path,
            watch: detection_root.watch,
        };
        if detection_root.path != root && !normalized.contains(&detection_root) {
            normalized.push(detection_root);
        }
    }
    Ok(normalized)
}

fn normalize_activity_roots(
    root: &Path,
    activity_roots: &[ActivityWatchRoot],
) -> Result<Vec<ActivityWatchRoot>, LibraryWatchError> {
    let mut normalized = Vec::new();
    for activity_root in activity_roots {
        let path = absolute_path(&activity_root.path)?;
        if path != root
            && !normalized
                .iter()
                .any(|existing: &ActivityWatchRoot| existing.path == path)
        {
            normalized.push(ActivityWatchRoot {
                source: activity_root.source.clone(),
                path,
            });
        }
    }
    Ok(normalized)
}

pub fn activity_watch_roots_for_harnesses(
    harness_environment: &HarnessEnvironment,
    harnesses: impl IntoIterator<Item = domain::harness::HarnessId>,
) -> Vec<ActivityWatchRoot> {
    NativeUsageEvidenceGateway::for_harnesses(harness_environment.clone(), harnesses)
        .source_catalog()
        .sources()
        .flat_map(|source| {
            source
                .watch_roots
                .iter()
                .cloned()
                .map(|path| ActivityWatchRoot {
                    source: source.key.clone(),
                    path,
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

pub fn harness_detection_watch_roots(
    harness_environment: &HarnessEnvironment,
) -> Vec<DetectionWatchRoot> {
    harness_environment.detection_watch_roots()
}

fn absolute_path(path: &Path) -> Result<PathBuf, LibraryWatchError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|current| current.join(path))
        .map_err(|source| LibraryWatchError::ResolvePath {
            path: path.to_path_buf(),
            source,
        })
}

fn nearest_existing_parent(path: &Path) -> Option<&Path> {
    let mut current = path.parent()?;
    loop {
        if current.is_dir() {
            return Some(current);
        }
        current = current.parent()?;
    }
}

fn forward_watch_result_with_sources(
    root: &Path,
    roots: WatchedRoots<'_>,
    activity_roots: &[ActivityWatchRoot],
    detection_roots: &[DetectionWatchRoot],
    sender: &Sender<()>,
    mailbox: &WatchMailbox,
    result: notify::Result<Event>,
) {
    let event = match result {
        Ok(event) => event,
        Err(error) => {
            lock_unpoisoned(&mailbox.pending).merge(WatchMessage::Error(error.to_string()));
            let _ = sender.try_send(());
            return;
        }
    };
    let trigger = WatchInvalidation::coalesce(
        watch_invalidation::for_library_root(root, &event)
            .into_iter()
            .chain(roots.sources.iter().filter_map(|source_root| {
                watch_invalidation::for_source_root(source_root, &event, || {
                    mailbox.is_still_watched(source_root)
                })
            }))
            .chain(roots.plugins.iter().filter_map(|plugin_root| {
                watch_invalidation::for_plugin_root(plugin_root, &event, || {
                    mailbox.is_still_watched(plugin_root)
                })
            }))
            .chain(activity_roots.iter().filter_map(|activity_root| {
                watch_invalidation::for_activity_root(activity_root, &event)
            }))
            .chain(detection_roots.iter().filter_map(|detection_root| {
                watch_invalidation::for_harness_configuration_root(&detection_root.path, &event)
            })),
    );
    let Some(trigger) = trigger else {
        return;
    };
    lock_unpoisoned(&mailbox.pending).merge(WatchMessage::Event(trigger));
    let _ = sender.try_send(());
}

#[cfg(test)]
#[path = "library_watch_tests.rs"]
mod tests;
