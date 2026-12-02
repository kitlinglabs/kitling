//! Persisted per-user preferences a Kitling runtime reads before it opens a Library.
//!
//! They cover which Harnesses automatic delivery may write to, whether agent callers may change
//! the Library, and whether they may run evals and on what budget. It also says where the
//! Library on this Mac lives.
//!
//! The desktop setup flow owns the remaining lifecycle fields; they share one file so a single
//! atomic write keeps every setup choice consistent.

use harnesses::configuration::HarnessConfiguration;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

pub mod eval_setup;

const PREFERENCE_FILE_NAME: &str = "setup-preferences";
const AGENT_WRITES_FILE_NAME: &str = "agent-writes";
const AGENT_EVALS_FILE_NAME: &str = "agent-evals";
const DAILY_UPDATE_CHECKS_FILE_NAME: &str = "update-checks";
const PLUGIN_NAME_FILE_NAME: &str = "plugin-name";
const DISMISSED_SUGGESTIONS_FILE_NAME: &str = "dismissed-project-suggestions";
const WINDOW_FRAME_FILE_NAME: &str = "window-frame";
const WHATS_NEW_SEEN_FILE_NAME: &str = "whats-new-seen";

/// Whether `agent:*` callers may change the Library through the CLI protocol. `app` and `cli:*`
/// callers are never restricted.
///
/// When on, an agent's change to a skill, Prompt or Context applies at once as a new version the
/// user can undo; only what gives agents more power (tools that run without asking, a source, a
/// trust grant) waits for the user's yes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentWritePolicy {
    /// Agents may only read.
    Off,
    /// Agents may change content; adding tools or sources waits for the user.
    #[default]
    On,
}

impl AgentWritePolicy {
    /// The persisted and command-line spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
        }
    }

    /// Parses [`Self::as_str`]'s spelling, and the three-way setting's earlier spellings that
    /// files saved before still hold: `propose_only` and `allow` both let agents change content,
    /// so both read as on.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "off" => Some(Self::Off),
            "on" | "propose_only" | "allow" => Some(Self::On),
            _ => None,
        }
    }
}

/// Whether `agent:*` callers may run evals: start the user's own harness CLIs with their logins
/// and spend tokens (docs/mcp-agent-ux-plan.md, 5.4). Off until the user turns it on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentEvalPolicy {
    /// Agents may read eval results but not start, draft or stop anything that spends.
    #[default]
    Off,
    /// Agents may run evals within [`AgentEvalBudget`].
    On,
}

/// Whether `agent:*` callers may read the transcripts of failing tuning trials (5.5).
///
/// A transcript goes to the agent's model provider, so it has its own setting; it means something
/// only while [`AgentEvalPolicy::On`]. Off until the user turns it on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentTranscriptPolicy {
    #[default]
    Off,
    On,
}

/// A spending limit: tokens always, and US dollars when the user set one. Dollars are counted
/// only where a harness reports what a trial cost.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendLimit {
    pub tokens: u64,
    /// In cents; `None` is no dollar limit.
    pub usd_cents: Option<u64>,
}

/// What agents' eval runs may spend: one run, and all agents together on one local day.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentEvalBudget {
    pub per_run: SpendLimit,
    pub per_day: SpendLimit,
}

impl AgentEvalBudget {
    /// The budget until the user sets one: about sixty trials per run, five runs a day.
    pub const DEFAULT: Self = Self {
        per_run: SpendLimit {
            tokens: 2_000_000,
            usd_cents: None,
        },
        per_day: SpendLimit {
            tokens: 10_000_000,
            usd_cents: None,
        },
    };
}

impl Default for AgentEvalBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Settings → Agents, "Agents can run evals", "Agents can read eval transcripts" and the budget,
/// stored together in one file so one atomic write keeps them consistent.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AgentEvalSettings {
    pub evals: AgentEvalPolicy,
    pub transcripts: AgentTranscriptPolicy,
    pub budget: AgentEvalBudget,
}

impl AgentEvalSettings {
    /// What a damaged file reads as: nothing that spends or sends transcripts is allowed.
    const CLOSED: Self = Self {
        evals: AgentEvalPolicy::Off,
        transcripts: AgentTranscriptPolicy::Off,
        budget: AgentEvalBudget::DEFAULT,
    };

    /// Whether agents may run evals.
    #[must_use]
    pub fn evals_on(self) -> bool {
        self.evals == AgentEvalPolicy::On
    }

    /// Whether agents may read transcripts: only while they may also run evals.
    #[must_use]
    pub fn transcripts_on(self) -> bool {
        self.evals_on() && self.transcripts == AgentTranscriptPolicy::On
    }

    fn to_file(self) -> String {
        let on = |on: bool| if on { "on" } else { "off" };
        let cents = |limit: SpendLimit| limit.usd_cents.map(|cents| cents.to_string());
        format!(
            "version=1\nevals={}\ntranscripts={}\nrun_tokens={}\nrun_usd_cents={}\nday_tokens={}\nday_usd_cents={}",
            on(self.evals == AgentEvalPolicy::On),
            on(self.transcripts == AgentTranscriptPolicy::On),
            self.budget.per_run.tokens,
            cents(self.budget.per_run).unwrap_or_default(),
            self.budget.per_day.tokens,
            cents(self.budget.per_day).unwrap_or_default(),
        )
    }

    /// Reads [`Self::to_file`]'s lines; any other shape is `None`.
    fn parse(value: &str) -> Option<Self> {
        let mut fields = std::collections::BTreeMap::new();
        for line in value.lines().filter(|line| !line.is_empty()) {
            let (key, value) = line.split_once('=')?;
            if fields.insert(key, value).is_some() {
                return None;
            }
        }
        let switch = |key: &str| match fields.get(key).copied()? {
            "on" => Some(true),
            "off" => Some(false),
            _ => None,
        };
        let tokens = |key: &str| fields.get(key)?.parse::<u64>().ok();
        let cents = |key: &str| match fields.get(key).copied()? {
            "" => Some(None),
            value => value.parse::<u64>().ok().map(Some),
        };
        if fields.len() != 7 || fields.get("version").copied() != Some("1") {
            return None;
        }
        Some(Self {
            evals: if switch("evals")? {
                AgentEvalPolicy::On
            } else {
                AgentEvalPolicy::Off
            },
            transcripts: if switch("transcripts")? {
                AgentTranscriptPolicy::On
            } else {
                AgentTranscriptPolicy::Off
            },
            budget: AgentEvalBudget {
                per_run: SpendLimit {
                    tokens: tokens("run_tokens")?,
                    usd_cents: cents("run_usd_cents")?,
                },
                per_day: SpendLimit {
                    tokens: tokens("day_tokens")?,
                    usd_cents: cents("day_usd_cents")?,
                },
            },
        })
    }
}

