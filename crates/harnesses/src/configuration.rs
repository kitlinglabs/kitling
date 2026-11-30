use crate::inventory::{HarnessEnvironment, supported_harnesses};
use domain::harness::HarnessId;
use engine::harness_catalog::{
    DeviceHarnessState, HarnessConfigurationReadModel, HarnessConfigurationSnapshot,
    enabled_for_detection, harnesses_from_mask, harnesses_to_mask,
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU16, Ordering},
};

#[derive(Clone, Debug)]
pub struct HarnessConfiguration {
    state: Arc<HarnessConfigurationState>,
}

#[derive(Debug)]
struct HarnessConfigurationState {
    confirmed: AtomicBool,
    enabled_mask: AtomicU16,
    /// Harnesses whose folder changed since the last launch: no automatic delivery reaches
    /// them until the person chooses the folder (docs/native-release-test-plan.md, E1).
    held_mask: AtomicU16,
}

impl Default for HarnessConfiguration {
    fn default() -> Self {
        Self::new(false, std::iter::empty())
    }
}

impl HarnessConfiguration {
    #[must_use]
    pub fn new(confirmed: bool, enabled_harnesses: impl IntoIterator<Item = HarnessId>) -> Self {
        Self {
            state: Arc::new(HarnessConfigurationState {
                confirmed: AtomicBool::new(confirmed),
                enabled_mask: AtomicU16::new(harnesses_to_mask(enabled_harnesses)),
                held_mask: AtomicU16::new(0),
            }),
        }
    }

    #[must_use]
    pub fn all_enabled() -> Self {
        Self::new(true, HarnessId::BUILT_IN)
    }

    #[must_use]
    pub fn snapshot(&self) -> HarnessConfigurationSnapshot {
        let enabled_mask = self.state.enabled_mask.load(Ordering::Acquire);
        HarnessConfigurationSnapshot {
            confirmed: self.state.confirmed.load(Ordering::Acquire),
            enabled_harnesses: harnesses_from_mask(enabled_mask),
        }
    }

    #[must_use]
    pub fn read_model(&self, environment: &HarnessEnvironment) -> HarnessConfigurationReadModel {
        let confirmed = self.is_confirmed();
        let harnesses = supported_harnesses()
            .into_iter()
            .map(|harness| {
                let detected = environment.user_configuration_exists(harness);
                let enabled = self.is_enabled_for_detection(harness, detected);
                DeviceHarnessState {
                    harness,
                    detected,
                    enabled,
                    active: detected && enabled,
                    folder: environment
                        .configuration_root(harness)
                        .map(|folder| environment.spelled_from_home(folder)),
                    folder_from_env: environment
                        .configuration_root_variable(harness)
                        .map(str::to_owned),
                }
            })
            .collect();
        HarnessConfigurationReadModel {
            confirmed,
            harnesses,
        }
    }

    pub fn replace(&self, confirmed: bool, enabled_harnesses: impl IntoIterator<Item = HarnessId>) {
        self.state
            .enabled_mask
            .store(harnesses_to_mask(enabled_harnesses), Ordering::Release);
        self.state.confirmed.store(confirmed, Ordering::Release);
    }

    #[must_use]
    pub fn is_confirmed(&self) -> bool {
        self.state.confirmed.load(Ordering::Acquire)
    }

    #[must_use]
    pub fn is_enabled(&self, harness: HarnessId, environment: &HarnessEnvironment) -> bool {
        let detected = environment.user_configuration_exists(harness);
        self.is_enabled_for_detection(harness, detected)
    }

    #[must_use]
    pub fn is_active(&self, harness: HarnessId, environment: &HarnessEnvironment) -> bool {
        let detected = environment.user_configuration_exists(harness);
        detected && self.is_enabled_for_detection(harness, detected)
    }

    #[must_use]
    pub fn active_harnesses(&self, environment: &HarnessEnvironment) -> Vec<HarnessId> {
        supported_harnesses()
            .into_iter()
            .filter(|harness| self.is_active(*harness, environment))
            .collect()
    }

    /// The active harnesses automatic delivery reaches: every active one not held.
    #[must_use]
    pub fn delivery_harnesses(&self, environment: &HarnessEnvironment) -> Vec<HarnessId> {
        let held = self.state.held_mask.load(Ordering::Acquire);
        self.active_harnesses(environment)
            .into_iter()
            .filter(|&harness| harness_index(harness).is_none_or(|index| held & (1 << index) == 0))
            .collect()
    }

    /// Holds automatic delivery to `harness` until [`Self::release_delivery`].
    pub fn hold_delivery(&self, harness: HarnessId) {
        if let Some(index) = harness_index(harness) {
            self.state.held_mask.fetch_or(1 << index, Ordering::AcqRel);
        }
    }

    /// Lets automatic delivery reach `harness` again.
    pub fn release_delivery(&self, harness: HarnessId) {
        if let Some(index) = harness_index(harness) {
            self.state
                .held_mask
                .fetch_and(!(1 << index), Ordering::AcqRel);
        }
    }

