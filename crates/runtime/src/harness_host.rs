//! The Harnesses of this process, as one handle the desktop's application layer holds: where
//! their folders are (the environment) and which ones the user enabled (the configuration).
//!
//! The application never names the `harnesses` adapter's types. It holds a [`HarnessHost`] and
//! asks it what it needs: the read model, the active Harnesses, the roots to watch, or a Library
//! runtime opened over it. Clones share the configuration and the plugin name, so a change
//! through one reaches every Library opened from another.

use std::path::{Path, PathBuf};

use domain::harness::HarnessId;
use domain::library::Project;
use engine::harness_catalog::{HarnessConfigurationReadModel, HarnessConfigurationSnapshot};
use engine::ids::LibraryLocation;
use harnesses::configuration::HarnessConfiguration;
use harnesses::inventory::HarnessEnvironment;

use crate::errors::SupervisorError;
use crate::library::LibraryRuntime;

/// The Harness environment and configuration of this process.
#[derive(Clone, Debug)]
pub struct HarnessHost {
    configuration: HarnessConfiguration,
    environment: HarnessEnvironment,
}

impl HarnessHost {
    /// The given configuration and environment.
    #[must_use]
    pub const fn new(configuration: HarnessConfiguration, environment: HarnessEnvironment) -> Self {
        Self {
            configuration,
            environment,
        }
    }

    /// This process's Harness folders (with the plugin name the user chose), with `configuration`.
    ///
    /// # Panics
    ///
    /// Panics in `runtime`'s unit tests, like
    /// [`crate::preferences::process_harness_environment`].
    #[must_use]
    pub fn process(configuration: HarnessConfiguration) -> Self {
        Self::new(
            configuration,
            crate::preferences::process_harness_environment(),
        )
    }

    /// This process's Harness folders, before any configuration was confirmed.
    ///
    /// # Panics
    ///
    /// As [`Self::process`].
    #[must_use]
    pub fn process_unconfigured() -> Self {
        Self::process(HarnessConfiguration::default())
    }

    /// Harness folders under `home` only (the verify sandbox, tests), with `confirmed` and the
    /// `enabled` built-in Harnesses.
    #[must_use]
    pub fn at_home(
        home: impl Into<PathBuf>,
        confirmed: bool,
        enabled: impl IntoIterator<Item = HarnessId>,
    ) -> Self {
        Self::new(
            HarnessConfiguration::new(confirmed, enabled),
            HarnessEnvironment::for_home(home),
        )
    }

    /// The configuration, for an adapter that takes it.
    #[must_use]
    pub const fn configuration(&self) -> &HarnessConfiguration {
        &self.configuration
    }

    /// The environment, for an adapter that takes it.
    #[must_use]
    pub const fn environment(&self) -> &HarnessEnvironment {
        &self.environment
    }

    /// The confirmed choice and enabled Harnesses now.
    #[must_use]
    pub fn snapshot(&self) -> HarnessConfigurationSnapshot {
        self.configuration.snapshot()
    }

    /// Whether the user confirmed which Harnesses are enabled.
    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        self.configuration.is_confirmed()
    }

    /// Replaces the confirmed choice and the enabled built-in Harnesses.
    pub fn replace(&self, confirmed: bool, enabled: impl IntoIterator<Item = HarnessId>) {
        self.configuration.replace(confirmed, enabled);
    }

    /// Which Harnesses are detected, enabled, and active. Stats every Harness root, so run it
    /// off the foreground.
    #[must_use]
    pub fn read_model(&self) -> HarnessConfigurationReadModel {
        self.configuration.read_model(&self.environment)
    }

    /// The Harnesses that are detected and enabled. Stats Harness roots.
    #[must_use]
    pub fn active_harnesses(&self) -> Vec<HarnessId> {
        self.configuration.active_harnesses(&self.environment)
    }

    /// The name of Kitling's own plugin, when the user chose one.
    #[must_use]
    pub fn plugin_name(&self) -> Option<String> {
        self.environment.plugin_name()
    }

    /// Renames Kitling's own plugin for every Library opened from this host or a clone.
    pub fn rename_plugin(&self, name: Option<String>) {
        self.environment.rename_plugin(name);
    }

    /// The home folder Harness folders are found under.
    #[must_use]
    pub fn home_dir(&self) -> Option<&Path> {
        self.environment.home_dir()
    }

    /// The repositories agents ran in recently that are neither `projects` nor `dismissed`
    /// (see [`crate::project_suggestions`]). Reads session history, so run it off the
    /// foreground.
    #[must_use]
    pub fn project_suggestions(
        &self,
        projects: &[PathBuf],
        dismissed: &[PathBuf],
        now: std::time::SystemTime,
    ) -> Vec<crate::project_suggestions::ProjectSuggestion> {
        crate::project_suggestions::project_suggestions(&self.environment, projects, dismissed, now)
    }

    /// The discovery roots of `harnesses` for `projects`. Only computes paths.
    #[must_use]
    pub fn discovery_watch_roots(
        &self,
        projects: &[Project],
        harnesses: impl IntoIterator<Item = HarnessId>,
    ) -> Vec<PathBuf> {
        harnesses::discovery::discovery_watch_roots_for_harnesses(
            &self.environment,
            projects,
            harnesses,
        )
    }

    /// The plugin records and settings of the `active` Harnesses, with `projects`' settings
    /// files. Only computes paths.
    #[must_use]
    pub fn plugin_watch_roots(&self, active: &[HarnessId], projects: &[Project]) -> Vec<PathBuf> {
        harnesses::plugins::plugin_watch_roots(&self.environment, active, projects)
    }

    /// Opens the Library at `location` over these Harnesses.
    ///
    /// # Errors
    ///
    /// As [`LibraryRuntime::open`].
    pub fn open_library(
        &self,
        location: LibraryLocation,
    ) -> Result<LibraryRuntime, SupervisorError> {
        LibraryRuntime::open(
            location,
            self.configuration.clone(),
            self.environment.clone(),
        )
    }

    /// The harnesses whose folder differs from the one the Library at `library_root` delivered
    /// into at its last publication; none for a Library with no database yet. Each is held, so
    /// nothing is delivered there before the person chooses a folder.
    #[must_use]
    pub fn hold_changed_target_roots(
        &self,
        library_root: &Path,
    ) -> Vec<engine::harness_catalog::TargetRootChange> {
        let stored = storage::library_store::LibraryStore::open_projection(library_root)
            .and_then(|store| store.targets());
        let Ok(stored) = stored else {
            return Vec::new();
        };
        let changes = harnesses::inventory::changed_user_target_roots(&stored, &self.environment);
        for change in &changes {
            self.configuration.hold_delivery(change.harness);
        }
        changes
    }

    /// Lets automatic delivery reach `harness` again after its folder changed.
    pub fn release_delivery(&self, harness: HarnessId) {
        self.configuration.release_delivery(harness);
    }
}