/// The saved eval settings. A missing file is the default (both off, the default budget); an
/// unreadable or malformed one fails closed to off.
#[must_use]
pub fn load_agent_eval_settings() -> AgentEvalSettings {
    preference_file_path().map_or_else(AgentEvalSettings::default, |path| {
        load_agent_eval_settings_from(&path.with_file_name(AGENT_EVALS_FILE_NAME))
    })
}

fn load_agent_eval_settings_from(path: &Path) -> AgentEvalSettings {
    match fs::read_to_string(path) {
        Ok(value) => AgentEvalSettings::parse(&value).unwrap_or(AgentEvalSettings::CLOSED),
        Err(error) if error.kind() == io::ErrorKind::NotFound => AgentEvalSettings::default(),
        Err(_) => AgentEvalSettings::CLOSED,
    }
}

/// Persists the eval settings.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_agent_eval_settings(settings: AgentEvalSettings) -> Result<(), PreferenceError> {
    let path = settings_file(AGENT_EVALS_FILE_NAME)?;
    let written = save_agent_eval_settings_to(&path, settings);
    written_to(path, written)
}

/// The preference file `name` in the per-user settings folder.
fn settings_file(name: &str) -> Result<PathBuf, PreferenceError> {
    preference_file_path()
        .map(|path| path.with_file_name(name))
        .ok_or(PreferenceError::NoSettingsFolder)
}

/// Attaches `path` to a failed preference write.
fn written_to(path: PathBuf, written: io::Result<()>) -> Result<(), PreferenceError> {
    written.map_err(|source| PreferenceError::Write { path, source })
}

/// Persists the eval settings at `path` atomically with owner-only permissions.
fn save_agent_eval_settings_to(path: &Path, settings: AgentEvalSettings) -> io::Result<()> {
    write_private_file(path, settings.to_file().as_bytes())
}

/// The per-user Kitling support directory that holds preferences and the runtime socket.
#[must_use]
pub fn support_directory() -> Option<PathBuf> {
    preference_file_path().and_then(|path| path.parent().map(Path::to_path_buf))
}

/// The saved agent write policy. A missing file is the default (on); an unreadable or
/// malformed one fails closed to `off`.
#[must_use]
pub fn load_agent_write_policy() -> AgentWritePolicy {
    preference_file_path().map_or_else(AgentWritePolicy::default, |path| {
        load_agent_write_policy_from(&path.with_file_name(AGENT_WRITES_FILE_NAME))
    })
}

/// The agent write policy saved in the support directory under `home`.
///
/// It is the file [`load_agent_write_policy`] reads when `home` is the process `HOME`. A Library
/// runtime whose harnesses live under a home of their own (a verify frame's) reads it there, so
/// it never reads, and its seeds never write, the real user's file.
#[must_use]
pub fn load_agent_write_policy_in(home: &Path) -> AgentWritePolicy {
    load_agent_write_policy_from(
        &preference_file_path_in(home).with_file_name(AGENT_WRITES_FILE_NAME),
    )
}

/// Persists the agent write policy in the support directory under `home`
/// ([`load_agent_write_policy_in`]).
///
/// # Errors
///
/// Returns [`PreferenceError::Write`].
pub fn save_agent_write_policy_in(
    home: &Path,
    policy: AgentWritePolicy,
) -> Result<(), PreferenceError> {
    let path = preference_file_path_in(home).with_file_name(AGENT_WRITES_FILE_NAME);
    let written = save_agent_write_policy_to(&path, policy);
    written_to(path, written)
}

/// Reads the agent write policy at `path`. A missing file is the default (on); an unreadable or
/// malformed one fails closed to `off`.
#[must_use]
fn load_agent_write_policy_from(path: &Path) -> AgentWritePolicy {
    match fs::read_to_string(path) {
        Ok(value) => AgentWritePolicy::parse(&value).unwrap_or(AgentWritePolicy::Off),
        Err(error) if error.kind() == io::ErrorKind::NotFound => AgentWritePolicy::default(),
        Err(_) => AgentWritePolicy::Off,
    }
}

/// Persists the agent write policy.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_agent_write_policy(policy: AgentWritePolicy) -> Result<(), PreferenceError> {
    let path = settings_file(AGENT_WRITES_FILE_NAME)?;
    let written = save_agent_write_policy_to(&path, policy);
    written_to(path, written)
}

/// Persists the agent write policy at `path` atomically with owner-only permissions.
///
/// # Errors
///
/// Returns an error when a path component is a symlink or the write fails.
fn save_agent_write_policy_to(path: &Path, policy: AgentWritePolicy) -> io::Result<()> {
    write_private_file(path, policy.as_str().as_bytes())
}

/// Whether the app applies the updates its daily checks find (Update automatically, stored
/// under its first name, "Check daily for updates").
///
/// It is in Settings → Sources and on unless the user turned it off; an unreadable file reads as
/// off, so a damaged preference never applies an update on its own.
#[must_use]
pub fn load_daily_update_checks() -> bool {
    preference_file_path().is_none_or(|path| {
        load_daily_update_checks_from(&path.with_file_name(DAILY_UPDATE_CHECKS_FILE_NAME))
    })
}

fn load_daily_update_checks_from(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(value) => value.trim() == "on",
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

/// Persists Update automatically (stored under its first name, "Check daily for updates").
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_daily_update_checks(enabled: bool) -> Result<(), PreferenceError> {
    let path = settings_file(DAILY_UPDATE_CHECKS_FILE_NAME)?;
    let written = write_private_file(&path, if enabled { b"on" } else { b"off" });
    written_to(path, written)
}

/// The main window's last position and size, in points, in the screen's global coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowFrame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowFrame {
    /// The largest side a saved frame may have; anything bigger is damage, not a window.
    const MAX_SIDE: f32 = 100_000.0;

    /// Reads `x y width height`; anything else, a non-finite value, or a size that is not
    /// positive or absurdly large reads as `None`.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let mut numbers = value.split_whitespace().map(str::parse::<f32>);
        let mut next = || numbers.next()?.ok().filter(|number| number.is_finite());
        let frame = Self {
            x: next()?,
            y: next()?,
            width: next()?,
            height: next()?,
        };
        if numbers.next().is_some() {
            return None;
        }
        let fits = |side: f32| side > 0.0 && side <= Self::MAX_SIDE;
        let near = |offset: f32| offset.abs() <= Self::MAX_SIDE;
        (fits(frame.width) && fits(frame.height) && near(frame.x) && near(frame.y)).then_some(frame)
    }

    /// The stored spelling [`Self::parse`] reads.
    #[must_use]
    pub fn to_stored(self) -> String {
        format!("{} {} {} {}", self.x, self.y, self.width, self.height)
    }
}

