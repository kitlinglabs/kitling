//! The process-owned `ApplicationSupervisor`: Library registrations and their query stores,
//! filesystem watchers, Harness detection, the CLI socket host, and the lane tasks that run each
//! Library's work.
//!
//! The supervisor owns indexed Library work, Prompt/Context commands, the serialized mutation
//! lane, and the `LibraryWatchRuntime`; windows receive bounded updates or typed one-shot results.
//! Closing a window therefore does not stop admitted work or discard the latest compact model.
//!
//! This module keeps the public update and handle types. Behaviour lives in child modules:
//! `handle` (process lifecycle and Harness configuration), `library_requests` (Library-scoped
//! admission), `library_handles` (window-facing handles), `registry` (registrations),
//! `watch_task` (filesystem observation), `subscriber_delivery` (fan-out to subscribers),
//! `subscriber_mailbox` (each subscriber's coalescing mailbox), `proposals` (agent proposal
//! reads and wake-ups), and `controller` (GPUI lane drivers and publication). Scheduling and
//! execution live in the GPUI-free `runtime` crate.

use engine::harness_catalog::HarnessConfigurationReadModel;
use engine::ids::LibraryId;
use gpui::{App, AppContext as _, Entity, Global, Subscription};
use registry::{HarnessStates as _, LibraryRegistry};
use runtime::harness_host::HarnessHost;
use runtime::scheduling::SubscriberId;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use subscriber_mailbox::SubscriberMailboxReceiver;

pub mod approval_links;
mod controller;
pub mod evals;
mod handle;
mod installs;
mod kitling_skill;
mod library_handles;
mod library_requests;
mod numbered_copies;
#[cfg(test)]
mod pending_change_tests;
#[cfg(test)]
mod plugin_name_tests;
mod project_suggestions;
mod project_trust;
pub mod proposals;
mod publications;
mod registry;
pub mod sources;
mod subscriber_delivery;
pub mod subscriber_mailbox;
#[cfg(test)]
mod tests;
mod usage_overview;
mod watch_task;

const LATEST_CHANNEL_CAPACITY: usize = 1;

/// Why a supervisor request on a Library failed.
///
/// Covers reads, source checks and writes outside the mutation lane. Each displays as the plain
/// sentence presentation shows; [`Self::Command`] keeps the failure's class, so a caller can
/// tell a busy Library from a broken one.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SupervisorRequestError {
    /// No registration serves the Library.
    #[error("the Library is not open")]
    NotOpen,
    /// The Library closed while the request ran.
    #[error("the Library closed")]
    Closed,
    /// The Library ran the command and it failed.
    #[error(transparent)]
    Command(#[from] runtime::errors::CommandFailure),
    /// The Library answered with a result for another kind of command; names what was asked.
    #[error("the Library answered {0} with another result")]
    Mismatched(&'static str),
    /// Any other failure, already in words.
    #[error("{0}")]
    Failed(String),
}

impl SupervisorRequestError {
    /// A request on a Library no registration serves, answered at once.
    fn not_open<T>() -> gpui::Task<Result<T, Self>> {
        gpui::Task::ready(Err(Self::NotOpen))
    }
}

/// Runs once at quit, after the supervisor and the preference writer have drained, off the
/// foreground. The composition root installs the log flush here, so shutdown is logged to the
/// end.
pub struct AfterShutdown(Option<Box<dyn FnOnce() + Send>>);

impl Global for AfterShutdown {}

impl AfterShutdown {
    /// Installs `release` as the process's last shutdown step.
    pub fn install(cx: &mut App, release: impl FnOnce() + Send + 'static) {
        cx.set_global(Self(Some(Box::new(release))));
    }
}

/// App-global process supervisor. Install it once before opening the first window.
pub struct ApplicationSupervisor {
    handle: SupervisorHandle,
    harness_availability: Entity<HarnessAvailability>,
    quit_subscription: Option<Subscription>,
}

/// The Harness read model windows render.
///
/// The supervisor replaces it whenever a configuration
/// change or a detection pass changes what is detected, enabled, or active, and notifies only
/// then, so views observe it instead of re-reading the registry.
pub struct HarnessAvailability {
    read_model: HarnessConfigurationReadModel,
    /// A detection pass has landed. Before it nothing reads as detected, which says nothing
    /// about this Mac yet.
    detection_landed: bool,
    /// Harness folders that changed since the last launch; Kitling delivers nothing to each
    /// until the person chooses ([`SupervisorHandle::use_new_harness_folder`] or
    /// [`SupervisorHandle::keep_previous_harness_folder`]).
    root_changes: Vec<engine::harness_catalog::TargetRootChange>,
    /// Configured Claude Code plugin name (`None` for the default `kitling`).
    plugin_name: Option<String>,
}

impl HarnessAvailability {
    #[must_use]
    pub const fn read_model(&self) -> &HarnessConfigurationReadModel {
        &self.read_model
    }

    /// Whether a detection pass has landed, so the read model says what is on this Mac.
    #[must_use]
    pub const fn detection_landed(&self) -> bool {
        self.detection_landed
    }

    /// Harness folders that changed since the last launch and wait for a choice.
    #[must_use]
    pub fn root_changes(&self) -> &[engine::harness_catalog::TargetRootChange] {
        &self.root_changes
    }

    /// Configured Claude Code plugin name (`None` for the default `kitling`).
    #[must_use]
    pub fn plugin_name(&self) -> Option<&str> {
        self.plugin_name.as_deref()
    }

    /// Detection has landed and no AI harness gets the Library: none is both detected and
    /// turned on.
    #[must_use]
    pub fn none_active(&self) -> bool {
        self.detection_landed && self.read_model.harnesses.iter().all(|state| !state.active)
    }
}

/// The `kitling` command's socket as this process serves it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CliSocketStatus {
    Running,
    /// Binding now.
    Starting,
    /// Starts when the first Library opens.
    NotStarted,
    /// This process serves no socket (no socket path, or a sandboxed verify run).
    Disabled,
    /// Binding failed for this reason; the next Library opened tries again.
    Failed(String),
}

