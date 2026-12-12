//! The preference port.
//!
//! It stores the device's appearance, the agent write policy, the agent eval settings, Set up
//! evals, Update automatically, the setup preferences, the folders not to suggest as Projects,
//! the main window's frame, the version whose What's new was seen, and the login item. The
//! single ordered writer in
//! [`crate::preference_writer`] is the only caller.

use crate::editors::Editor;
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

/// How the Library pages lay out their Resources (Settings › Appearance).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LibraryLayout {
    #[default]
    List,
    Compact,
    Grid,
}

impl LibraryLayout {
    pub const ALL: [Self; 3] = [Self::List, Self::Compact, Self::Grid];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::List => 0,
            Self::Compact => 1,
            Self::Grid => 2,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::List => "List",
            Self::Compact => "Compact list",
            Self::Grid => "Grid",
        }
    }

    /// Whether this layout is the virtualized list (either density) rather than the grid.
    #[must_use]
    pub const fn is_list(self) -> bool {
        matches!(self, Self::List | Self::Compact)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AppearancePreferences {
    pub theme: ThemePreference,
    pub library_layout: LibraryLayout,
    /// The app files open in (Settings › General); `None` is Automatic.
    pub editor: Option<Editor>,
}

pub trait PreferenceStore: Send + Sync {
    fn load_appearance(&self) -> (AppearancePreferences, Option<String>);
    fn save_appearance(&self, preferences: AppearancePreferences) -> Result<(), String>;
    fn load_agent_write_policy(&self) -> AgentWritePolicy;
    fn save_agent_write_policy(&self, policy: AgentWritePolicy) -> Result<(), String>;
    fn load_agent_eval_settings(&self) -> AgentEvalSettings;
    fn save_agent_eval_settings(&self, settings: AgentEvalSettings) -> Result<(), String>;
    /// Set up evals; `None` when evals aren't set up (no file, or one that can't be read).
    fn load_eval_setup(&self) -> Option<EvalSetup>;
    fn save_eval_setup(&self, setup: &EvalSetup) -> Result<(), String>;
    fn load_daily_update_checks(&self) -> bool;
    fn save_daily_update_checks(&self, enabled: bool) -> Result<(), String>;
    fn load_setup(&self) -> (SetupPreferences, Option<String>);
    fn save_setup(&self, preferences: SetupPreferences) -> Result<(), String>;
    fn load_dismissed_project_suggestions(&self) -> Vec<PathBuf>;
    fn save_dismissed_project_suggestions(&self, paths: &[PathBuf]) -> Result<(), String>;
    fn load_window_frame(&self) -> Option<WindowFrame>;
    fn save_window_frame(&self, frame: WindowFrame) -> Result<(), String>;
    fn load_whats_new_seen(&self) -> Option<String>;
    fn save_whats_new_seen(&self, version: &str) -> Result<(), String>;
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