/// The main window's last frame; `None` when none was saved or the file is damaged.
#[must_use]
pub fn load_window_frame() -> Option<WindowFrame> {
    load_window_frame_from(&preference_file_path()?.with_file_name(WINDOW_FRAME_FILE_NAME))
}

fn load_window_frame_from(path: &Path) -> Option<WindowFrame> {
    WindowFrame::parse(&fs::read_to_string(path).ok()?)
}

/// Persists the main window's frame.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_window_frame(frame: WindowFrame) -> Result<(), PreferenceError> {
    let path = settings_file(WINDOW_FRAME_FILE_NAME)?;
    let written = write_private_file(&path, frame.to_stored().as_bytes());
    written_to(path, written)
}

/// The Kitling version whose What's new was last seen (or skipped, on a first install);
/// `None` when none was recorded or the file can't be read.
#[must_use]
pub fn load_whats_new_seen() -> Option<String> {
    load_whats_new_seen_from(&preference_file_path()?.with_file_name(WHATS_NEW_SEEN_FILE_NAME))
}

fn load_whats_new_seen_from(path: &Path) -> Option<String> {
    let version = fs::read_to_string(path).ok()?.trim().to_owned();
    (!version.is_empty()).then_some(version)
}

/// Records `version` as the one whose What's new was seen.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_whats_new_seen(version: &str) -> Result<(), PreferenceError> {
    let path = settings_file(WHATS_NEW_SEEN_FILE_NAME)?;
    let written = write_private_file(&path, version.as_bytes());
    written_to(path, written)
}

/// The name the user chose for Kitling's plugin in Claude Code (Settings, "Plugin name"), or
/// `None` for the default `kitling`.
///
/// A missing, unreadable, or invalid file reads as `None`, so a damaged preference falls back to
/// the default folder rather than to a folder nobody chose.
#[must_use]
pub fn load_plugin_name() -> Option<String> {
    load_plugin_name_from(&preference_file_path()?.with_file_name(PLUGIN_NAME_FILE_NAME))
}

fn load_plugin_name_from(path: &Path) -> Option<String> {
    let name = fs::read_to_string(path).ok()?.trim().to_owned();
    engine::plugin_name::valid_plugin_name(&name).then_some(name)
}

/// Persists the plugin name; `None` returns to the default by removing the file.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_plugin_name(name: Option<&str>) -> Result<(), PreferenceError> {
    let path = settings_file(PLUGIN_NAME_FILE_NAME)?;
    let written = name.map_or_else(
        || match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        },
        |name| write_private_file(&path, name.as_bytes()),
    );
    written_to(path, written)
}

/// The folders the user asked Kitling not to suggest as Projects again ("Don't suggest").
///
/// A missing or unreadable file reads as none: at worst a dismissed folder is offered again,
/// and a suggestion only ever offers.
#[must_use]
pub fn load_dismissed_project_suggestions() -> Vec<PathBuf> {
    preference_file_path().map_or_else(Vec::new, |path| {
        load_dismissed_project_suggestions_from(
            &path.with_file_name(DISMISSED_SUGGESTIONS_FILE_NAME),
        )
    })
}

/// One absolute path per line; any other line is skipped.
fn load_dismissed_project_suggestions_from(path: &Path) -> Vec<PathBuf> {
    fs::read_to_string(path).map_or_default(|text| {
        text.lines()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect()
    })
}

/// Persists the folders not to suggest as Projects again.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save_dismissed_project_suggestions(paths: &[PathBuf]) -> Result<(), PreferenceError> {
    let path = settings_file(DISMISSED_SUGGESTIONS_FILE_NAME)?;
    let written = save_dismissed_project_suggestions_to(&path, paths);
    written_to(path, written)
}

fn save_dismissed_project_suggestions_to(path: &Path, paths: &[PathBuf]) -> io::Result<()> {
    let lines = paths
        .iter()
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    write_private_file(path, lines.join("\n").as_bytes())
}

/// Checks `name` for Kitling's plugin in every harness of this process that has one: a plain
/// lowercase name whose folder is absent or already Kitling's plugin.
///
/// # Errors
///
/// Returns the first problem found.
pub fn check_plugin_name(name: &str) -> Result<(), engine::plugin_name::PluginNameProblem> {
    harnesses::kitling_plugin::check_plugin_name(&process_harness_environment(), name)
}

/// The Harness environment of this process, with the plugin name the user chose.
///
/// # Panics
///
/// Panics in unit tests, like [`harnesses::inventory::HarnessEnvironment::from_current_process`].
#[must_use]
pub fn process_harness_environment() -> harnesses::inventory::HarnessEnvironment {
    harnesses::inventory::HarnessEnvironment::from_current_process()
        .with_plugin_name(load_plugin_name())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupLifecycle {
    Unseen,
    Seen,
    Skipped,
    Complete,
}

impl SetupLifecycle {
    const fn wire_value(self) -> &'static str {
        match self {
            Self::Unseen => "unseen",
            Self::Seen => "seen",
            Self::Skipped => "skipped",
            Self::Complete => "complete",
        }
    }

    fn from_wire(value: &str) -> io::Result<Self> {
        match value {
            "unseen" => Ok(Self::Unseen),
            "seen" => Ok(Self::Seen),
            "skipped" => Ok(Self::Skipped),
            "complete" => Ok(Self::Complete),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown setup lifecycle",
            )),
        }
    }
}

// Each flag is one independent setting, one line of the file.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SetupPreferences {
    pub lifecycle: SetupLifecycle,
    pub automatic_source_checks: bool,
    pub launch_at_login: bool,
    pub harness_configuration_confirmed: bool,
    /// Bit `i` is `HarnessId::BUILT_IN[i]`; files written before the skills-only harnesses
    /// held at most six bits, which still read the same.
    pub enabled_harnesses_mask: u16,
    /// Bring the plugins harnesses have installed into the Library on their own (Option 1
    /// auto-adoption). On unless the user turns it off.
    pub adopt_harness_plugins: bool,
    dismissed_announcement_id: u32,
}

impl Default for SetupPreferences {
    fn default() -> Self {
        Self {
            lifecycle: SetupLifecycle::Unseen,
            automatic_source_checks: true,
            launch_at_login: false,
            harness_configuration_confirmed: false,
            enabled_harnesses_mask: 0,
            adopt_harness_plugins: true,
            dismissed_announcement_id: 0,
        }
    }
}

impl SetupPreferences {
    #[must_use]
    pub const fn should_present_first_start(self) -> bool {
        matches!(self.lifecycle, SetupLifecycle::Unseen)
    }

