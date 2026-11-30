//! The preference port.
//!
//! It stores the device's appearance, the agent write policy, the agent eval settings, Set up
//! evals, Update automatically, the setup preferences, the folders not to suggest as Projects,
//! the main window's frame, the version whose What's new was seen, and the login item. The
//! single ordered writer in
//! [`crate::preference_writer`] is the only caller.

use runtime::preferences::eval_setup::EvalSetup;
use runtime::preferences::{AgentEvalSettings, AgentWritePolicy, SetupPreferences, WindowFrame};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }
}

/// The appearance and display preferences of this device, stored as `key=value` lines in one
/// file.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AppearancePreferences {
    pub theme: ThemePreference,
}

/// Where preferences are stored. Loads report an unreadable store as the defaults plus a
/// message; every method may touch the filesystem.
pub trait PreferenceStore: Send + Sync {
    fn load_appearance(&self) -> (AppearancePreferences, Option<String>);
    /// # Errors
    /// The message to show when the appearance could not be saved.
    fn save_appearance(&self, preferences: AppearancePreferences) -> Result<(), String>;
    fn load_agent_write_policy(&self) -> AgentWritePolicy;
    /// # Errors
    /// The message to show when the policy could not be saved.
    fn save_agent_write_policy(&self, policy: AgentWritePolicy) -> Result<(), String>;
    /// "Agents can run evals", "Agents can read eval transcripts" and the budget.
    fn load_agent_eval_settings(&self) -> AgentEvalSettings;
    /// # Errors
    /// The message to show when the settings could not be saved.
    fn save_agent_eval_settings(&self, settings: AgentEvalSettings) -> Result<(), String>;
    /// Set up evals; `None` when evals aren't set up (no file, or one that can't be read).
    fn load_eval_setup(&self) -> Option<EvalSetup>;
    /// # Errors
    /// The message to show when the setup could not be saved.
    fn save_eval_setup(&self, setup: &EvalSetup) -> Result<(), String>;
    /// "Update automatically" as stored.
    fn load_daily_update_checks(&self) -> bool;
    /// # Errors
    /// The message to show when the choice could not be saved.
    fn save_daily_update_checks(&self, enabled: bool) -> Result<(), String>;
    fn load_setup(&self) -> (SetupPreferences, Option<String>);
    /// # Errors
    /// The message to show when the setup preferences could not be saved.
    fn save_setup(&self, preferences: SetupPreferences) -> Result<(), String>;
    /// The folders the user asked not to be suggested as Projects again.
    fn load_dismissed_project_suggestions(&self) -> Vec<PathBuf>;
    /// # Errors
    /// The message to show when the list could not be saved.
    fn save_dismissed_project_suggestions(&self, paths: &[PathBuf]) -> Result<(), String>;
    /// The main window's last frame, if one was saved and still reads.
    fn load_window_frame(&self) -> Option<WindowFrame>;
    /// # Errors
    /// The message to log when the frame could not be saved.
    fn save_window_frame(&self, frame: WindowFrame) -> Result<(), String>;
    /// The Kitling version whose What's new was last seen; `None` when none was recorded.
    fn load_whats_new_seen(&self) -> Option<String>;
    /// # Errors
    /// The message to log when the version could not be saved.
    fn save_whats_new_seen(&self, version: &str) -> Result<(), String>;
    /// Makes the login item match `enabled`.
    ///
    /// # Errors
    ///
    /// The message to show when the login item could not be changed.
    fn reconcile_launch_at_login(&self, enabled: bool) -> Result<(), String>;
}

/// Stores nothing: every load is the defaults (Update automatically on), every save succeeds,
/// and the login item is never touched.
pub struct InertPreferences;

impl PreferenceStore for InertPreferences {
    fn load_appearance(&self) -> (AppearancePreferences, Option<String>) {
        (AppearancePreferences::default(), None)
    }

    fn save_appearance(&self, _: AppearancePreferences) -> Result<(), String> {
        Ok(())
    }

    fn load_agent_write_policy(&self) -> AgentWritePolicy {
        AgentWritePolicy::default()
    }

    fn save_agent_write_policy(&self, _: AgentWritePolicy) -> Result<(), String> {
        Ok(())
    }

    fn load_agent_eval_settings(&self) -> AgentEvalSettings {
        AgentEvalSettings::default()
    }

    fn save_agent_eval_settings(&self, _: AgentEvalSettings) -> Result<(), String> {
        Ok(())
    }

    fn load_eval_setup(&self) -> Option<EvalSetup> {
        None
    }

    fn save_eval_setup(&self, _: &EvalSetup) -> Result<(), String> {
        Ok(())
    }

    fn load_daily_update_checks(&self) -> bool {
        true
    }

    fn save_daily_update_checks(&self, _: bool) -> Result<(), String> {
        Ok(())
    }

    fn load_setup(&self) -> (SetupPreferences, Option<String>) {
        (SetupPreferences::default(), None)
    }

    fn save_setup(&self, _: SetupPreferences) -> Result<(), String> {
        Ok(())
    }

    fn load_dismissed_project_suggestions(&self) -> Vec<PathBuf> {
        Vec::new()
    }

    fn save_dismissed_project_suggestions(&self, _: &[PathBuf]) -> Result<(), String> {
        Ok(())
    }

    fn load_window_frame(&self) -> Option<WindowFrame> {
        None
    }

    fn save_window_frame(&self, _: WindowFrame) -> Result<(), String> {
        Ok(())
    }

    fn load_whats_new_seen(&self) -> Option<String> {
        None
    }

    fn save_whats_new_seen(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn reconcile_launch_at_login(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
}
