//! The production preference port: the preference files in the per-user support directory and
//! the login `LaunchAgent`, under whatever `HOME` the process has (the verify sandbox's own).

use runtime::preferences::eval_setup::EvalSetup;
use runtime::preferences::{
    AgentEvalSettings, AgentWritePolicy, PreferenceError, SetupPreferences, WindowFrame,
};

use crate::infrastructure::{appearance_preferences, setup_preference};
use desktop_app::preferences::{AppearancePreferences, PreferenceStore};

/// The [`PreferenceStore`] adapter over this user's preference files.
pub(crate) struct PreferenceFiles;

impl PreferenceStore for PreferenceFiles {
    fn load_appearance(&self) -> (AppearancePreferences, Option<String>) {
        appearance_preferences::load()
    }

    fn save_appearance(&self, preferences: AppearancePreferences) -> Result<(), String> {
        appearance_preferences::save(preferences)
    }

    fn load_agent_write_policy(&self) -> AgentWritePolicy {
        runtime::preferences::load_agent_write_policy()
    }

    fn save_agent_write_policy(&self, policy: AgentWritePolicy) -> Result<(), String> {
        runtime::preferences::save_agent_write_policy(policy).map_err(|error| copy(&error))
    }

    fn load_agent_eval_settings(&self) -> AgentEvalSettings {
        runtime::preferences::load_agent_eval_settings()
    }

    fn save_agent_eval_settings(&self, settings: AgentEvalSettings) -> Result<(), String> {
        runtime::preferences::save_agent_eval_settings(settings).map_err(|error| copy(&error))
    }

    fn load_eval_setup(&self) -> Option<EvalSetup> {
        runtime::preferences::eval_setup::load_eval_setup()
    }

    fn save_eval_setup(&self, setup: &EvalSetup) -> Result<(), String> {
        runtime::preferences::eval_setup::save_eval_setup(setup).map_err(|error| copy(&error))
    }

    fn load_daily_update_checks(&self) -> bool {
        runtime::preferences::load_daily_update_checks()
    }

    fn save_daily_update_checks(&self, enabled: bool) -> Result<(), String> {
        runtime::preferences::save_daily_update_checks(enabled).map_err(|error| copy(&error))
    }

    fn load_setup(&self) -> (SetupPreferences, Option<String>) {
        runtime::preferences::load()
    }

    fn save_setup(&self, preferences: SetupPreferences) -> Result<(), String> {
        runtime::preferences::save(preferences).map_err(|error| match error {
            PreferenceError::Write { source, .. } => {
                format!("Setup changed for this session, but Kitling couldn't save it: {source}")
            }
            other => format!("Setup changed for this session, but {}.", copy(&other)),
        })
    }

    fn load_dismissed_project_suggestions(&self) -> Vec<std::path::PathBuf> {
        runtime::preferences::load_dismissed_project_suggestions()
    }

    fn save_dismissed_project_suggestions(
        &self,
        paths: &[std::path::PathBuf],
    ) -> Result<(), String> {
        runtime::preferences::save_dismissed_project_suggestions(paths)
            .map_err(|error| copy(&error))
    }

    fn load_window_frame(&self) -> Option<WindowFrame> {
        runtime::preferences::load_window_frame()
    }

    fn save_window_frame(&self, frame: WindowFrame) -> Result<(), String> {
        runtime::preferences::save_window_frame(frame).map_err(|error| copy(&error))
    }

    fn load_whats_new_seen(&self) -> Option<String> {
        runtime::preferences::load_whats_new_seen()
    }

    fn save_whats_new_seen(&self, version: &str) -> Result<(), String> {
        runtime::preferences::save_whats_new_seen(version).map_err(|error| copy(&error))
    }

    fn reconcile_launch_at_login(&self, enabled: bool) -> Result<(), String> {
        setup_preference::reconcile_launch_at_login(enabled)
    }
}

/// The user-facing copy for a failed preference save.
fn copy(error: &PreferenceError) -> String {
    match error {
        PreferenceError::Write { source, .. } => source.to_string(),
        other => other.to_string(),
    }
}