    /// Setup was never shown or was left before Done or Set up later, so the next launch
    /// returns to it instead of an unconfigured Library.
    #[must_use]
    pub const fn is_setup_unfinished(self) -> bool {
        matches!(
            self.lifecycle,
            SetupLifecycle::Unseen | SetupLifecycle::Seen
        )
    }

    pub const fn mark_seen(&mut self) {
        if matches!(self.lifecycle, SetupLifecycle::Unseen) {
            self.lifecycle = SetupLifecycle::Seen;
        }
    }

    pub const fn mark_skipped(&mut self) {
        self.lifecycle = SetupLifecycle::Skipped;
    }

    pub const fn mark_resumed(&mut self) {
        self.lifecycle = SetupLifecycle::Seen;
    }

    pub const fn mark_completed(&mut self) {
        self.lifecycle = SetupLifecycle::Complete;
    }

    #[must_use]
    pub const fn is_skipped(self) -> bool {
        matches!(self.lifecycle, SetupLifecycle::Skipped)
    }

    #[must_use]
    pub const fn is_completed(self) -> bool {
        matches!(self.lifecycle, SetupLifecycle::Complete)
    }

    pub const fn set_automatic_source_checks(&mut self, enabled: bool) {
        self.automatic_source_checks = enabled;
    }

    pub const fn set_adopt_harness_plugins(&mut self, enabled: bool) {
        self.adopt_harness_plugins = enabled;
    }

    pub const fn set_launch_at_login(&mut self, enabled: bool) {
        self.launch_at_login = enabled;
    }

    /// The Harness enablement these preferences describe.
    #[must_use]
    pub fn harness_configuration(self) -> HarnessConfiguration {
        HarnessConfiguration::new(
            self.harness_configuration_confirmed,
            engine::harness_catalog::harnesses_from_mask(self.enabled_harnesses_mask),
        )
    }

    pub const fn set_harness_configuration(&mut self, confirmed: bool, enabled_mask: u16) {
        self.harness_configuration_confirmed = confirmed;
        self.enabled_harnesses_mask = enabled_mask;
    }
}

/// Why a preference could not be loaded or saved.
#[derive(Debug, thiserror::Error)]
pub enum PreferenceError {
    /// A preference file exists but could not be read or parsed.
    #[error("the saved Kitling preferences at {} are unreadable: {source}", .path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    /// The platform has no per-user settings folder to save into.
    #[error("Kitling couldn't find a local settings folder")]
    NoSettingsFolder,
    /// Writing a preference file failed.
    #[error("couldn't write the Kitling preference {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The Harness enablement automatic delivery must honor.
///
/// A saved preference is authoritative: an unconfirmed preference enables detected Harnesses and
/// a confirmed one enables exactly its mask. Only when no preference was ever saved does the
/// runtime fall back to the unconfirmed default. It never widens to every Harness.
///
/// # Errors
///
/// Returns [`PreferenceError::Unreadable`] when a preference file exists but is malformed, so a
/// host cannot silently deliver into Harnesses the user disabled.
pub fn load_harness_configuration() -> Result<HarnessConfiguration, PreferenceError> {
    preference_file_path().map_or_else(
        || Ok(HarnessConfiguration::default()),
        |path| load_harness_configuration_from(&path),
    )
}

/// Reads the Harness enablement stored at `path`; see [`load_harness_configuration`].
///
/// # Errors
///
/// Returns [`PreferenceError::Unreadable`] when the file exists but is malformed.
pub fn load_harness_configuration_from(
    path: &Path,
) -> Result<HarnessConfiguration, PreferenceError> {
    match load_from(path) {
        Ok(preferences) => Ok(preferences.harness_configuration()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Ok(HarnessConfiguration::default())
        }
        Err(source) => Err(PreferenceError::Unreadable {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// The settings harness plugin adoption honours.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdoptionSettings {
    /// Kitling brings the plugins harnesses have installed into the Library on its own.
    pub adopt: bool,
    /// Harness checks (`automatic_source_checks`): Kitling works on its own, so a plugin whose
    /// harness records no commit is brought in by an update check from its marketplace.
    pub automatic_checks: bool,
    /// Update automatically: an update a harness installed applies to the plugin's
    /// Resources, as an update a check finds does.
    pub update_automatically: bool,
}

/// The settings harness plugin adoption honours.
///
/// They are saved in the support directory under `home` (`None`: the process `HOME`, as in the
/// app; a verify frame or test passes its own home, so it never reads the real user's
/// settings). A missing file is the default (on); an unreadable or malformed one fails closed
/// to off.
#[must_use]
pub fn adoption_settings(home: Option<&Path>) -> AdoptionSettings {
    home.map(preference_file_path_in)
        .or_else(preference_file_path)
        .map_or(
            AdoptionSettings {
                adopt: true,
                automatic_checks: true,
                update_automatically: true,
            },
            |path| adoption_settings_from(&path),
        )
}

fn adoption_settings_from(path: &Path) -> AdoptionSettings {
    let (adopt, automatic_checks) = match load_from(path) {
        Ok(preferences) => (
            preferences.adopt_harness_plugins,
            preferences.automatic_source_checks,
        ),
        Err(error) => {
            let missing = error.kind() == io::ErrorKind::NotFound;
            (missing, missing)
        }
    };
    AdoptionSettings {
        adopt,
        automatic_checks,
        update_automatically: load_daily_update_checks_from(
            &path.with_file_name(DAILY_UPDATE_CHECKS_FILE_NAME),
        ),
    }
}

/// Refuses to follow a symlink at `path`.
///
/// # Errors
///
/// Returns an error when `path` is a symlink or cannot be inspected.
pub fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing to follow symlink at {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Refuses to follow a symlink in `path` or any ancestor up to `stop_at`.
///
/// # Errors
///
/// Returns an error when an ancestor is a symlink or not a directory.
pub fn reject_symlink_ancestors(path: &Path, stop_at: &Path) -> io::Result<()> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        match fs::symlink_metadata(candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to follow symlink at {}", candidate.display()),
                ));
            }
            Ok(metadata) if !metadata.file_type().is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "preference parent is not a directory: {}",
                        candidate.display()
                    ),
                ));
            }
            Ok(_) | Err(_) => {}
        }
        if candidate == stop_at {
            break;
        }
        current = candidate.parent();
    }
    Ok(())
}

#[must_use]
pub fn load() -> (SetupPreferences, Option<String>) {
    let Some(path) = preference_file_path() else {
        return (SetupPreferences::default(), None);
    };
    match load_from(&path) {
        Ok(preferences) => (preferences, None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (SetupPreferences::default(), None)
        }
        Err(error) => (
            SetupPreferences::default(),
            Some(format!(
                "Kitling couldn't read the saved setup state, so setup will remain available: {error}"
            )),
        ),
    }
}

