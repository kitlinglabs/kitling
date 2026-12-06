//! Process-owned Library registration and watcher lifecycle.

use super::proposals::ProposalSource;
use super::{
    HarnessAvailability, LibraryRegistrationHandle, LibrarySubscription,
    LibrarySubscriptionInterest, SupervisorHandle,
    controller::{ControllerLane, spawn_controller_task},
    subscriber_delivery::{
        deliver_query_update, invalidate_resource_mutation_queries,
        recount_attention_after_delivery,
    },
    subscriber_mailbox::SubscriberMailbox,
    watch_task::{BackgroundDrop, WatchSpec, WatchTask, spawn_watch_task},
};
use crate::{
    library_queries::{LibraryQueryKey, LibraryQueryStore},
    library_watch::{LibraryWatch, LibraryWatchError, LibraryWatcher, ManualWatcher},
    pending_changes::PendingChanges,
};
use async_channel::Receiver;
use domain::harness::HarnessId;
use engine::harness_catalog::{
    DeviceHarnessState, HarnessConfigurationReadModel, HarnessConfigurationSnapshot,
};
use engine::{
    ids::{LibraryId, LibraryLocation},
    library_runtime::SourceRefreshRequest,
    read_models::LibraryStatusReadModel,
    usage::ActivityScanRequest,
};
use futures::future::Shared;
use gpui::{App, AppContext as _, Entity, Task};
use runtime::harness_host::HarnessHost;
use runtime::library::BackendCoordinator;
use runtime::{
    errors::SupervisorError,
    host::{Host, HostDirectory, LaneDriver},
    ipc::{IpcServer, ServerConfig},
    library::LibraryRuntime,
    outcomes::{LibrarySourceUpdate, LibraryStatusUpdate},
    owner::{AlreadyOwned, OpenLibraryError, OwnedLibrary, RuntimeOwner},
    scheduling::{
        InitialObservationState, LibraryExecutionClass, LibraryScheduler, MAX_PENDING_MUTATIONS,
        SubscriberId, observation_span,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

/// One in-flight Library open, settled once the Library is registered or failed to open.
pub(super) type OpeningLibrary = Shared<Task<Result<(), SupervisorError>>>;

/// One Harness detection pass. It stats every Harness root, so it only ever runs on the
/// background executor; tests substitute a probe.
pub(super) type HarnessDetector =
    Arc<dyn Fn(&HarnessHost) -> HarnessConfigurationReadModel + Send + Sync>;

pub(super) struct LibraryRegistry {
    pub(super) next_subscriber: SubscriberId,
    pub(super) shutting_down: bool,
    pub(super) energy_constrained: bool,
    pub(super) libraries: HashMap<LibraryId, LibraryRegistration>,
    /// Where Harness folders live for detection, observation, and automatic delivery.
    pub(super) harness_host: HarnessHost,
    /// Last Harness detection result. Detection stats every Harness root, so the foreground reads
    /// this cache; it is refreshed on configuration changes and detection events, and published
    /// to windows through `harness_availability`.
    pub(super) harness_detection: HarnessDetectionCache,
    /// Runs one detection pass; only ever called on the background executor.
    pub(super) harness_detector: HarnessDetector,
    /// The detection pass in flight; replacing it cancels the older pass before it applies.
    pub(super) harness_detection_pass: Option<DetectionPass>,
    /// Orders detections by when they started: each pass and each Library open takes the next
    /// one, and an older detection never replaces a newer one in the cache.
    pub(super) detection_tickets: u64,
    pub(super) automatic_source_checks: bool,
    /// Starts each Library's filesystem watch.
    pub(super) library_watcher: Arc<dyn LibraryWatcher>,
    /// Hosts serving `kitling.cli/1` sessions, one per registered Library.
    pub(super) agent_hosts: Arc<HostDirectory>,
    /// Where the process's CLI socket listens; `None` disables it (unit tests).
    pub(super) agent_socket_path: Option<PathBuf>,
    /// The CLI socket server, started off the foreground with the first registration.
    pub(super) agent_server: AgentServer,
    /// Library folders being opened off the foreground, by canonical root: a Library's identity
    /// is only known once its owner has created or read it. Each open is one shared task the
    /// registry owns, so concurrent registrations of one folder await it instead of racing for
    /// its owner lock, and a caller dropping its registration never abandons a half-open Library.
    pub(super) opening: HashMap<PathBuf, OpeningLibrary>,
    /// The Harness read model windows observe; the supervisor publishes into it.
    pub(super) harness_availability: Option<Entity<HarnessAvailability>>,
    /// Harness folders that changed since the last launch and wait for the person's choice;
    /// automatic delivery to each harness here is held.
    pub(super) root_changes: Vec<engine::harness_catalog::TargetRootChange>,
    /// Test hook: holds background opens until the sender side is used or dropped.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) open_gate: Option<Receiver<()>>,
    /// Test hook: counts replacement watcher starts.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) watch_starts: Arc<std::sync::atomic::AtomicUsize>,
    /// Test hook: the next registration fails with this error before it opens anything.
    #[cfg(any(test, feature = "test-support"))]
    pub(super) refuse_next_registration: Option<SupervisorError>,
}

/// A Library whose identity, ownership, runtime, Harness detection, and native watches were
/// resolved off the foreground. The runtime holds the ownership lock until its last reference (a
/// CLI session's included) drops.
pub(super) struct OpenedLibrary {
    location: LibraryLocation,
    runtime: Arc<LibraryRuntime>,
    roots: WatchRoots,
    watch: Option<Box<dyn LibraryWatch>>,
    harness_read_model: HarnessConfigurationReadModel,
    /// The Harness configuration the watches and detection were derived from.
    configured: HarnessConfigurationSnapshot,
    /// When its detection started, against the registry's other detections.
    detection_ticket: u64,
    /// Harness folders that changed since the last launch, held until the person chooses.
    root_changes: Vec<engine::harness_catalog::TargetRootChange>,
}

/// An opened Library the registry would not install, and why. Stopping its native watcher
/// blocks, so its holder releases it off the foreground.
pub(super) struct RefusedOpen {
    pub(super) error: SupervisorError,
    pub(super) opened: Box<OpenedLibrary>,
}

/// Creates the Library folder and returns its canonical root, the one key every alias of the
/// folder shares. The folder has to exist first: only an existing path canonicalizes. A folder a
/// sync service mirrors is refused before anything is written there. Blocking.
pub(super) fn prepare_root(data_root: &Path) -> Result<PathBuf, SupervisorError> {
    if runtime::preferences::is_synced_folder(data_root) {
        return Err(SupervisorError::SyncedFolder(data_root.to_path_buf()));
    }
    std::fs::create_dir_all(data_root)
        .map_err(|error| SupervisorError::LibraryUnavailable(error.to_string()))?;
    Ok(canonical_root(data_root))
}

/// Takes exclusive ownership of the Library at a prepared `root`, creates or migrates it, opens
/// its runtime, detects Harnesses, and starts its native watches. Blocking; run it on the
/// background executor.
///
/// The source roots are derived here, from the detected Harnesses alone: a freshly opened
/// coordinator has not indexed its Projects yet, so their roots join once the first indexed
/// publication lands (see [`LibraryRegistry::sync_project_source_roots`]).
pub(super) fn open_library(
    root: &Path,
    harness_host: &HarnessHost,
    automatic_source_checks: bool,
    detection_ticket: u64,
    watcher: Arc<dyn LibraryWatcher>,
) -> Result<OpenedLibrary, SupervisorError> {
    // One runtime owns a Library at a time; a second app instance or a CLI holding it is a
    // clear error rather than two writers racing.
    let OwnedLibrary { location, owner } = acquire_owner(root)?;
    let configured = harness_host.snapshot();
    let harness_read_model = harness_host.read_model();
    // Read before anything runs on the Library, whose next publication records the new folders.
    let root_changes = harness_host.hold_changed_target_roots(&location.root);
    let spec = WatchSpec {
        watcher,
        root: location.root.clone(),
        roots: derive_watch_roots(
            harness_host,
            &[],
            &harness_read_model.active(),
            automatic_source_checks,
        ),
        host: harness_host.clone(),
    };
    let watch = spec
        .start()
        .map_err(|error| SupervisorError::WatchUnavailable(error.to_string()))?;
    let runtime = Arc::new(
        harness_host
            .open_library(location.clone())?
            .with_owner(owner),
    );
    Ok(OpenedLibrary {
        location,
        runtime,
        roots: spec.roots,
        watch,
        harness_read_model,
        configured,
        detection_ticket,
        root_changes,
    })
}

/// The Harnesses of this process, before a configuration is confirmed. Unit tests get a home
/// that does not exist, so no test can read or write the real user's Harness folders.
fn process_harness_host() -> HarnessHost {
    #[cfg(any(test, feature = "test-support"))]
    {
        HarnessHost::at_home("/nonexistent/kitling-unit-test-home", false, [])
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        HarnessHost::process_unconfigured()
    }
}

/// How long an open waits for this process's previous runtime of the same Library to finish.
const OWNER_RELEASE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// Takes the Library's ownership lock and opens it. A runtime this process just unregistered keeps
/// the lock until its lane tasks and CLI sessions let go of it, so a prompt re-registration waits
/// briefly for that instead of failing.
fn acquire_owner(root: &Path) -> Result<OwnedLibrary, SupervisorError> {
    let deadline = std::time::Instant::now() + OWNER_RELEASE_WAIT;
    loop {
        match RuntimeOwner::open(root) {
            Ok(owned) => return Ok(owned),
            Err(OpenLibraryError::Owned(AlreadyOwned::Held { .. }))
                if std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(OpenLibraryError::Owned(error)) => {
                return Err(SupervisorError::LibraryInUse(error.to_string()));
            }
            Err(error) if error.is_from_newer_kitling() => {
                return Err(SupervisorError::NewerLibrary(error.to_string()));
            }
            Err(OpenLibraryError::Library(error)) => {
                return Err(SupervisorError::LibraryUnavailable(error.to_string()));
            }
        }
    }
}

/// How long quit waits for in-flight CLI requests before closing their sessions.
const AGENT_SERVER_DRAIN: std::time::Duration = std::time::Duration::from_millis(500);

/// What quit must still await after [`LibraryRegistry::take_shutdown_tasks`].
#[derive(Default)]
pub(super) struct ShutdownWork {
    /// Library opens in flight; each settles once its Library is released.
    pub(super) opening: Vec<OpeningLibrary>,
    pub(super) tasks: Vec<Task<()>>,
    /// Closes when the CLI socket server finished draining its sessions.
    pub(super) agent_server_drained: Option<Receiver<()>>,
}

/// The process's CLI socket server. Binding it creates and probes its private directory and
/// socket, so it starts on the background executor.
#[derive(Default)]
pub(super) enum AgentServer {
    /// Not started yet: the next registration starts it.
    #[default]
    Stopped,
    /// Binding on the background executor.
    Starting,
    Running(IpcServer),
    /// Its start failed with this reason: the next registration tries again.
    Failed(String),
}

/// Drains `server` on a thread of its own; the returned receiver closes when it is done.
fn drain_off_thread(server: IpcServer) -> Receiver<()> {
    let (done, drained) = async_channel::bounded::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("kitling-ipc-drain".to_owned())
        .spawn(move || {
            server.shutdown(AGENT_SERVER_DRAIN);
            drop(done);
        });
    if let Err(error) = spawned {
        tracing::warn!(%error, "could not drain the kitling CLI socket off the main thread");
    }
    drained
}

impl Default for LibraryRegistry {
    fn default() -> Self {
        Self {
            next_subscriber: 0,
            shutting_down: false,
            energy_constrained: false,
            libraries: HashMap::new(),
            harness_host: process_harness_host(),
            harness_detection: HarnessDetectionCache::default(),
            harness_detector: Arc::new(HarnessHost::read_model),
            harness_detection_pass: None,
            detection_tickets: 0,
            automatic_source_checks: true,
            library_watcher: Arc::new(ManualWatcher),
            agent_hosts: Arc::new(HostDirectory::default()),
            agent_socket_path: None,
            agent_server: AgentServer::Stopped,
            opening: HashMap::new(),
            harness_availability: None,
            root_changes: Vec::new(),
            #[cfg(any(test, feature = "test-support"))]
            open_gate: None,
            #[cfg(any(test, feature = "test-support"))]
            watch_starts: Arc::default(),
            #[cfg(any(test, feature = "test-support"))]
            refuse_next_registration: None,
        }
    }
}

impl LibraryRegistry {
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn open_gate(&self) -> Option<Receiver<()>> {
        self.open_gate.clone()
    }

    #[cfg(not(any(test, feature = "test-support")))]
    #[allow(clippy::unused_self)]
    pub(super) const fn open_gate(&self) -> Option<Receiver<()>> {
        None
    }

    const fn next_subscriber_id(&mut self) -> SubscriberId {
        self.next_subscriber = self.next_subscriber.wrapping_add(1);
        self.next_subscriber
    }

    /// Subscribes to the Library registered at the canonical `root`; `None` when there is none.
    pub(super) fn subscribe_if_registered(
        &mut self,
        handle: SupervisorHandle,
        root: &Path,
        interest: LibrarySubscriptionInterest,
    ) -> Option<Result<LibrarySubscription, SupervisorError>> {
        if self.shutting_down {
            return Some(Err(SupervisorError::ShuttingDown));
        }
        let library = self
            .libraries
            .iter()
            .find(|(_, registration)| registration.root == root)
            .map(|(library, _)| library.clone())?;
        Some(self.subscribe_existing(handle, &library, interest))
    }

    /// Adds a subscriber to a registration. The watched source roots belong to the registration,
    /// derived from its own Projects, so a new subscriber never changes them.
    fn subscribe_existing(
        &mut self,
        handle: SupervisorHandle,
        library: &LibraryId,
        interest: LibrarySubscriptionInterest,
    ) -> Result<LibrarySubscription, SupervisorError> {
        let subscriber = self.next_subscriber_id();
        let Some(existing) = self.libraries.get_mut(library) else {
            return Err(SupervisorError::RegistrationLost);
        };
        let read_model =
            if existing.scheduler.initial_observation_state() == InitialObservationState::Pending {
                None
            } else if let Some(cached) = existing
                .queries
                .snapshot::<LibraryStatusReadModel>(&LibraryQueryKey::Status)
                .data
                .filter(|_| {
                    !existing
                        .queries
                        .needs_revalidation(&LibraryQueryKey::Status)
                })
            {
                // The status every subscriber already shares; nothing to copy or publish.
                Some(cached)
            } else {
                let read_model = existing.coordinator().read_model().ok().map(Arc::new);
                if let Some(read_model) = &read_model {
                    existing.queries.publish_status(Arc::clone(read_model));
                }
                read_model
            };
        let source_update = existing.last_source_update.clone();
        let usage_history_read = existing.usage_history_read;
        let usage_history_reading = existing.usage_history_reading.clone();
        let (mailbox, subscription) =
            library_subscription(handle, library.clone(), subscriber, interest);
        if let Some(read_model) = read_model {
            mailbox.post_status(Arc::new(LibraryStatusUpdate::Updated(read_model)));
        }
        if let Some(source_update) = source_update {
            mailbox.post_source(source_update);
        }
        if usage_history_read {
            mailbox.post_usage_history_read();
        } else if !usage_history_reading.is_empty() {
            mailbox.post_usage_history_reading(usage_history_reading);
        }
        existing.subscribers.insert(subscriber, mailbox);
        existing.use_state = RegistrationUse::Serving;
        Ok(subscription)
    }

    /// Installs a Library opened off the foreground by [`open_library`]. Registrations are
    /// process-owned, so it starts without subscribers; each caller then subscribes to it. A
    /// folder whose identity is already registered holds a copy of that Library: subscribing would
    /// show the original's data under this folder's path, so it is refused and closed.
    pub(super) fn register_opened(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        opened: OpenedLibrary,
    ) -> Result<(), RefusedOpen> {
        if self.shutting_down {
            return Err(RefusedOpen {
                error: SupervisorError::ShuttingDown,
                opened: Box::new(opened),
            });
        }
        if let Some(original) = self.libraries.get(&opened.location.id) {
            return Err(RefusedOpen {
                error: SupervisorError::CopiedLibrary {
                    copy: opened.location.root.clone(),
                    original: original.root.clone(),
                },
                opened: Box::new(opened),
            });
        }
        let OpenedLibrary {
            location,
            runtime,
            roots,
            watch,
            harness_read_model,
            configured,
            detection_ticket,
            root_changes,
        } = opened;
        let placeholder_served = self
            .harness_detection
            .install(harness_read_model, detection_ticket);
        for change in root_changes {
            if !self.root_changes.contains(&change) {
                self.root_changes.push(change);
            }
        }
        let data_root = location.root;
        let library = &location.id;
        // CLI and agent requests execute on this runtime through the same write FIFO and
        // publication path as the windows' own work.
        let state = Rc::downgrade(&handle.state);
        let (proposals, observers) =
            ProposalSource::new(cx, state.clone(), library.clone(), Arc::clone(&runtime));
        let preferences = crate::host::Host::get(cx).preferences;
        let eval_preferences = Arc::clone(&preferences);
        let setup_preferences = Arc::clone(&preferences);
        let mut host = Host::new(Arc::clone(&runtime), LaneDriver::External)
            .with_policy(move || preferences.load_agent_write_policy())
            .with_eval_settings(move || eval_preferences.load_agent_eval_settings())
            .with_eval_setup(move || setup_preferences.load_eval_setup())
            .with_draft_observer(observers.drafts)
            .with_agent_change_observer(observers.agent_changes);
        if let Some(git) = crate::supervisor::sources::GitService::get(cx) {
            host = host.with_git_sources(git);
        }
        self.agent_hosts.insert(Arc::new(host));
        self.ensure_agent_server(state.clone(), cx);
        let mut lane_tasks = spawn_lane_tasks(cx, &state, library, &runtime);
        // The daily update check never runs at open: it waits before its first pass.
        lane_tasks.push(super::sources::spawn_update_checks(
            cx,
            state.clone(),
            library.clone(),
            Arc::clone(&runtime),
            data_root.clone(),
        ));
        // Runs once the registration below is in place, through the same write lane.
        lane_tasks.push(super::kitling_skill::bring_up_to_date(
            handle.clone(),
            library.clone(),
            Arc::clone(&runtime),
            cx,
        ));
        let scheduler = runtime.scheduler().clone();
        let watch_task = watch.map_or_else(WatchTask::idle, |watch| {
            spawn_watch_task(cx, watch, state, library.clone(), scheduler.clone())
        });

        self.libraries.insert(
            library.clone(),
            LibraryRegistration {
                root: data_root,
                runtime: Arc::clone(&runtime),
                queries: LibraryQueryStore::default(),
                changes: PendingChanges::new(MAX_PENDING_MUTATIONS),
                subscribers: HashMap::new(),
                source_checks_enabled: !roots.sources.is_empty(),
                roots,
                last_source_update: None,
                usage_history_read: false,
                usage_history_reading: Vec::new(),
                scheduler,
                proposals: Some(proposals),
                watch_task,
                watch_restart: WatchRestart::default(),
                lane_tasks,
                use_state: RegistrationUse::Serving,
            },
        );
        self.request_initial_indexed_reconcile(library);
        if placeholder_served {
            // Windows rendered, and source roots were derived, before any detection existed.
            let active = self.harness_read_model().active();
            self.refresh_harness_source_roots(handle, cx, &active, true);
        } else if configured != self.harness_host.snapshot() {
            // The configuration changed while the Library opened; watch what it now selects.
            self.restart_watcher(handle, cx, library, None);
        }
        Ok(())
    }

    /// The roots `registration` should watch: its registered Projects' and the active Harnesses'
    /// discovery roots (none when automatic source checks are off) and plugin records.
    fn registration_watch_roots(
        &self,
        registration: &LibraryRegistration,
        active_harnesses: &[HarnessId],
    ) -> WatchRoots {
        derive_watch_roots(
            &self.harness_host,
            &registered_projects(registration),
            active_harnesses,
            self.automatic_source_checks,
        )
    }

    /// Records a registration's watch roots and, when they changed (or `force_rearm`), replaces
    /// its watcher off the foreground. Source roots that were not watched before are rescanned
    /// once the replacement is installed, since changes under them were never observed; new
    /// plugin roots ask for a plugin observation instead.
    pub(super) fn update_library_sources(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        library: &LibraryId,
        roots: WatchRoots,
        force_rearm: bool,
    ) {
        let Some(registration) = self.libraries.get_mut(library) else {
            return;
        };
        registration.source_checks_enabled = !roots.sources.is_empty();
        if registration.roots == roots && !force_rearm && !registration.watch_restart.failed() {
            return;
        }
        let added = roots
            .sources
            .iter()
            .filter(|root| !registration.roots.sources.contains(root))
            .cloned()
            .collect::<Vec<_>>();
        let plugins_added = roots
            .plugins
            .iter()
            .any(|root| !registration.roots.plugins.contains(root));
        registration.roots = roots;
        self.restart_watcher(handle, cx, library, None);
        if let Some(registration) = self.libraries.get_mut(library) {
            registration.watch_restart.owe(added, plugins_added);
        }
    }

    /// Re-derives `library`'s source roots from its registered Projects and replaces its watcher
    /// when they changed. The lane tasks call this after publishing work that may have changed
    /// the Project catalog, so the roots follow the Library itself rather than any window's view
    /// of it.
    pub(super) fn sync_project_source_roots(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        library: &LibraryId,
    ) {
        if self.shutting_down {
            return;
        }
        let active = self.harness_read_model().active();
        let Some(registration) = self.libraries.get(library) else {
            return;
        };
        let roots = self.registration_watch_roots(registration, &active);
        self.update_library_sources(handle, cx, library, roots, false);
    }

    /// Starts a replacement watcher for `library` on the background executor and installs it on
    /// the foreground. Starting one stats every root and restarts the native stream, so it never
    /// runs here. A newer restart cancels one still starting; the running watcher stays in place
    /// until its replacement exists. `catch_up` requests an automatic catch-up once installed,
    /// because events are lost while native watches are replaced.
    pub(super) fn restart_watcher(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        library: &LibraryId,
        catch_up: Option<&'static str>,
    ) {
        let host = self.harness_host.clone();
        #[cfg(any(test, feature = "test-support"))]
        let starts = Arc::clone(&self.watch_starts);
        let Some(registration) = self.libraries.get_mut(library) else {
            return;
        };
        let spec = WatchSpec {
            watcher: Arc::clone(&self.library_watcher),
            root: registration.root.clone(),
            roots: registration.roots.clone(),
            host,
        };
        let state = Rc::downgrade(&handle.state);
        let library = library.clone();
        // A replacement still starting is cancelled; its follow-up work carries over.
        let mut work = std::mem::take(&mut registration.watch_restart).into_work();
        work.catch_up = catch_up.or(work.catch_up);
        let task = cx.spawn(async move |cx| {
            #[cfg(any(test, feature = "test-support"))]
            starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let started = cx.background_spawn(async move { spec.start() }).await;
            cx.update(|cx| {
                if let Some(state) = state.upgrade() {
                    let weak = Rc::downgrade(&state);
                    state
                        .borrow_mut()
                        .install_watcher(weak, cx, &library, started);
                }
            });
        });
        registration.watch_restart = WatchRestart::Starting { _task: task, work };
    }

    fn install_watcher(
        &mut self,
        state: std::rc::Weak<RefCell<Self>>,
        cx: &App,
        library: &LibraryId,
        started: Result<Option<Box<dyn LibraryWatch>>, LibraryWatchError>,
    ) {
        let Some(registration) = self.libraries.get_mut(library) else {
            if let Ok(Some(runtime)) = started {
                // The Library retired while the watcher started; stopping it blocks.
                drop(BackgroundDrop::new(
                    cx.background_executor().clone(),
                    runtime,
                ));
            }
            return;
        };
        let ReplacementWork {
            catch_up,
            rescan_roots,
            observe_plugins,
        } = std::mem::take(&mut registration.watch_restart).into_work();
        match started {
            Ok(Some(runtime)) => {
                registration.watch_task.replace_with(
                    cx,
                    spawn_watch_task(
                        cx,
                        runtime,
                        state,
                        library.clone(),
                        registration.scheduler.clone(),
                    ),
                );
            }
            // Watched manually: no loop runs, and batches arrive from the test or runner.
            Ok(None) => registration.watch_task.replace_with(cx, WatchTask::idle()),
            Err(error) => {
                tracing::warn!(
                    %library,
                    error = %error,
                    "could not restart filesystem watching; the previous watcher stays active"
                );
                registration.watch_restart = WatchRestart::Failed;
            }
        }
        if observe_plugins && !registration.scheduler.enqueue_plugin_observation() {
            tracing::warn!(%library, "newly watched plugin records were not observed");
        }
        if let Some(trigger) = catch_up {
            // The catch-up scans every source root, newly watched ones included.
            self.request_automatic_catchup(library, trigger);
        } else if !rescan_roots.is_empty()
            && !registration.scheduler.enqueue_automatic_observation(
                false,
                Some(SourceRefreshRequest::dirty_roots(rescan_roots)),
                None,
            )
        {
            tracing::warn!(%library, "newly watched source roots were not rescanned");
        }
    }

    /// Re-derives every registration's source roots from `active_harnesses`. A watcher restarts
    /// when its roots changed, or always with `force_rearm` (the active Harnesses changed, or a
    /// setting their watching depends on did).
    pub(super) fn refresh_harness_source_roots(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        active_harnesses: &[HarnessId],
        force_rearm: bool,
    ) {
        let roots = self
            .libraries
            .iter()
            .map(|(library, registration)| {
                (
                    library.clone(),
                    self.registration_watch_roots(registration, active_harnesses),
                )
            })
            .collect::<Vec<_>>();
        for (library, roots) in roots {
            self.update_library_sources(handle, cx, &library, roots, force_rearm);
        }
    }

    /// The cached Harness detection. Before the first detection pass lands this is a
    /// placeholder in which nothing is detected: detection stats every Harness root, so it never
    /// runs here. Installing the first pass re-derives what the placeholder was used for.
    pub(super) fn harness_read_model(&mut self) -> HarnessConfigurationReadModel {
        if !matches!(self.harness_detection, HarnessDetectionCache::Detected(..)) {
            self.harness_detection = HarnessDetectionCache::PlaceholderServed;
        }
        self.current_harness_read_model()
    }

    /// The cached detection, or the undetected placeholder before the first pass lands, without
    /// recording that a caller derived anything from the placeholder.
    pub(super) fn current_harness_read_model(&self) -> HarnessConfigurationReadModel {
        if let HarnessDetectionCache::Detected(read_model, _) = &self.harness_detection {
            return read_model.clone();
        }
        let mut placeholder = HarnessConfigurationReadModel {
            confirmed: false,
            harnesses: runtime::harness_catalog::harnesses()
                .into_iter()
                .map(|harness| DeviceHarnessState {
                    harness,
                    detected: false,
                    enabled: false,
                    active: false,
                    folder: None,
                    folder_from_env: None,
                })
                .collect(),
        };
        reconfigure(&mut placeholder, &self.harness_host.snapshot());
        placeholder
    }

    /// Detects Harnesses on the background executor and applies the result on the foreground.
    /// `reconfigured_from` carries the active Harnesses before a configuration change, whose
    /// follow-up work (reconciliation and re-armed watchers) waits for this detection so it
    /// always sees the new configuration.
    pub(super) fn detect_harnesses(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        reconfigured_from: Option<Vec<HarnessId>>,
    ) {
        if self.shutting_down {
            return;
        }
        // A pass this one replaces never lands, so its follow-up work moves here. Its baseline
        // is the older one: what was active before either change.
        let reconfigured_from = self
            .harness_detection_pass
            .take()
            .and_then(|pass| pass.reconfigured_from)
            .or(reconfigured_from);
        let detector = Arc::clone(&self.harness_detector);
        let host = self.harness_host.clone();
        let state = Rc::downgrade(&handle.state);
        let ticket = self.next_detection_ticket();
        let task = cx.spawn(async move |cx| {
            // A configuration change re-applied the cached detection at once; show it now.
            cx.update(|cx| {
                if let Some(state) = state.upgrade() {
                    SupervisorHandle { state }.publish_harness_availability(cx);
                }
            });
            let read_model = cx.background_spawn(async move { detector(&host) }).await;
            cx.update(|cx| {
                if let Some(state) = state.upgrade() {
                    let handle = SupervisorHandle { state };
                    handle
                        .state
                        .borrow_mut()
                        .apply_harness_detection(&handle, cx, read_model, ticket);
                    handle.publish_harness_availability(cx);
                }
            });
        });
        self.harness_detection_pass = Some(DetectionPass {
            _task: task,
            reconfigured_from,
        });
    }

    /// The next detection's place in start order.
    pub(super) const fn next_detection_ticket(&mut self) -> u64 {
        self.detection_tickets = self.detection_tickets.wrapping_add(1);
        self.detection_tickets
    }

    /// Installs a detection pass, re-deriving watched source roots and reconciling what a
    /// configuration change newly activated.
    fn apply_harness_detection(
        &mut self,
        handle: &SupervisorHandle,
        cx: &App,
        read_model: HarnessConfigurationReadModel,
        ticket: u64,
    ) {
        let reconfigured_from = self
            .harness_detection_pass
            .take()
            .and_then(|pass| pass.reconfigured_from);
        let placeholder_served = self.harness_detection.install(read_model, ticket);
        // A detection that started later may have landed first and refused this one; the
        // follow-up work reads whichever is installed.
        let current_active = self.current_harness_read_model().active();
        let Some(previous_active) = reconfigured_from else {
            if placeholder_served {
                self.refresh_harness_source_roots(handle, cx, &current_active, true);
            }
            return;
        };
        let newly_active = runtime::reconciliation_request::newly_active_harnesses(
            &previous_active,
            &current_active,
        );
        let readers =
            runtime::reconciliation_request::readers_to_recheck(&previous_active, &current_active);
        for registration in self.libraries.values() {
            if newly_active.is_empty() || !self.automatic_source_checks {
                let _ = registration.scheduler.enqueue_reconcile(true, false);
            } else {
                let _ = registration
                    .scheduler
                    .enqueue_reconcile_with_sources(true, SourceRefreshRequest::full_scan());
            }
            let _ = registration
                .scheduler
                .enqueue_activity(ActivityScanRequest::full_scan());
            for harness in newly_active.iter().chain(&readers).copied() {
                let _ = registration
                    .scheduler
                    .enqueue_harness_reconciliation(harness);
            }
        }
        // A pass that changed nothing active (a rescan after dropped FSEvents) keeps every
        // watcher whose roots are unchanged: a rearm restarts the native stream and loses events.
        let active_changed = current_active != previous_active;
        self.refresh_harness_source_roots(handle, cx, &current_active, active_changed);
    }

    /// Starts the process's CLI socket server once, off the foreground; a failure only disables
    /// CLI hosting until the next registration tries again.
    fn ensure_agent_server(&mut self, state: std::rc::Weak<RefCell<Self>>, cx: &App) {
        if !matches!(
            self.agent_server,
            AgentServer::Stopped | AgentServer::Failed(_)
        ) {
            return;
        }
        let Some(socket_path) = self.agent_socket_path.clone() else {
            return;
        };
        let handler: Arc<dyn runtime::ipc::Handler> = self.agent_hosts.clone();
        self.agent_server = AgentServer::Starting;
        cx.spawn(async move |cx| {
            let started = cx
                .background_spawn(async move {
                    IpcServer::start(ServerConfig::new(socket_path), handler)
                })
                .await;
            let registry = state.upgrade();
            let mut registry = registry.as_ref().map(|state| state.borrow_mut());
            match (started, registry.as_deref_mut()) {
                (Ok(server), Some(registry)) if !registry.shutting_down => {
                    registry.agent_server = AgentServer::Running(server);
                }
                // Quit began, or the supervisor is gone, while it bound: stop it at once.
                (Ok(server), _) => drop(drain_off_thread(server)),
                (Err(error), registry) => {
                    tracing::warn!(%error, "the kitling CLI socket is unavailable");
                    if let Some(registry) = registry {
                        registry.agent_server = AgentServer::Failed(error.to_string());
                    }
                }
            }
        })
        .detach();
    }

    /// A window lets go of `library`, dropping its own `subscriber`. The registration retires
    /// now when nobody else subscribes, or else once its last subscriber leaves: re-picking the
    /// open folder, or another window or the menu bar on the same Library, keeps it serving.
    pub(super) fn unregister_library(&mut self, library: &LibraryId, subscriber: SubscriberId) {
        let Some(registration) = self.libraries.get_mut(library) else {
            return;
        };
        remove_library_subscriber(registration, subscriber);
        if registration.subscribers.is_empty() {
            self.retire(library);
        } else {
            registration.use_state = RegistrationUse::Retiring;
        }
    }

    pub(super) fn unsubscribe(&mut self, library: &LibraryId, subscriber: SubscriberId) {
        let Some(registration) = self.libraries.get_mut(library) else {
            return;
        };
        remove_library_subscriber(registration, subscriber);
        if registration.use_state == RegistrationUse::Retiring
            && registration.subscribers.is_empty()
        {
            self.retire(library);
        }
    }

    /// Stops serving `library` with the same teardown as quit ([`Host::close`]): active
    /// operations are asked to cancel and nothing more is admitted. Its runtime keeps the owner
    /// lock until its lane tasks and CLI sessions let go.
    ///
    /// The lane and watch tasks drain rather than being cancelled, as at quit: the closed
    /// scheduler ends them, and the watch loop drops its native watcher off the foreground.
    fn retire(&mut self, library: &LibraryId) {
        let Some(mut registration) = self.libraries.remove(library) else {
            return;
        };
        // Its changes in flight end with it; a late answer finds no registration.
        registration.changes.abandon_all();
        self.agent_hosts.remove(library);
        // Registrations without a host (unit tests) close their scheduler here; closing twice
        // is harmless.
        registration.scheduler.close();
        for task in registration.into_tasks() {
            task.detach();
        }
    }

    /// Stops every registration and the CLI socket server for quit.
    ///
    /// Active operations are cancelled and the schedulers closed first, so CLI requests waiting
    /// on a lane are answered with a cancellation before the server drains its sessions. The
    /// drain waits for those sessions, so it runs on its own thread: the returned receiver
    /// closes when it finishes, and the caller awaits it instead of blocking the main thread.
    pub(super) fn take_shutdown_tasks(&mut self) -> ShutdownWork {
        if self.shutting_down {
            return ShutdownWork::default();
        }
        self.shutting_down = true;
        // Detection only reads; a pass in flight is cancelled rather than awaited.
        self.harness_detection_pass = None;
        let opening = std::mem::take(&mut self.opening).into_values().collect();
        let registrations = std::mem::take(&mut self.libraries);
        // Lane tasks and the watch task each hold a scheduler clone, so dropping the
        // registration never closes their wake channels: each host's teardown closes them.
        for library in registrations.keys() {
            self.agent_hosts.remove(library);
        }
        // A server still binding is stopped by its start task once it sees `shutting_down`.
        let agent_server_drained = match std::mem::take(&mut self.agent_server) {
            AgentServer::Running(server) => Some(drain_off_thread(server)),
            AgentServer::Stopped | AgentServer::Starting | AgentServer::Failed(_) => None,
        };
        ShutdownWork {
            opening,
            tasks: registrations
                .into_values()
                .flat_map(LibraryRegistration::into_tasks)
                .collect(),
            agent_server_drained,
        }
    }

    /// Replaces every watcher after system wake, then catches up on events lost meanwhile.
    pub(super) fn rearm_all(&mut self, handle: &SupervisorHandle, cx: &App) {
        if self.shutting_down {
            return;
        }
        let libraries = self.libraries.keys().cloned().collect::<Vec<_>>();
        for library in libraries {
            self.restart_watcher(handle, cx, &library, Some("wake"));
        }
    }

    pub(super) fn set_energy_constrained(&mut self, constrained: bool) {
        let changed = self.energy_constrained != constrained;
        self.energy_constrained = constrained;
        if changed {
            tracing::debug!(constrained, "automatic work energy policy changed");
        }
        for registration in self.libraries.values() {
            registration.scheduler.set_automatic_paused(constrained);
        }
        if !changed {
            return;
        }
        let libraries = self.libraries.keys().cloned().collect::<Vec<_>>();
        for library in libraries {
            if constrained {
                // Paused, no delivery runs: a copy a status left out for one counts now.
                recount_attention_after_delivery(self, &library);
            } else {
                self.request_automatic_catchup(&library, "energy_recovery");
            }
        }
    }

    fn request_initial_indexed_reconcile(&self, library: &LibraryId) -> bool {
        let _span = observation_span("startup", Some(library)).entered();
        self.libraries
            .get(library)
            .is_some_and(|registration| registration.scheduler.enqueue_reconcile(true, false))
    }

    pub(super) fn request_initial_background_work(&self, library: &LibraryId) -> bool {
        let Some(registration) = self.libraries.get(library) else {
            return false;
        };
        let activity = registration.scheduler.admit_initial_background_work();
        let reconciliation = registration.scheduler.enqueue_all_harness_reconciliation();
        activity && reconciliation
    }

    fn request_automatic_catchup(&mut self, library: &LibraryId, trigger: &'static str) -> bool {
        let _span = observation_span(trigger, Some(library)).entered();
        tracing::debug!(trigger, "automatic catchup requested");
        self.invalidate_resource_queries(library, false);
        self.libraries.get(library).is_some_and(|registration| {
            registration.scheduler.enqueue_automatic_observation(
                true,
                registration
                    .source_checks_enabled
                    .then(SourceRefreshRequest::full_scan),
                Some(ActivityScanRequest::full_scan()),
            )
        })
    }

    pub(super) fn request_source_refresh(&mut self, library: &LibraryId) -> bool {
        let _span = observation_span("source_check", Some(library)).entered();
        self.invalidate_resource_queries(library, true);
        let Some(registration) = self.libraries.get(library) else {
            return false;
        };
        let reconcile_queued = registration
            .scheduler
            .enqueue_reconcile_with_sources(true, SourceRefreshRequest::full_scan());
        let activity_queued = registration
            .scheduler
            .enqueue_activity(ActivityScanRequest::full_scan());
        reconcile_queued && activity_queued
    }

    pub(super) fn invalidate_resource_queries(&mut self, library: &LibraryId, explicit: bool) {
        let keys = self
            .libraries
            .get_mut(library)
            .map_or_default(invalidate_resource_mutation_queries);
        for key in keys {
            if explicit
                && let LibraryQueryKey::ResourceDetail(id) = &key
                && let Some(registration) = self.libraries.get(library)
                && self.energy_constrained
                && !registration.changes.is_writing(id)
                && registration.shows_resource(id)
                && registration.queries.needs_revalidation(&key)
            {
                let _ = registration.scheduler.enqueue_resource(id.clone());
            }
            deliver_query_update(self, library, &key);
        }
    }
}

/// Re-applies `configuration` to a detection result without detecting again.
pub(super) fn reconfigure(
    read_model: &mut HarnessConfigurationReadModel,
    configuration: &HarnessConfigurationSnapshot,
) {
    read_model.confirmed = configuration.confirmed;
    for state in &mut read_model.harnesses {
        state.enabled = configuration.is_enabled_for_detection(state.harness, state.detected);
        state.active = state.detected && state.enabled;
    }
}

/// The process's last Harness detection.
#[derive(Default)]
pub(super) enum HarnessDetectionCache {
    /// Nothing detected yet.
    #[default]
    Empty,
    /// Nothing detected yet, and a caller read the undetected placeholder: the first detection
    /// must re-derive the source roots that used it.
    PlaceholderServed,
    /// The newest detection to land, with the ticket it started with.
    Detected(HarnessConfigurationReadModel, u64),
}

impl HarnessDetectionCache {
    /// Installs a detection that started with `ticket`, unless a detection that started later
    /// already landed; `true` when it replaces a served placeholder.
    pub(super) fn install(
        &mut self,
        read_model: HarnessConfigurationReadModel,
        ticket: u64,
    ) -> bool {
        if matches!(self, Self::Detected(_, newest) if *newest > ticket) {
            return false;
        }
        matches!(
            std::mem::replace(self, Self::Detected(read_model, ticket)),
            Self::PlaceholderServed
        )
    }
}

/// A Harness detection pass in flight.
pub(super) struct DetectionPass {
    /// Dropping it cancels the pass before it applies.
    _task: Task<()>,
    /// The Harnesses active before the configuration change this pass follows, if any.
    reconfigured_from: Option<Vec<HarnessId>>,
}

/// Harness selections read from a detection result.
pub(super) trait HarnessStates {
    /// Detected Harnesses that are also enabled.
    fn active(&self) -> Vec<HarnessId>;
}

impl HarnessStates for HarnessConfigurationReadModel {
    fn active(&self) -> Vec<HarnessId> {
        self.harnesses
            .iter()
            .filter(|state| state.active)
            .map(|state| state.harness)
            .collect()
    }
}

/// Spawns one controller task per execution class over the registration's runtime.
fn spawn_lane_tasks(
    cx: &App,
    state: &std::rc::Weak<RefCell<LibraryRegistry>>,
    library: &LibraryId,
    runtime: &Arc<LibraryRuntime>,
) -> Vec<Task<()>> {
    [
        LibraryExecutionClass::InteractiveRead,
        LibraryExecutionClass::SerializedWrite,
        LibraryExecutionClass::Maintenance,
    ]
    .into_iter()
    .map(|execution_class| {
        spawn_controller_task(
            cx,
            ControllerLane {
                state: state.clone(),
                library: library.clone(),
                runtime: Arc::clone(runtime),
                execution_class,
            },
        )
    })
    .collect()
}

/// The registered Projects, each with whether the user trusts it.
pub(super) fn registered_projects(
    registration: &LibraryRegistration,
) -> Vec<(domain::library::Project, bool)> {
    registration
        .coordinator()
        .with_read_model(|read_model| {
            read_model
                .projects
                .iter()
                .map(|project| {
                    (
                        domain::library::Project {
                            id: project.id.clone(),
                            name: project.name.clone(),
                            path: project.path.clone(),
                            resource_ids: Vec::new(),
                        },
                        project.trusted,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) struct LibraryRegistration {
    /// Where this library lives on disk; the registration is keyed by its stable identity.
    pub(super) root: PathBuf,
    /// The Library's runtime: its coordinator, scheduler and every one-off read go through it.
    pub(super) runtime: Arc<LibraryRuntime>,
    pub(super) queries: LibraryQueryStore,
    /// The changes to Resources windows asked for, from the click until every read shows them;
    /// shared by every window on the Library.
    pub(super) changes: PendingChanges,
    pub(super) subscribers: HashMap<SubscriberId, SubscriberMailbox>,
    pub(super) source_checks_enabled: bool,
    /// The normalized native source roots the watcher observes.
    pub(super) roots: WatchRoots,
    pub(super) last_source_update: Option<LibrarySourceUpdate>,
    /// Whether an activity pass has finished with nothing left to read, so a window that
    /// subscribes later is told at once.
    pub(super) usage_history_read: bool,
    /// The harnesses the latest pass still had to read, until the history is read.
    pub(super) usage_history_reading: Vec<domain::harness::HarnessId>,
    pub(super) scheduler: LibraryScheduler,
    /// Agent proposal reads and watchers; unit-test registrations built without the CLI host
    /// hold none.
    pub(super) proposals: Option<ProposalSource>,
    pub(super) watch_task: WatchTask,
    pub(super) watch_restart: WatchRestart,
    /// One controller task per execution class.
    pub(super) lane_tasks: Vec<Task<()>>,
    pub(super) use_state: RegistrationUse,
}

/// Whether a registration still serves its Library after a window let go of it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum RegistrationUse {
    #[default]
    Serving,
    /// A window unregistered it while others still subscribed. It retires when the last one
    /// leaves; a new subscriber keeps it serving.
    Retiring,
}

/// Replacing a registration's native watcher with one for its current roots.
#[derive(Default)]
pub(super) enum WatchRestart {
    /// The running watcher observes the registration's roots.
    #[default]
    Installed,
    /// A replacement is starting off the foreground; the running watcher stays until it exists.
    Starting {
        /// Dropping the task cancels the install.
        _task: Task<()>,
        work: ReplacementWork,
    },
    /// The last replacement failed to start, so the running watcher still observes older
    /// roots; the next sync starts it again even though the roots did not change.
    Failed,
}

impl WatchRestart {
    const fn failed(&self) -> bool {
        matches!(self, Self::Failed)
    }

    /// Adds work for the replacement starting now to do once it is installed.
    fn owe(&mut self, rescan_roots: Vec<PathBuf>, observe_plugins: bool) {
        if let Self::Starting { work, .. } = self {
            work.rescan_roots.extend(rescan_roots);
            work.observe_plugins |= observe_plugins;
        }
    }

    /// The follow-up work a replacement still owes.
    fn into_work(self) -> ReplacementWork {
        match self {
            Self::Starting { work, .. } => work,
            Self::Installed | Self::Failed => ReplacementWork::default(),
        }
    }
}

/// Work that waits for a replacement watcher, so nothing changed meanwhile goes unobserved.
#[derive(Default)]
pub(super) struct ReplacementWork {
    /// The automatic catch-up to request once the replacement is installed.
    catch_up: Option<&'static str>,
    /// Source roots the replacement newly watches; rescanned once it is installed.
    rescan_roots: Vec<PathBuf>,
    /// Whether the replacement newly watches a plugin record, so the plugin observation runs
    /// once it is installed.
    observe_plugins: bool,
}

impl LibraryRegistration {
    fn into_tasks(self) -> Vec<Task<()>> {
        let mut tasks = self.lane_tasks;
        tasks.extend(self.watch_task.into_tasks());
        tasks
    }
}

impl LibraryRegistration {
    /// The registered Library's coordinator.
    pub(super) fn coordinator(&self) -> &Arc<BackendCoordinator> {
        self.runtime.coordinator()
    }

    /// Whether a subscribed window currently shows the detail of `resource_id`.
    pub(super) fn shows_resource(&self, resource_id: &domain::identifiers::ResourceId) -> bool {
        self.subscribers
            .values()
            .any(|mailbox| mailbox.shown_resource.as_ref() == Some(resource_id))
    }
}

pub(super) fn remove_library_subscriber(
    registration: &mut LibraryRegistration,
    subscriber: SubscriberId,
) {
    registration.subscribers.remove(&subscriber);
    registration
        .scheduler
        .remove_content_reads_for_subscriber(subscriber);
}

pub(super) fn library_subscription(
    handle: SupervisorHandle,
    library: LibraryId,
    subscriber: SubscriberId,
    interest: LibrarySubscriptionInterest,
) -> (SubscriberMailbox, LibrarySubscription) {
    let (mailbox, receiver) = SubscriberMailbox::new(interest);
    let registration = LibraryRegistrationHandle {
        handle: handle.clone(),
        library: library.clone(),
        subscriber,
        stopped: Rc::new(Cell::new(false)),
    };
    (
        mailbox,
        LibrarySubscription {
            handle,
            library,
            subscriber,
            registration,
            mailbox: receiver,
            #[cfg(any(test, feature = "test-support"))]
            deletion_plan_requests: Cell::new(0),
            #[cfg(any(test, feature = "test-support"))]
            head_requests: Cell::new(0),
        },
    )
}

/// What one Library watches besides itself: native source roots and harness plugin records.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct WatchRoots {
    /// Native discovery roots; a change scans sources. None when automatic checks are off.
    pub(super) sources: Vec<PathBuf>,
    /// Plugin records, settings files, and plugin caches; a change asks only for a plugin
    /// observation. Watched whether or not automatic checks are on, since delivery to a harness
    /// that loads plugins depends on them.
    pub(super) plugins: Vec<PathBuf>,
}

/// The roots to watch for `projects` (each with whether the user trusts it) and the active
/// Harnesses: discovery roots, none when automatic source checks are off, and plugin records,
/// with only trusted Projects' settings files (an untrusted Project's settings are never read).
/// Only computes paths; it never touches the filesystem.
pub(super) fn derive_watch_roots(
    host: &HarnessHost,
    projects: &[(domain::library::Project, bool)],
    active_harnesses: &[HarnessId],
    automatic_source_checks: bool,
) -> WatchRoots {
    let all = projects
        .iter()
        .map(|(project, _)| project.clone())
        .collect::<Vec<_>>();
    let trusted = projects
        .iter()
        .filter(|(_, trusted)| *trusted)
        .map(|(project, _)| project.clone())
        .collect::<Vec<_>>();
    let sources = if automatic_source_checks {
        normalized_roots(&host.discovery_watch_roots(&all, active_harnesses.iter().copied()))
    } else {
        Vec::new()
    };
    WatchRoots {
        sources,
        plugins: normalized_roots(&host.plugin_watch_roots(active_harnesses, &trusted)),
    }
}

pub(super) fn normalized_roots(source_roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = source_roots.to_vec();
    roots.sort();
    roots.dedup();
    roots
}

/// Absolute, canonical form of a library directory, used only to open it.
pub(super) fn canonical_root(data_root: &Path) -> PathBuf {
    let absolute = if data_root.is_absolute() {
        data_root.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(
            |_| data_root.to_path_buf(),
            |current| current.join(data_root),
        )
    };
    std::fs::canonicalize(&absolute).unwrap_or(absolute)
}