/// Which delivery kinds a subscriber reads: status only, or every kind a window needs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LibrarySubscriptionInterest {
    window: bool,
}

impl LibrarySubscriptionInterest {
    pub const STATUS: Self = Self { window: false };
    pub const WINDOW: Self = Self { window: true };
}

impl Global for ApplicationSupervisor {}

impl ApplicationSupervisor {
    /// Installs the supervisor over `harness_host` (this process's Harnesses, with the
    /// enablement loaded at startup) and the source-check preference. Later changes arrive
    /// through `SupervisorHandle`.
    pub fn install(cx: &mut App, harness_host: HarnessHost, automatic_source_checks: bool) {
        if cx.has_global::<Self>() {
            return;
        }
        Self::install_registry(
            cx,
            LibraryRegistry {
                harness_host,
                automatic_source_checks,
                library_watcher: crate::host::Host::get(cx).library_watcher,
                #[cfg(not(any(test, feature = "test-support")))]
                agent_socket_path: runtime::ipc::default_socket_path(),
                ..LibraryRegistry::default()
            },
        );
    }

    /// Installs a supervisor for `kitling-desktop verify` and the scenario tests: Harness folders
    /// are looked for only under `home` (the sandbox's), no Harness receives deliveries, no CLI
    /// socket is served, automatic source checks are off, and no native watch loop runs, so no
    /// watcher thread can wake the deterministic scheduler. Changes nothing when a supervisor is
    /// already installed.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_sandboxed(cx: &mut App, home: &std::path::Path) {
        if cx.has_global::<Self>() {
            return;
        }
        // The registry's default watcher watches manually: no native watch loop runs.
        Self::install_registry(
            cx,
            LibraryRegistry {
                harness_host: HarnessHost::at_home(home, true, []),
                automatic_source_checks: false,
                agent_socket_path: None,
                ..LibraryRegistry::default()
            },
        );
    }

    /// [`Self::install_sandboxed`], but with `enabled` Harnesses turned on and each Library's
    /// native watch loop running through `watcher`: for a timing run on a copy of a person's
    /// Library (`cargo xtask verify --library-copy`), which measures the app as it runs, with
    /// the person's Harnesses and the watcher. Every Harness folder is still looked for under
    /// `home` only, and `watcher` must refuse any root outside the sandbox. Changes nothing when
    /// a supervisor is already installed.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_sandboxed_watching(
        cx: &mut App,
        home: &std::path::Path,
        enabled: impl IntoIterator<Item = domain::harness::HarnessId>,
        watcher: std::sync::Arc<dyn crate::library_watch::LibraryWatcher>,
    ) {
        if cx.has_global::<Self>() {
            return;
        }
        Self::install_registry(
            cx,
            LibraryRegistry {
                harness_host: HarnessHost::at_home(home, true, enabled),
                automatic_source_checks: false,
                agent_socket_path: None,
                library_watcher: watcher,
                ..LibraryRegistry::default()
            },
        );
    }

    fn install_registry(cx: &mut App, mut registry: LibraryRegistry) {
        let read_model = registry.current_harness_read_model();
        let plugin_name = registry.harness_host.plugin_name();
        let harness_availability = cx.new(|_| HarnessAvailability {
            read_model,
            detection_landed: false,
            root_changes: Vec::new(),
            plugin_name,
        });
        registry.harness_availability = Some(harness_availability.clone());
        let supervisor = Self {
            handle: SupervisorHandle {
                state: Rc::new(RefCell::new(registry)),
            },
            harness_availability,
            quit_subscription: None,
        };
        let handle = supervisor.handle.clone();
        cx.set_global(supervisor);
        // Prime the Harness detection cache off the foreground; windows observe its publication.
        handle
            .state
            .borrow_mut()
            .detect_harnesses(&handle, cx, None);

        // Keep this subscription in the global so the callback remains active for the entire
        // process lifetime. Quit first stops admission and requests cancellation, then awaits the
        // owned GPUI tasks within GPUI's bounded shutdown window.
        let quit_subscription = cx.on_app_quit(move |cx| {
            let after_shutdown = if cx.has_global::<AfterShutdown>() {
                cx.global_mut::<AfterShutdown>().0.take()
            } else {
                None
            };
            let preferences = crate::preference_writer::shutdown_completion(cx);
            let executor = cx.background_executor().clone();
            let handle = handle.clone();
            async move {
                handle.shutdown_and_drain().await;
                if let Some(preferences) = preferences {
                    let _ = preferences.recv().await;
                }
                if let Some(after_shutdown) = after_shutdown {
                    executor.spawn(async move { after_shutdown() }).await;
                }
            }
        });
        cx.global_mut::<Self>().quit_subscription = Some(quit_subscription);
    }

    #[must_use]
    pub fn handle(&self) -> SupervisorHandle {
        self.handle.clone()
    }

    /// The Harness read model windows observe.
    #[must_use]
    pub const fn harness_availability(&self) -> &Entity<HarnessAvailability> {
        &self.harness_availability
    }

    /// The Harnesses active in the read model windows observe: detected and enabled.
    #[must_use]
    pub fn active_harnesses(&self, cx: &App) -> Vec<domain::harness::HarnessId> {
        self.harness_availability.read(cx).read_model().active()
    }

    /// Whether this process serves the `kitling` command's socket, and why not when it doesn't.
    #[must_use]
    pub fn cli_socket_status(&self) -> CliSocketStatus {
        let registry = self.handle.state.borrow();
        match &registry.agent_server {
            registry::AgentServer::Running(_) => CliSocketStatus::Running,
            registry::AgentServer::Starting => CliSocketStatus::Starting,
            registry::AgentServer::Failed(reason) => CliSocketStatus::Failed(reason.clone()),
            registry::AgentServer::Stopped if registry.agent_socket_path.is_none() => {
                CliSocketStatus::Disabled
            }
            registry::AgentServer::Stopped => CliSocketStatus::NotStarted,
        }
    }

    /// Installs a supervisor that delivers into no Harness, so no test can write the real
    /// user's Harness folders. Unless the test installed a [`crate::host::Host`],
    /// its Library watches are manual (no `FSEvents` stream, whose registration a parallel test
    /// run queues on): tests deliver watcher batches themselves through
    /// [`SupervisorHandle::deliver_watch_batch_for_test`], and `infrastructure::library_watch`'s
    /// tests cover the native watcher.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_for_test(cx: &mut App) {
        Self::install(
            cx,
            HarnessHost::at_home("/nonexistent/kitling-unit-test-home", true, []),
            true,
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
impl SupervisorHandle {
    /// Delivers `messages` to `library` as one native watcher batch.
    pub fn deliver_watch_batch_for_test(
        &self,
        library: &LibraryId,
        messages: &[crate::library_watch::WatchMessage],
    ) {
        watch_task::admit_test_batch(&mut self.state.borrow_mut(), library, messages);
    }

    /// Replaces the Harness detector, so a test controls what the next detection pass finds.
    pub fn set_harness_detector_for_test(
        &self,
        detector: impl Fn(&HarnessHost) -> engine::harness_catalog::HarnessConfigurationReadModel
        + Send
        + Sync
        + 'static,
    ) {
        self.state.borrow_mut().harness_detector = std::sync::Arc::new(detector);
    }
}

#[derive(Clone)]
pub struct SupervisorHandle {
    state: Rc<RefCell<LibraryRegistry>>,
}

#[derive(Clone)]
pub struct LibraryRequestHandle {
    handle: SupervisorHandle,
    library: LibraryId,
    subscriber: SubscriberId,
}

/// A bounded process-supervisor subscription consumed by a window-owned UI task.
#[derive(Clone)]
pub struct LibraryRegistrationHandle {
    handle: SupervisorHandle,
    library: LibraryId,
    /// The subscription this handle came with; unregistering drops it.
    subscriber: SubscriberId,
    stopped: Rc<Cell<bool>>,
}

pub struct LibrarySubscription {
    handle: SupervisorHandle,
    library: LibraryId,
    subscriber: SubscriberId,
    registration: LibraryRegistrationHandle,
    mailbox: SubscriberMailboxReceiver,
    /// Deletion plan requests this subscription sent (tests count them).
    #[cfg(any(test, feature = "test-support"))]
    deletion_plan_requests: Cell<usize>,
    /// Heads requests this subscription sent (tests count them).
    #[cfg(any(test, feature = "test-support"))]
    head_requests: Cell<usize>,
}