/// Saves every setup preference atomically.
///
/// # Errors
///
/// Returns [`PreferenceError::NoSettingsFolder`] or [`PreferenceError::Write`].
pub fn save(preferences: SetupPreferences) -> Result<(), PreferenceError> {
    let path = preference_file_path().ok_or(PreferenceError::NoSettingsFolder)?;
    let written = save_to(&path, preferences);
    written_to(path, written)
}

/// The Library on this Mac: the one every window and the command line open unless a path is
/// passed explicitly. Kitling creates it on first use, so nobody chooses a folder.
#[must_use]
pub fn library_on_this_mac() -> Option<PathBuf> {
    default_library()
}

/// Where the Library on this Mac lives: the platform's per-user app data folder, which the OS
/// neither cleans nor syncs (macOS `~/Library/Application Support`).
fn default_library() -> Option<PathBuf> {
    refuse_in_unit_tests();
    default_library_for(
        env::var_os("HOME").map(PathBuf::from).as_deref(),
        env::var_os("XDG_DATA_HOME").map(PathBuf::from).as_deref(),
    )
}

#[cfg(target_os = "macos")]
fn default_library_for(home: Option<&Path>, _xdg_data_home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    Some(
        home.join("Library")
            .join("Application Support")
            .join("Kitling")
            .join("Library"),
    )
}

#[cfg(not(target_os = "macos"))]
fn default_library_for(home: Option<&Path>, xdg_data_home: Option<&Path>) -> Option<PathBuf> {
    xdg_data_home
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".local").join("share")))
        .map(|data| data.join("kitling").join("library"))
}

/// Whether `path` is inside a folder a file-sync service mirrors: iCloud Drive, a macOS File
/// Provider folder (Dropbox, Google Drive, `OneDrive` and others), or Dropbox's own folder.
///
/// Such a service uploads the Library's database and its write-ahead log separately and can
/// evict either from the Mac, so a Library there can be damaged. Other Macs get a Library
/// through sync instead.
#[must_use]
pub fn is_synced_folder(path: &Path) -> bool {
    env::var_os("HOME").is_some_and(|home| is_synced_folder_in(path, Path::new(&home)))
}

fn is_synced_folder_in(path: &Path, home: &Path) -> bool {
    [
        home.join("Library").join("Mobile Documents"),
        home.join("Library").join("CloudStorage"),
        home.join("Dropbox"),
    ]
    .iter()
    .any(|synced| path.starts_with(synced))
}

/// Atomically replaces `path` with `contents` plus a trailing newline, owner-only on Unix.
fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut line = contents.to_vec();
    line.push(b'\n');
    write_atomically(path, &line)
}

/// Atomically and durably replaces `path` with `contents`, owner-only
/// ([`crate::private_fs::replace_file`]). Symlinks at `path` or among its immediate ancestors
/// are refused.
fn write_atomically(path: &Path, contents: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the Kitling preference path has no parent",
        )
    })?;
    reject_symlink_ancestors(parent, parent.parent().unwrap_or(parent))?;
    fs::create_dir_all(parent)?;
    reject_symlink(path)?;
    crate::private_fs::replace_file(path, contents)
}

fn load_from(path: &Path) -> io::Result<SetupPreferences> {
    let value = fs::read_to_string(path)?;
    parse(&value)
}

fn parse(value: &str) -> io::Result<SetupPreferences> {
    let mut version = None;
    let mut lifecycle = None;
    let mut automatic_source_checks = None;
    let mut launch_at_login = None;
    let mut harness_configuration_confirmed = None;
    let mut enabled_harnesses_mask = None;
    let mut dismissed_announcement_id = None;
    let mut adopt_harness_plugins = None;
    for line in value.lines() {
        let (key, value) = line.split_once('=').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid setup preference line")
        })?;
        match key {
            "version" => version = Some(value),
            "lifecycle" => lifecycle = Some(value),
            // Versions 5 to 9 recorded a Library prompt that was never shown: read past.
            "library_prompt_seen" => {
                parse_bool(value)?;
            }
            "automatic_source_checks" => automatic_source_checks = Some(parse_bool(value)?),
            "launch_at_login" => launch_at_login = Some(parse_bool(value)?),
            "adopt_harness_plugins" => adopt_harness_plugins = Some(parse_bool(value)?),
            // Versions 7 and 8 kept harnesses pinned to the sidebar, which no longer lists
            // harnesses: the value is read past and not written again.
            "pinned_harnesses_mask" => {}
            "harness_configuration_confirmed" => {
                harness_configuration_confirmed = Some(parse_bool(value)?);
            }
            "enabled_harnesses_mask" => {
                enabled_harnesses_mask = Some(value.parse::<u16>().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the enabled harness mask must be an unsigned integer",
                    )
                })?);
            }
            "dismissed_announcement_id" => {
                dismissed_announcement_id = Some(value.parse::<u32>().map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the dismissed announcement id must be a non-negative integer",
                    )
                })?);
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown setup preference key",
                ));
            }
        }
    }
    let version = version.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported setup preference version",
        )
    })?;
    let dismissed_announcement_id = match version {
        "5" => dismissed_announcement_id.unwrap_or(0),
        "6" | "7" | "8" | "9" | "10" | "11" => {
            dismissed_announcement_id.ok_or_else(missing_field)?
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported setup preference version",
            ));
        }
    };
    let lifecycle = SetupLifecycle::from_wire(lifecycle.ok_or_else(missing_field)?)?;
    let automatic_source_checks = automatic_source_checks.ok_or_else(missing_field)?;
    let launch_at_login = launch_at_login.ok_or_else(missing_field)?;
    let (harness_configuration_confirmed, enabled_harnesses_mask) = match version {
        "8" | "9" | "10" | "11" => (
            harness_configuration_confirmed.ok_or_else(missing_field)?,
            enabled_harnesses_mask.ok_or_else(missing_field)?,
        ),
        _ => (false, 0),
    };
    // Versions before 11 had no such setting: it starts on.
    let adopt_harness_plugins = match version {
        "11" => adopt_harness_plugins.ok_or_else(missing_field)?,
        _ => true,
    };
    Ok(SetupPreferences {
        lifecycle,
        automatic_source_checks,
        launch_at_login,
        harness_configuration_confirmed,
        enabled_harnesses_mask,
        adopt_harness_plugins,
        dismissed_announcement_id,
    })
}

fn parse_bool(value: &str) -> io::Result<bool> {
    match value {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "setup preference values must be true or false",
        )),
    }
}