    fn is_enabled_for_detection(&self, harness: HarnessId, detected: bool) -> bool {
        enabled_for_detection(
            harness,
            detected,
            self.is_confirmed(),
            self.is_explicitly_enabled(harness),
        )
    }

    fn is_explicitly_enabled(&self, harness: HarnessId) -> bool {
        let mask = self.state.enabled_mask.load(Ordering::Acquire);
        harness_index(harness).is_some_and(|index| mask & (1 << index) != 0)
    }
}

fn harness_index(harness: HarnessId) -> Option<usize> {
    HarnessId::BUILT_IN
        .iter()
        .position(|candidate| *candidate == harness)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn unconfigured_selection_enables_detected_harnesses() -> std::io::Result<()> {
        let home = tempdir()?;
        fs::create_dir(home.path().join(".codex"))?;
        let environment = HarnessEnvironment::for_home(home.path());
        let read_model = HarnessConfiguration::default().read_model(&environment);

        assert_eq!(
            read_model
                .harnesses
                .iter()
                .find(|state| state.harness == HarnessId::Codex),
            Some(&DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: true,
                enabled: true,
                active: true,
                folder: Some("~/.codex".to_owned()),
                folder_from_env: None,
            })
        );
        Ok(())
    }

    #[test]
    fn unconfigured_selection_tracks_new_detection() -> std::io::Result<()> {
        let home = tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let configuration = HarnessConfiguration::default();

        assert!(!configuration.is_active(HarnessId::Codex, &environment));
        fs::create_dir(home.path().join(".codex"))?;
        assert!(configuration.is_active(HarnessId::Codex, &environment));
        Ok(())
    }

    #[test]
    fn configuration_distinguishes_enabled_from_active() -> std::io::Result<()> {
        let home = tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let configuration = HarnessConfiguration::new(true, [HarnessId::Codex]);

        assert!(configuration.is_enabled(HarnessId::Codex, &environment));
        assert!(!configuration.is_active(HarnessId::Codex, &environment));

        fs::create_dir(home.path().join(".codex"))?;
        assert!(configuration.is_active(HarnessId::Codex, &environment));
        assert!(!configuration.is_active(HarnessId::ClaudeCode, &environment));
        Ok(())
    }

    #[test]
    fn explicit_empty_selection_keeps_detected_harnesses_disabled() -> std::io::Result<()> {
        let home = tempdir()?;
        fs::create_dir(home.path().join(".codex"))?;
        let environment = HarnessEnvironment::for_home(home.path());
        let configuration = HarnessConfiguration::new(true, std::iter::empty());

        assert!(!configuration.is_enabled(HarnessId::Codex, &environment));
        assert!(!configuration.is_active(HarnessId::Codex, &environment));
        Ok(())
    }

    #[test]
    fn explicit_selection_does_not_enable_newly_detected_harnesses() -> std::io::Result<()> {
        let home = tempdir()?;
        fs::create_dir(home.path().join(".codex"))?;
        let environment = HarnessEnvironment::for_home(home.path());
        let configuration = HarnessConfiguration::new(true, [HarnessId::Codex]);

        fs::create_dir(home.path().join(".cursor"))?;
        assert!(configuration.is_active(HarnessId::Codex, &environment));
        assert!(!configuration.is_enabled(HarnessId::Cursor, &environment));
        assert!(!configuration.is_active(HarnessId::Cursor, &environment));
        Ok(())
    }

    #[test]
    fn replacing_configuration_updates_existing_clones() {
        let configuration = HarnessConfiguration::default();
        let clone = configuration.clone();

        configuration.replace(true, [HarnessId::ClaudeCode, HarnessId::Cursor]);

        assert_eq!(
            clone.snapshot(),
            HarnessConfigurationSnapshot {
                confirmed: true,
                enabled_harnesses: vec![HarnessId::ClaudeCode, HarnessId::Cursor],
            }
        );
    }

    #[test]
    fn read_model_remembers_enabled_preference_after_detection_loss() -> std::io::Result<()> {
        let home = tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        fs::create_dir(home.path().join(".codex"))?;
        let configuration = HarnessConfiguration::new(true, [HarnessId::Codex]);

        let detected = configuration.read_model(&environment);
        assert_eq!(
            detected
                .harnesses
                .iter()
                .find(|state| state.harness == HarnessId::Codex),
            Some(&DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: true,
                enabled: true,
                active: true,
                folder: Some("~/.codex".to_owned()),
                folder_from_env: None,
            })
        );

        fs::remove_dir(home.path().join(".codex"))?;
        let missing = configuration.read_model(&environment);
        assert_eq!(
            missing
                .harnesses
                .iter()
                .find(|state| state.harness == HarnessId::Codex),
            Some(&DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: false,
                enabled: true,
                active: false,
                folder: Some("~/.codex".to_owned()),
                folder_from_env: None,
            })
        );
        Ok(())
    }
}
