use crate::inventory::{HarnessEnvironment, supported_harnesses};
use domain::harness::HarnessId;
use engine::harness_catalog::{
    DeviceHarnessState, HarnessConfigurationReadModel, HarnessConfigurationSnapshot,
    enabled_for_detection, harness_bit, harnesses_from_mask, harnesses_to_mask,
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
                let detected = environment.is_installed(harness);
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
        let detected = environment.is_installed(harness);
        self.is_enabled_for_detection(harness, detected)
    }

    #[must_use]
    pub fn is_active(&self, harness: HarnessId, environment: &HarnessEnvironment) -> bool {
        let detected = environment.is_installed(harness);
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
            .filter(|&harness| harness_bit(harness).is_none_or(|bit| held & bit == 0))
            .collect()
    }

    /// The harnesses Kitling installs `detected` (as [`HarnessEnvironment::is_installed`]
    /// found them) into now: [`Self::delivery_harnesses`] for a detection the caller already
    /// made, so a caller that asks often need not stat every harness each time.
    #[must_use]
    pub fn delivery_harnesses_among(&self, detected: &[HarnessId]) -> Vec<HarnessId> {
        let held = self.state.held_mask.load(Ordering::Acquire);
        detected
            .iter()
            .copied()
            .filter(|&harness| {
                self.is_enabled_for_detection(harness, true)
                    && harness_bit(harness).is_none_or(|bit| held & bit == 0)
            })
            .collect()
    }

    pub fn hold_delivery(&self, harness: HarnessId) {
        if let Some(bit) = harness_bit(harness) {
            self.state.held_mask.fetch_or(bit, Ordering::AcqRel);
        }
    }

    pub fn release_delivery(&self, harness: HarnessId) {
        if let Some(bit) = harness_bit(harness) {
            self.state.held_mask.fetch_and(!bit, Ordering::AcqRel);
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
        harness_bit(harness).is_some_and(|bit| mask & bit != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;
    fn create_executable(path: &std::path::Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, "#!/bin/sh\n")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// Until someone chooses, a harness is on once it is found. A choice is remembered whether or
    /// not the harness is there, and only a harness both chosen and found is active.
    #[test]
    fn a_harness_is_enabled_by_choice_and_active_once_detected() -> std::io::Result<()> {
        for (harness, other, folder_name, command) in [
            (HarnessId::Codex, HarnessId::Cursor, ".codex", "codex"),
            (
                HarnessId::Cursor,
                HarnessId::Codex,
                ".cursor",
                "cursor-agent",
            ),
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
                let binary = home.path().join(".local/bin").join(command);
                let state_now = || {
                    configuration
                        .read_model(&environment)
                        .harnesses
                        .into_iter()
                        .find(|state| state.harness == harness)
                };
                // The executable appears or goes after a first read: detection is never remembered.
                if detected {
                    assert_eq!(
                        state_now().map(|state| state.detected),
                        Some(false),
                        "{case}"
                    );
                    create_executable(&binary)?;
                } else {
                    create_executable(&binary)?;
                    assert_eq!(
                        state_now().map(|state| state.detected),
                        Some(true),
                        "{case}"
                    );
                    fs::remove_file(&binary)?;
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
                        folder: Some(format!("~/{folder_name}")),
                        folder_from_env: None,
                    }),
                    "{case}"
                );
            }
        }
        Ok(())
    }

    /// Leftover dotfolders (such as `~/.cline/skills` created by a skill installer or
    /// `~/.copilot/config.json` from a one-off run) must not mark a harness as installed; only
    /// an executable, `.app` bundle, or editor extension does.
    #[test]
    fn strict_install_detection_ignores_bare_config_folders_and_detects_real_installs()
    -> std::io::Result<()> {
        let home = tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let configuration = HarnessConfiguration::default();

        fs::create_dir_all(home.path().join(".cline/skills"))?;
        fs::create_dir_all(home.path().join(".kiro/skills"))?;
        fs::create_dir_all(home.path().join(".copilot/logs"))?;
        fs::write(
            home.path().join(".copilot/config.json"),
            r#"{"firstLaunchAt":"2026-08-22T13:42:09.851Z"}"#,
        )?;

        let detected = |harness| {
            configuration
                .read_model(&environment)
                .harnesses
                .into_iter()
                .find(|state| state.harness == harness)
                .is_some_and(|state| state.detected)
        };
        assert!(!detected(HarnessId::Cline));
        assert!(!detected(HarnessId::Kiro));
        assert!(!detected(HarnessId::Copilot));

        // .app bundle detects Kiro.
        fs::create_dir_all(home.path().join("Applications/Kiro.app"))?;
        assert!(detected(HarnessId::Kiro));

        // VS Code extension detects Cline and Copilot.
        fs::create_dir_all(
            home.path()
                .join(".vscode/extensions/saoudrizwan.claude-dev-3.0.0"),
        )?;
        fs::create_dir_all(
            home.path()
                .join(".cursor/extensions/github.copilot-chat-0.25.0"),
        )?;
        assert!(detected(HarnessId::Cline));
        assert!(detected(HarnessId::Copilot));

        // Executable in ~/.opencode/bin detects OpenCode.
        assert!(!detected(HarnessId::OpenCode));
        create_executable(&home.path().join(".opencode/bin/opencode"))?;
        assert!(detected(HarnessId::OpenCode));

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