fn missing_field() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "setup preferences are incomplete",
    )
}

fn save_to(path: &Path, preferences: SetupPreferences) -> io::Result<()> {
    write_atomically(
        path,
        format!(
            "version=11\nlifecycle={}\nautomatic_source_checks={}\nlaunch_at_login={}\nharness_configuration_confirmed={}\nenabled_harnesses_mask={}\nadopt_harness_plugins={}\ndismissed_announcement_id={}\n",
            preferences.lifecycle.wire_value(),
            preferences.automatic_source_checks,
            preferences.launch_at_login,
            preferences.harness_configuration_confirmed,
            preferences.enabled_harnesses_mask,
            preferences.adopt_harness_plugins,
            preferences.dismissed_announcement_id
        )
        .as_bytes(),
    )
}

/// The preference file in the per-user support directory.
///
/// # Panics
///
/// Panics in this crate's unit tests, which must pass temporary paths to the `*_to`/`*_from`
/// variants so they never touch the real user's settings.
fn preference_file_path() -> Option<PathBuf> {
    refuse_in_unit_tests();
    platform_preference_file_path()
}

/// Unit tests must never resolve the process HOME.
#[cfg(test)]
#[track_caller]
fn refuse_in_unit_tests() {
    panic!("the Kitling support directory resolves the real HOME; tests must use temporary paths");
}

#[cfg(not(test))]
const fn refuse_in_unit_tests() {}

#[cfg(target_os = "macos")]
fn platform_preference_file_path() -> Option<PathBuf> {
    env::var_os("HOME").map(|home| preference_file_path_in(Path::new(&home)))
}

#[cfg(not(target_os = "macos"))]
fn platform_preference_file_path() -> Option<PathBuf> {
    env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|directory| directory.join("kitling").join(PREFERENCE_FILE_NAME))
}

