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

    #[cfg(test)]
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

    #[must_use]
    pub fn delivery_harnesses(&self, environment: &HarnessEnvironment) -> Vec<HarnessId> {
        let held = self.state.held_mask.load(Ordering::Acquire);
        self.active_harnesses(environment)
            .into_iter()
            .filter(|&harness| harness_index(harness).is_none_or(|index| held & (1 << index) == 0))
            .collect()
    }

    pub fn hold_delivery(&self, harness: HarnessId) {
        if let Some(index) = harness_index(harness) {
            self.state.held_mask.fetch_or(1 << index, Ordering::AcqRel);
        }
    }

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

    /// Until someone chooses, a harness is on once it is found. A choice is remembered whether or
    /// not the harness is there, and only a harness both chosen and found is active.
    #[test]
    fn a_harness_is_enabled_by_choice_and_active_once_detected() -> std::io::Result<()> {
        for (harness, other, name) in [
            (HarnessId::Codex, HarnessId::Cursor, ".codex"),
            (HarnessId::Cursor, HarnessId::Codex, ".cursor"),
        ] {
            // (confirmed, chosen, detected), then (enabled, active).
            for ((confirmed, chosen, detected), (enabled, active)) in [
                ((false, vec![], true), (true, true)),
                ((false, vec![], false), (false, false)),
                ((true, vec![harness], true), (true, true)),
                ((true, vec![harness], false), (true, false)),
                ((true, vec![], true), (false, false)),
                ((true, vec![other], true), (false, false)),
                ((true, vec![other], false), (false, false)),
            ] {
                let case = format!(
                    "{harness:?}: confirmed {confirmed}, chosen {chosen:?}, detected {detected}"
                );
                let configuration = HarnessConfiguration::new(confirmed, chosen);
                let home = tempdir()?;
                let environment = HarnessEnvironment::for_home(home.path());
                let folder = home.path().join(name);
                let state_now = || {
                    configuration
                        .read_model(&environment)
                        .harnesses
                        .into_iter()
                        .find(|state| state.harness == harness)
                };
                // The folder appears or goes after a first read: detection is never remembered.
                if detected {
                    assert_eq!(
                        state_now().map(|state| state.detected),
                        Some(false),
                        "{case}"
                    );
                    fs::create_dir(&folder)?;
                } else {
                    fs::create_dir(&folder)?;
                    assert_eq!(
                        state_now().map(|state| state.detected),
                        Some(true),
                        "{case}"
                    );
                    fs::remove_dir(&folder)?;
                }
                assert_eq!(
                    (
                        configuration.is_enabled(harness, &environment),
                        configuration.is_active(harness, &environment),
                    ),
                    (enabled, active),
                    "{case}"
                );
                assert_eq!(
                    state_now(),
                    Some(DeviceHarnessState {
                        harness,
                        detected,
                        enabled,
                        active,
                        folder: Some(format!("~/{name}")),
                        folder_from_env: None,
                    }),
                    "{case}"
                );
            }
        }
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
}
