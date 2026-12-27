//! The Harnesses of this process, as one handle the desktop's application layer holds: where
//! their folders are (the environment) and which ones the user enabled (the configuration).
//!
//! The application never names the `harnesses` adapter's types. It holds a [`HarnessHost`] and
//! asks it what it needs: the read model, the active Harnesses, the roots to watch, or a Library
//! runtime opened over it. Clones share the configuration, so a change through one
//! reaches every Library opened from another.

use std::path::{Path, PathBuf};

use domain::harness::HarnessId;
use domain::library::Project;
use engine::harness_catalog::{HarnessConfigurationReadModel, HarnessConfigurationSnapshot};
use engine::ids::LibraryLocation;
use harnesses::configuration::HarnessConfiguration;
use harnesses::inventory::HarnessEnvironment;

use crate::errors::SupervisorError;
use crate::library::LibraryRuntime;

/// Whether `harness`'s headless spec supports the eval helper (drafting / grading).
#[must_use]
pub fn supports_eval_helper(harness: HarnessId) -> bool {
    harnesses::spec::spec(harness)
        .headless
        .as_ref()
        .is_some_and(harnesses::spec::HeadlessSpec::supports_helper)
}

#[derive(Clone, Debug)]
pub struct HarnessHost {
    configuration: HarnessConfiguration,
    environment: HarnessEnvironment,
}

impl HarnessHost {
    #[must_use]
    pub const fn new(configuration: HarnessConfiguration, environment: HarnessEnvironment) -> Self {
        Self {
            configuration,
            environment,
        }
    }

    #[must_use]
    pub fn process(configuration: HarnessConfiguration) -> Self {
        Self::new(
            configuration,
            crate::preferences::process_harness_environment(),
        )
    }

    #[must_use]
    pub fn process_unconfigured() -> Self {
        Self::process(HarnessConfiguration::default())
    }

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

    #[must_use]
    pub const fn configuration(&self) -> &HarnessConfiguration {
        &self.configuration
    }

    #[must_use]
    pub const fn environment(&self) -> &HarnessEnvironment {
        &self.environment
    }

    #[must_use]
    pub fn snapshot(&self) -> HarnessConfigurationSnapshot {
        self.configuration.snapshot()
    }

    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        self.configuration.is_confirmed()
    }

    pub fn replace(&self, confirmed: bool, enabled: impl IntoIterator<Item = HarnessId>) {
        self.configuration.replace(confirmed, enabled);
    }

    #[must_use]
    pub fn read_model(&self) -> HarnessConfigurationReadModel {
        self.configuration.read_model(&self.environment)
    }

    #[must_use]
    pub fn active_harnesses(&self) -> Vec<HarnessId> {
        self.configuration.active_harnesses(&self.environment)
    }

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

    #[must_use]
    pub fn plugin_watch_roots(&self, active: &[HarnessId], projects: &[Project]) -> Vec<PathBuf> {
        harnesses::plugins::plugin_watch_roots(&self.environment, active, projects)
    }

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

    /// The Projects the Library at `library_root` holds and whether each is trusted, before any
    /// lane opens it; none for a Library with no current database yet.
    #[must_use]
    pub fn stored_projects(library_root: &Path) -> Vec<(Project, bool)> {
        storage::library_store::LibraryStore::open_projection(library_root)
            .and_then(|store| {
                let trusted = store.trusted_project_ids()?;
                Ok(store
                    .projects()?
                    .into_iter()
                    .map(|project| {
                        let trusted = trusted.contains(&project.id);
                        (project, trusted)
                    })
                    .collect())
            })
            .unwrap_or_default()
    }

    pub fn release_delivery(&self, harness: HarnessId) {
        self.configuration.release_delivery(harness);
    }
}