/// The preference file in the support directory under `home`, as
/// [`platform_preference_file_path`] resolves it when `home` is the process `HOME`.
#[cfg(target_os = "macos")]
pub(crate) fn preference_file_path_in(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("Kitling")
        .join(PREFERENCE_FILE_NAME)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn preference_file_path_in(home: &Path) -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map_or_else(|| home.join(".config"), PathBuf::from)
        .join("kitling")
        .join(PREFERENCE_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;
    use tempfile::tempdir;

    #[test]
    fn setup_preference_round_trip_is_app_local() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("setup");
        let preferences = SetupPreferences {
            lifecycle: SetupLifecycle::Skipped,
            automatic_source_checks: false,
            launch_at_login: true,
            harness_configuration_confirmed: true,
            enabled_harnesses_mask: 3,
            adopt_harness_plugins: false,
            dismissed_announcement_id: 3,
        };
        save_to(&path, preferences)?;
        assert_eq!(load_from(&path)?, preferences);
        Ok(())
    }

    /// Dismissed suggestions survive a restart; a missing file and a stray relative line read
    /// as nothing dismissed, and saving none leaves none.
    #[test]
    fn dismissed_project_suggestions_round_trip() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("dismissed");
        assert_eq!(
            load_dismissed_project_suggestions_from(&path),
            Vec::<PathBuf>::new()
        );
        let dismissed = vec![PathBuf::from("/work/comfy-app"), PathBuf::from("/work/api")];
        save_dismissed_project_suggestions_to(&path, &dismissed)?;
        assert_eq!(load_dismissed_project_suggestions_from(&path), dismissed);
        fs::write(&path, "/work/comfy-app\nrelative\n\n")?;
        assert_eq!(
            load_dismissed_project_suggestions_from(&path),
            vec![PathBuf::from("/work/comfy-app")]
        );
        save_dismissed_project_suggestions_to(&path, &[])?;
        assert_eq!(
            load_dismissed_project_suggestions_from(&path),
            Vec::<PathBuf>::new()
        );
        Ok(())
    }

    #[test]
    fn setup_preference_transitions_keep_flags_consistent() {
        let mut preferences = SetupPreferences::default();
        assert!(preferences.should_present_first_start());
        assert!(preferences.is_setup_unfinished());
        preferences.mark_seen();
        assert!(!preferences.should_present_first_start());
        assert!(preferences.is_setup_unfinished(), "left mid-Setup");
        preferences.mark_skipped();
        assert!(!preferences.is_setup_unfinished());
        assert_eq!(
            preferences,
            SetupPreferences {
                lifecycle: SetupLifecycle::Skipped,
                automatic_source_checks: true,
                launch_at_login: false,
                harness_configuration_confirmed: false,
                enabled_harnesses_mask: 0,
                adopt_harness_plugins: true,
                dismissed_announcement_id: 0,
            }
        );
        preferences.mark_resumed();
        assert!(!preferences.is_skipped());
        assert!(
            preferences.is_setup_unfinished(),
            "a rerun left before Done"
        );
        preferences.mark_completed();
        assert!(preferences.is_completed());
        assert!(!preferences.is_skipped());
        assert!(!preferences.is_setup_unfinished());

        preferences.set_automatic_source_checks(false);
        assert!(!preferences.automatic_source_checks);
        preferences.set_automatic_source_checks(true);
        assert!(preferences.automatic_source_checks);
        preferences.set_launch_at_login(true);
        assert!(preferences.launch_at_login);
        preferences.set_launch_at_login(false);
        assert!(!preferences.launch_at_login);
        preferences.set_harness_configuration(true, 5);
        assert!(preferences.harness_configuration_confirmed);
        assert_eq!(preferences.enabled_harnesses_mask, 5);
    }

    #[test]
    fn unsupported_or_incomplete_preferences_are_rejected() {
        assert_eq!(
            parse("version=4\n").map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
        assert_eq!(
            parse("version=6\nlifecycle=seen\n").map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn version_seven_preferences_require_explicit_harness_confirmation() -> io::Result<()> {
        let preferences = parse(
            "version=7\nlifecycle=complete\nlibrary_prompt_seen=true\nautomatic_source_checks=true\nlaunch_at_login=false\npinned_harnesses_mask=3\ndismissed_announcement_id=2\n",
        )?;

        assert!(!preferences.harness_configuration_confirmed);
        assert_eq!(preferences.enabled_harnesses_mask, 0);
        Ok(())
    }

    /// A version 8 file keeps its settings when the retired sidebar pins and Library prompt flag
    /// are read past, and is written back as version 11 without them.
    #[test]
    fn version_eight_preferences_drop_retired_fields() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("setup");
        std::fs::write(
            &path,
            "version=8\nlifecycle=complete\nlibrary_prompt_seen=true\nautomatic_source_checks=true\nlaunch_at_login=false\npinned_harnesses_mask=7\nharness_configuration_confirmed=true\nenabled_harnesses_mask=5\ndismissed_announcement_id=2\n",
        )?;
        let preferences = load_from(&path)?;
        assert!(preferences.harness_configuration_confirmed);
        assert_eq!(preferences.enabled_harnesses_mask, 5);

        save_to(&path, preferences)?;
        let saved = std::fs::read_to_string(&path)?;
        assert!(saved.starts_with("version=11\n"));
        assert!(!saved.contains("pinned_harnesses_mask"));
        assert!(!saved.contains("library_prompt_seen"));
        assert_eq!(load_from(&path)?, preferences);
        Ok(())
    }

    #[test]
    fn version_nine_preferences_still_load() -> io::Result<()> {
        let preferences = parse(
            "version=9\nlifecycle=seen\nlibrary_prompt_seen=false\nautomatic_source_checks=true\nlaunch_at_login=false\nharness_configuration_confirmed=false\nenabled_harnesses_mask=0\ndismissed_announcement_id=0\n",
        )?;
        assert!(preferences.is_setup_unfinished());
        Ok(())
    }

    /// A file from before the setting existed brings plugins in; a missing file does too, and
    /// one Kitling can't read turns it off rather than guess.
    #[test]
    fn bringing_in_harness_plugins_starts_on_and_fails_closed() -> io::Result<()> {
        let preferences = parse(
            "version=10\nlifecycle=complete\nautomatic_source_checks=true\nlaunch_at_login=false\nharness_configuration_confirmed=true\nenabled_harnesses_mask=1\ndismissed_announcement_id=0\n",
        )?;
        assert!(preferences.adopt_harness_plugins);

        let temporary = tempdir()?;
        let path = temporary.path().join("setup");
        assert!(adoption_settings_from(&path).adopt);
        let mut off = preferences;
        off.set_adopt_harness_plugins(false);
        save_to(&path, off)?;
        assert!(!adoption_settings_from(&path).adopt);
        fs::write(&path, "version=11\nlifecycle=complete\n")?;
        assert!(!adoption_settings_from(&path).adopt);
        Ok(())
    }

    #[test]
    fn agent_write_policy_defaults_to_on_and_fails_closed() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("agent-writes");
        assert_eq!(load_agent_write_policy_from(&path), AgentWritePolicy::On);
        for policy in [AgentWritePolicy::Off, AgentWritePolicy::On] {
            save_agent_write_policy_to(&path, policy)?;
            assert_eq!(load_agent_write_policy_from(&path), policy);
        }
        fs::write(&path, "everything\n")?;
        assert_eq!(load_agent_write_policy_from(&path), AgentWritePolicy::Off);
        Ok(())
    }

    /// The policy saved under a home of its own reads back there and nowhere else.
    #[cfg(target_os = "macos")]
    #[test]
    fn agent_write_policy_in_a_home_stays_in_its_support_folder()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = tempdir()?;
        let home = temporary.path();
        assert_eq!(load_agent_write_policy_in(home), AgentWritePolicy::On);
        save_agent_write_policy_in(home, AgentWritePolicy::Off)?;
        assert_eq!(load_agent_write_policy_in(home), AgentWritePolicy::Off);
        assert!(
            home.join("Library/Application Support/Kitling/agent-writes")
                .is_file()
        );
        Ok(())
    }

    #[test]
    fn agent_eval_settings_default_to_off_and_round_trip() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("agent-evals");
        assert_eq!(
            load_agent_eval_settings_from(&path),
            AgentEvalSettings {
                evals: AgentEvalPolicy::Off,
                transcripts: AgentTranscriptPolicy::Off,
                budget: AgentEvalBudget::DEFAULT,
            }
        );
        let on = AgentEvalSettings {
            evals: AgentEvalPolicy::On,
            transcripts: AgentTranscriptPolicy::On,
            budget: AgentEvalBudget {
                per_run: SpendLimit {
                    tokens: 300_000,
                    usd_cents: Some(250),
                },
                per_day: SpendLimit {
                    tokens: 1_000_000,
                    usd_cents: None,
                },
            },
        };
        for settings in [on, AgentEvalSettings::default()] {
            save_agent_eval_settings_to(&path, settings)?;
            assert_eq!(load_agent_eval_settings_from(&path), settings);
        }
        #[cfg(unix)]
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    /// A damaged file never lets agents spend or read transcripts, whatever it held before.
    #[test]
    fn a_damaged_agent_eval_settings_file_fails_closed() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("agent-evals");
        let on = AgentEvalSettings {
            evals: AgentEvalPolicy::On,
            transcripts: AgentTranscriptPolicy::On,
            budget: AgentEvalBudget::DEFAULT,
        };
        save_agent_eval_settings_to(&path, on)?;
        let saved = fs::read_to_string(&path)?;
        for damaged in [
            "on\n".to_owned(),
            saved.replace("version=1", "version=2"),
            saved.replace("run_tokens=2000000", "run_tokens=-1"),
            saved.replace("run_usd_cents=", "run_usd_cents=1.5"),
            saved.replace("evals=on", "evals=yes"),
            format!("{saved}evals=on\n"),
            format!("{saved}extra=1\n"),
            saved.replace("day_tokens=10000000\n", ""),
        ] {
            fs::write(&path, &damaged)?;
            let read = load_agent_eval_settings_from(&path);
            assert_eq!(read, AgentEvalSettings::CLOSED, "{damaged:?}");
            assert!(!read.evals_on() && !read.transcripts_on(), "{damaged:?}");
        }
        // A folder where the file should be cannot be read: off as well.
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert_eq!(
            load_agent_eval_settings_from(&path),
            AgentEvalSettings::CLOSED
        );
        Ok(())
    }

    /// Transcripts are readable only while evals are on too.
    #[test]
    fn transcripts_count_only_while_evals_are_on() {
        for (evals, transcripts, readable) in [
            (AgentEvalPolicy::Off, AgentTranscriptPolicy::Off, false),
            (AgentEvalPolicy::Off, AgentTranscriptPolicy::On, false),
            (AgentEvalPolicy::On, AgentTranscriptPolicy::Off, false),
            (AgentEvalPolicy::On, AgentTranscriptPolicy::On, true),
        ] {
            let settings = AgentEvalSettings {
                evals,
                transcripts,
                budget: AgentEvalBudget::DEFAULT,
            };
            assert_eq!(settings.transcripts_on(), readable, "{settings:?}");
        }
    }

    /// Files saved by the three-way setting read as the two-way one: `off` stays read-only, and
    /// both `propose_only` and `allow` let agents change content.
    #[test]
    fn earlier_saved_agent_write_policies_read_as_on_or_off() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("agent-writes");
        fs::create_dir_all(temporary.path().join("settings"))?;
        for (saved, expected) in [
            ("off", AgentWritePolicy::Off),
            ("off\n", AgentWritePolicy::Off),
            ("propose_only", AgentWritePolicy::On),
            ("allow\n", AgentWritePolicy::On),
            ("on", AgentWritePolicy::On),
        ] {
            fs::write(&path, saved)?;
            assert_eq!(load_agent_write_policy_from(&path), expected, "{saved:?}");
        }
        assert_eq!(AgentWritePolicy::On.as_str(), "on");
        assert_eq!(AgentWritePolicy::Off.as_str(), "off");
        Ok(())
    }

    /// The desktop and CLI may save at once: concurrent atomic writes never collide on a shared
    /// temporary name, and each leaves a complete file behind.
    #[test]
    fn concurrent_preference_writes_all_succeed() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("agent-writes");
        let writers = (0..8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    (0..40).try_for_each(|round| {
                        let policy = if (writer + round) % 2 == 0 {
                            AgentWritePolicy::Off
                        } else {
                            AgentWritePolicy::On
                        };
                        save_agent_write_policy_to(&path, policy)
                    })
                })
            })
            .collect::<Vec<_>>();
        for writer in writers {
            writer
                .join()
                .map_err(|_| io::Error::other("writer panicked"))??;
        }
        assert!(
            fs::read_to_string(&path)
                .is_ok_and(|saved| { AgentWritePolicy::parse(&saved).is_some() })
        );
        let leftovers = fs::read_dir(temporary.path().join("settings"))?.count();
        assert_eq!(leftovers, 1, "no temporary files are left behind");
        Ok(())
    }

    /// Setup preferences are replaced atomically with owner-only permissions, like the others.
    #[test]
    fn setup_preferences_are_saved_privately_and_atomically() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("settings").join("setup");
        fs::create_dir_all(temporary.path().join("settings"))?;
        fs::write(&path, "version=8\n")?;
        save_to(&path, SetupPreferences::default())?;
        assert_eq!(load_from(&path)?, SetupPreferences::default());
        #[cfg(unix)]
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(temporary.path().join("settings"))?.count(), 1);
        Ok(())
    }

    #[test]
    fn daily_update_checks_default_on_and_a_damaged_file_reads_off() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("update-checks");
        assert!(load_daily_update_checks_from(&path), "on by default");
        write_private_file(&path, b"off")?;
        assert!(!load_daily_update_checks_from(&path));
        write_private_file(&path, b"on")?;
        assert!(load_daily_update_checks_from(&path));
        write_private_file(&path, b"maybe")?;
        assert!(!load_daily_update_checks_from(&path), "unreadable is off");
        Ok(())
    }

    #[test]
    fn window_state_round_trips_and_rejects_garbage() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("window-frame");
        assert_eq!(load_window_frame_from(&path), None, "nothing saved");
        let frame = WindowFrame {
            x: -1280.5,
            y: 40.0,
            width: 1180.0,
            height: 760.25,
        };
        write_private_file(&path, frame.to_stored().as_bytes())?;
        assert_eq!(load_window_frame_from(&path), Some(frame));
        for garbage in [
            "",
            "1 2 3",
            "1 2 3 4 5",
            "1 2 3 4 junk",
            "a b c d",
            "0 0 0 600",
            "0 0 800 -1",
            "NaN 0 800 600",
            "0 0 inf 600",
            "0 0 1e9 600",
            "1e9 0 800 600",
        ] {
            write_private_file(&path, garbage.as_bytes())?;
            assert_eq!(load_window_frame_from(&path), None, "{garbage:?}");
        }
        Ok(())
    }

    /// Nothing recorded (a first install) and an empty file read as `None`; a recorded version
    /// reads back trimmed.
    #[test]
    fn the_whats_new_version_seen_reads_back() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join(WHATS_NEW_SEEN_FILE_NAME);
        assert_eq!(load_whats_new_seen_from(&path), None, "nothing recorded");
        write_private_file(&path, b" \n")?;
        assert_eq!(load_whats_new_seen_from(&path), None, "empty");
        write_private_file(&path, b"0.2.0\n")?;
        assert_eq!(load_whats_new_seen_from(&path).as_deref(), Some("0.2.0"));
        Ok(())
    }

    #[test]
    fn plugin_name_defaults_to_none_and_an_invalid_one_reads_as_none() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("plugin-name");
        assert_eq!(load_plugin_name_from(&path), None, "the default by default");
        write_private_file(&path, b"moonpay\n")?;
        assert_eq!(load_plugin_name_from(&path).as_deref(), Some("moonpay"));
        write_private_file(&path, b"../elsewhere")?;
        assert_eq!(
            load_plugin_name_from(&path),
            None,
            "never a folder nobody chose"
        );
        Ok(())
    }

    #[test]
    #[should_panic(expected = "tests must use temporary paths")]
    fn unit_tests_cannot_resolve_the_real_support_directory() {
        let _ = support_directory();
    }

    #[test]
    fn the_default_library_lives_in_the_app_data_folder() {
        let home = Path::new("/Users/someone");
        #[cfg(target_os = "macos")]
        assert_eq!(
            default_library_for(Some(home), None),
            Some(PathBuf::from(
                "/Users/someone/Library/Application Support/Kitling/Library"
            ))
        );
        #[cfg(not(target_os = "macos"))]
        {
            assert_eq!(
                default_library_for(Some(home), None),
                Some(PathBuf::from("/Users/someone/.local/share/kitling/library"))
            );
            assert_eq!(
                default_library_for(Some(home), Some(Path::new("/data"))),
                Some(PathBuf::from("/data/kitling/library"))
            );
        }
        assert_eq!(default_library_for(None, None), None);
    }

    /// A Library in a folder a sync service mirrors is refused; the app data folder is not one.
    #[test]
    fn synced_folders_are_told_apart_from_the_app_data_folder() {
        let home = Path::new("/Users/someone");
        for synced in [
            "/Users/someone/Library/Mobile Documents/com~apple~CloudDocs/Kitling",
            "/Users/someone/Library/CloudStorage/Dropbox/Kitling",
            "/Users/someone/Library/CloudStorage/GoogleDrive-someone@example.com/My Drive",
            "/Users/someone/Dropbox/Kitling",
        ] {
            assert!(is_synced_folder_in(Path::new(synced), home), "{synced}");
        }
        for local in [
            "/Users/someone/Library/Application Support/Kitling/Library",
            "/Users/someone/Documents/Kitling",
            "/Users/someone/DropboxNotes/Kitling",
            "/Users/other/Dropbox/Kitling",
        ] {
            assert!(!is_synced_folder_in(Path::new(local), home), "{local}");
        }
    }
}
