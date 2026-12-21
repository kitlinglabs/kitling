//! The process-owned `ApplicationSupervisor` of Library registrations, watchers, Harness
//! detection, and the CLI socket host.
//!
//! Windows only subscribe, so closing one never stops admitted work or discards the latest model.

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
mod old_folders;
#[cfg(test)]
mod pending_change_tests;
mod plugin_duplicate_cleanup;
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

/// For requests outside the mutation lane. [`Self::Command`] keeps the failure's class, so a
/// caller can tell a busy Library from a broken one.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SupervisorRequestError {
    #[error("the Library is not open")]
    NotOpen,
    #[error("the Library closed")]
    Closed,
    #[error(transparent)]
    Command(#[from] runtime::errors::CommandFailure),
    #[error("the Library answered {0} with another result")]
    Mismatched(&'static str),
    #[error("{0}")]
    Failed(String),
}

impl SupervisorRequestError {
    fn not_open<T>() -> gpui::Task<Result<T, Self>> {
        gpui::Task::ready(Err(Self::NotOpen))
    }
}

pub struct ApplicationSupervisor {
    handle: SupervisorHandle,
    harness_availability: Entity<HarnessAvailability>,
    quit_subscription: Option<Subscription>,
}

/// Notifies only when it changes, so views observe it instead of re-reading the registry.
pub struct HarnessAvailability {
    read_model: HarnessConfigurationReadModel,
    detection_landed: bool,
    root_changes: Vec<engine::harness_catalog::TargetRootChange>,
    plugin_name: String,
}

impl HarnessAvailability {
    #[must_use]
    pub const fn read_model(&self) -> &HarnessConfigurationReadModel {
        &self.read_model
    }

    #[must_use]
    pub const fn detection_landed(&self) -> bool {
        self.detection_landed
    }

    #[must_use]
    pub fn root_changes(&self) -> &[engine::harness_catalog::TargetRootChange] {
        &self.root_changes
    }

    #[must_use]
    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    #[must_use]
    pub fn none_active(&self) -> bool {
        self.detection_landed && self.read_model.harnesses.iter().all(|state| !state.active)
    }

    /// Nothing is missing until the first detection pass lands: the placeholder detects nothing.
    #[must_use]
    pub const fn is_missing(&self, state: &engine::harness_catalog::DeviceHarnessState) -> bool {
        self.detection_landed && state.enabled && !state.detected
    }

    pub fn missing(&self) -> impl Iterator<Item = domain::harness::HarnessId> + '_ {
        self.read_model
            .harnesses
            .iter()
            .filter(|state| self.is_missing(state))
            .map(|state| state.harness)
    }

    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn for_test(read_model: HarnessConfigurationReadModel, detection: Detection) -> Self {
        Self {
            read_model,
            detection_landed: matches!(detection, Detection::Landed),
            root_changes: Vec::new(),
            plugin_name: engine::plugin_name::DEFAULT_PREFIX.to_owned(),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Detection {
    Pending,
    Landed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CliSocketStatus {
    Running,
    Starting,
    NotStarted,
    Disabled,
    Failed(String),
}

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
    pub fn install(cx: &mut App, harness_host: HarnessHost, automatic_source_checks: bool) {
        Self::install_registry(cx, |cx| LibraryRegistry {
            harness_host,
            automatic_source_checks,
            library_watcher: crate::host::Host::get(cx).library_watcher,
            #[cfg(not(any(test, feature = "test-support")))]
            agent_socket_path: runtime::ipc::default_socket_path(),
            ..LibraryRegistry::default()
        });
    }

    /// Harness folders are looked for only under `home`, no Harness receives deliveries, no CLI
    /// socket is served, and no native watch loop runs to wake the deterministic scheduler.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_sandboxed(cx: &mut App, home: &std::path::Path) {
        Self::install_registry(cx, |_| LibraryRegistry {
            harness_host: HarnessHost::at_home(home, true, []),
            automatic_source_checks: false,
            agent_socket_path: None,
            ..LibraryRegistry::default()
        });
    }

    /// [`Self::install_sandboxed`] with `enabled` Harnesses and a native watch loop, for timing
    /// runs (`cargo xtask verify --library-copy`). `watcher` must refuse any root outside the
    /// sandbox.
    #[cfg(any(test, feature = "test-support"))]
    pub fn install_sandboxed_watching(
        cx: &mut App,
        home: &std::path::Path,
        enabled: impl IntoIterator<Item = domain::harness::HarnessId>,
        watcher: std::sync::Arc<dyn crate::library_watch::LibraryWatcher>,
    ) {
        Self::install_registry(cx, |_| LibraryRegistry {
            harness_host: HarnessHost::at_home(home, true, enabled),
            automatic_source_checks: false,
            agent_socket_path: None,
            library_watcher: watcher,
            ..LibraryRegistry::default()
        });
    }

    fn install_registry(cx: &mut App, build: impl FnOnce(&App) -> LibraryRegistry) {
        if cx.has_global::<Self>() {
            return;
        }
        let mut registry = build(cx);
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
        handle
            .state
            .borrow_mut()
            .detect_harnesses(&handle, cx, None);

        let quit_subscription = cx.on_app_quit(move |cx| {
            let token = crate::shutdown::track(cx);
            let work = handle.begin_shutdown(cx.background_executor());
            async move {
                let _token = token;
                work.drain().await;
            }
        });
        cx.global_mut::<Self>().quit_subscription = Some(quit_subscription);
    }

    #[must_use]
    pub fn handle(&self) -> SupervisorHandle {
        self.handle.clone()
    }

    #[must_use]
    pub const fn harness_availability(&self) -> &Entity<HarnessAvailability> {
        &self.harness_availability
    }

    #[must_use]
    pub fn active_harnesses(&self, cx: &App) -> Vec<domain::harness::HarnessId> {
        self.harness_availability.read(cx).read_model().active()
    }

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

    /// Delivers into no Harness, so no test can write the real user's Harness folders. Without
    /// a test [`crate::host::Host`], watches are manual: an `FSEvents` registration queues behind
    /// parallel test runs.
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
    pub fn deliver_watch_batch_for_test(
        &self,
        library: &LibraryId,
        messages: &[crate::library_watch::WatchMessage],
    ) {
        watch_task::admit_test_batch(&mut self.state.borrow_mut(), library, messages);
    }

    pub fn set_harness_detector_for_test(
        &self,
        detector: impl Fn(&HarnessHost) -> engine::harness_catalog::HarnessConfigurationReadModel
        + Send
        + Sync
        + 'static,
    ) {
        self.state.borrow_mut().harness_detector = std::sync::Arc::new(detector);
    }

    pub fn detect_harnesses_for_test(&self, cx: &mut App) {
        let mut registry = self.state.borrow_mut();
        let previous_active = registry.harness_read_model().active();
        registry.detect_harnesses(self, cx, Some(previous_active));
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

#[derive(Clone)]
pub struct LibraryRegistrationHandle {
    handle: SupervisorHandle,
    library: LibraryId,
    subscriber: SubscriberId,
    stopped: Rc<Cell<bool>>,
}

pub struct LibrarySubscription {
    handle: SupervisorHandle,
    library: LibraryId,
    subscriber: SubscriberId,
    registration: LibraryRegistrationHandle,
    mailbox: SubscriberMailboxReceiver,
    #[cfg(any(test, feature = "test-support"))]
    deletion_plan_requests: Cell<usize>,
    #[cfg(any(test, feature = "test-support"))]
    head_requests: Cell<usize>,
}
