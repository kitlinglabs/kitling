//! Persisted per-user preferences a Kitling runtime reads before it opens a Library.
//!
//! They cover which Harnesses automatic delivery may write to, whether agent callers may change
//! the Library, and whether they may run evals and on what budget. It also says where the
//! Library on this Mac lives.
//!
//! The desktop setup flow owns the remaining lifecycle fields; they share one file so a single
//! atomic write keeps every setup choice consistent.

use domain::harness::HarnessId;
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
    Off,
    #[default]
    On,
}

impl AgentWritePolicy {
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AgentEvalPolicy {
    #[default]
    Off,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendLimit {
    pub tokens: u64,
    pub usd_cents: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentEvalBudget {
    pub per_run: SpendLimit,
    pub per_day: SpendLimit,
}

impl AgentEvalBudget {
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
    const CLOSED: Self = Self {
        evals: AgentEvalPolicy::Off,
        transcripts: AgentTranscriptPolicy::Off,
        budget: AgentEvalBudget::DEFAULT,
    };

    #[must_use]
    pub fn evals_on(self) -> bool {
        self.evals == AgentEvalPolicy::On
    }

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

pub fn save_agent_eval_settings(settings: AgentEvalSettings) -> Result<(), PreferenceError> {
    save_setting(AGENT_EVALS_FILE_NAME, |path| {
        save_agent_eval_settings_to(path, settings)
    })
}

fn save_setting(
    name: &str,
    write: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), PreferenceError> {
    let path = settings_file(name)?;
    let written = write(&path);
    written_to(path, written)
}

fn settings_file(name: &str) -> Result<PathBuf, PreferenceError> {
    preference_file_path()
        .map(|path| path.with_file_name(name))
        .ok_or(PreferenceError::NoSettingsFolder)
}

fn written_to(path: PathBuf, written: io::Result<()>) -> Result<(), PreferenceError> {
    written.map_err(|source| PreferenceError::Write { path, source })
}

fn save_agent_eval_settings_to(path: &Path, settings: AgentEvalSettings) -> io::Result<()> {
    write_private_file(path, settings.to_file().as_bytes())
}

#[must_use]
pub fn support_directory() -> Option<PathBuf> {
    preference_file_path().and_then(|path| path.parent().map(Path::to_path_buf))
}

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

pub fn save_agent_write_policy_in(
    home: &Path,
    policy: AgentWritePolicy,
) -> Result<(), PreferenceError> {
    let path = preference_file_path_in(home).with_file_name(AGENT_WRITES_FILE_NAME);
    let written = save_agent_write_policy_to(&path, policy);
    written_to(path, written)
}

#[must_use]
fn load_agent_write_policy_from(path: &Path) -> AgentWritePolicy {
    match fs::read_to_string(path) {
        Ok(value) => AgentWritePolicy::parse(&value).unwrap_or(AgentWritePolicy::Off),
        Err(error) if error.kind() == io::ErrorKind::NotFound => AgentWritePolicy::default(),
        Err(_) => AgentWritePolicy::Off,
    }
}

pub fn save_agent_write_policy(policy: AgentWritePolicy) -> Result<(), PreferenceError> {
    save_setting(AGENT_WRITES_FILE_NAME, |path| {
        save_agent_write_policy_to(path, policy)
    })
}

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

pub fn save_daily_update_checks(enabled: bool) -> Result<(), PreferenceError> {
    save_setting(DAILY_UPDATE_CHECKS_FILE_NAME, |path| {
        write_private_file(path, if enabled { b"on" } else { b"off" })
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowFrame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl WindowFrame {
    const MAX_SIDE: f32 = 100_000.0;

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

    #[must_use]
    pub fn to_stored(self) -> String {
        format!("{} {} {} {}", self.x, self.y, self.width, self.height)
    }
}

#[must_use]
pub fn load_window_frame() -> Option<WindowFrame> {
    load_window_frame_from(&preference_file_path()?.with_file_name(WINDOW_FRAME_FILE_NAME))
}

fn load_window_frame_from(path: &Path) -> Option<WindowFrame> {
    WindowFrame::parse(&fs::read_to_string(path).ok()?)
}

pub fn save_window_frame(frame: WindowFrame) -> Result<(), PreferenceError> {
    save_setting(WINDOW_FRAME_FILE_NAME, |path| {
        write_private_file(path, frame.to_stored().as_bytes())
    })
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

pub fn save_whats_new_seen(version: &str) -> Result<(), PreferenceError> {
    save_setting(WHATS_NEW_SEEN_FILE_NAME, |path| {
        write_private_file(path, version.as_bytes())
    })
}

/// Kitling's prefix as the user chose it (Settings → Harnesses, "Prefix"), which is also its
/// plugin's name in Claude Code, or `None` for the default `kitling`.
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

pub fn save_plugin_name(name: Option<&str>) -> Result<(), PreferenceError> {
    save_setting(PLUGIN_NAME_FILE_NAME, |path| {
        name.map_or_else(
            || match fs::remove_file(path) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            },
            |name| write_private_file(path, name.as_bytes()),
        )
    })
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

fn load_dismissed_project_suggestions_from(path: &Path) -> Vec<PathBuf> {
    fs::read_to_string(path).map_or_default(|text| {
        text.lines()
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .collect()
    })
}

pub fn save_dismissed_project_suggestions(paths: &[PathBuf]) -> Result<(), PreferenceError> {
    save_setting(DISMISSED_SUGGESTIONS_FILE_NAME, |path| {
        save_dismissed_project_suggestions_to(path, paths)
    })
}

fn save_dismissed_project_suggestions_to(path: &Path, paths: &[PathBuf]) -> io::Result<()> {
    let lines = paths
        .iter()
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    write_private_file(path, lines.join("\n").as_bytes())
}

pub fn check_plugin_name(name: &str) -> Result<(), engine::plugin_name::PluginNameProblem> {
    harnesses::kitling_plugin::check_plugin_name(&process_harness_environment(), name)
}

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

/// The Setup step the person was on, so a Setup left unfinished reopens there.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SavedSetupStep {
    #[default]
    Tools,
    Sources,
    Agents,
    Ready,
}

impl SavedSetupStep {
    const fn wire_value(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Sources => "sources",
            Self::Agents => "agents",
            Self::Ready => "ready",
        }
    }

    fn from_wire(value: &str) -> io::Result<Self> {
        match value {
            "tools" => Ok(Self::Tools),
            "sources" => Ok(Self::Sources),
            "agents" => Ok(Self::Agents),
            "ready" => Ok(Self::Ready),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unknown setup step",
            )),
        }
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent setting, one line of the file"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SetupPreferences {
    pub lifecycle: SetupLifecycle,
    pub automatic_source_checks: bool,
    pub launch_at_login: bool,
    pub harness_configuration_confirmed: bool,
    pub enabled_harnesses_mask: u16,
    /// The built-in harnesses Setup has offered, in `enabled_harnesses_mask`'s bits. Only ever
    /// grows ([`SetupPreferences::record_offered_harnesses`]).
    offered_harnesses_mask: u16,
    pub adopt_harness_plugins: bool,
    dismissed_announcement_id: u32,
    /// Where an unfinished Setup reopens; back at Tools once Setup is done, skipped or opened
    /// again.
    setup_step: SavedSetupStep,
}

impl Default for SetupPreferences {
    fn default() -> Self {
        Self {
            lifecycle: SetupLifecycle::Unseen,
            automatic_source_checks: true,
            launch_at_login: false,
            harness_configuration_confirmed: false,
            enabled_harnesses_mask: 0,
            offered_harnesses_mask: 0,
            adopt_harness_plugins: true,
            dismissed_announcement_id: 0,
            setup_step: SavedSetupStep::Tools,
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
        self.setup_step = SavedSetupStep::Tools;
    }

    pub const fn mark_resumed(&mut self) {
        self.lifecycle = SetupLifecycle::Seen;
    }

    pub const fn mark_completed(&mut self) {
        self.lifecycle = SetupLifecycle::Complete;
        self.setup_step = SavedSetupStep::Tools;
    }

    #[must_use]
    pub const fn setup_step(self) -> SavedSetupStep {
        self.setup_step
    }

    pub const fn set_setup_step(&mut self, step: SavedSetupStep) {
        self.setup_step = step;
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

    #[must_use]
    pub const fn offered_harnesses_mask(self) -> u16 {
        self.offered_harnesses_mask
    }

    /// The built-in harnesses Setup has offered the person.
    #[must_use]
    pub fn offered_harnesses(self) -> Vec<HarnessId> {
        engine::harness_catalog::harnesses_from_mask(self.offered_harnesses_mask)
    }

    /// Adds the harnesses in `offered_mask` to those offered; an offer is never forgotten.
    pub const fn record_offered_harnesses(&mut self, offered_mask: u16) {
        self.offered_harnesses_mask |= offered_mask;
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PreferenceError {
    #[error("the saved Kitling preferences at {} are unreadable: {source}", .path.display())]
    Unreadable {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("Kitling couldn't find a local settings folder")]
    NoSettingsFolder,
    #[error("couldn't write the Kitling preference {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// The Harness enablement automatic delivery must honor.
///
/// A saved preference is authoritative: an unconfirmed preference enables no Harness and a
/// confirmed one enables exactly its mask. When no preference was ever saved the runtime falls
/// back to the unconfirmed default, which enables none. It never widens to every Harness.
pub fn load_harness_configuration() -> Result<HarnessConfiguration, PreferenceError> {
    preference_file_path().map_or_else(
        || Ok(HarnessConfiguration::default()),
        |path| load_harness_configuration_from(&path),
    )
}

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdoptionSettings {
    pub adopt: bool,
    pub automatic_checks: bool,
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

pub fn save(preferences: SetupPreferences) -> Result<(), PreferenceError> {
    let path = preference_file_path().ok_or(PreferenceError::NoSettingsFolder)?;
    let written = save_to(&path, preferences);
    written_to(path, written)
}

/// Saves `preferences` in the support directory under `home`: the file [`save`] writes when
/// `home` is the process `HOME`. A sandbox with a home of its own (an eval trial's) saves there.
pub fn save_in(home: &Path, preferences: SetupPreferences) -> Result<(), PreferenceError> {
    let path = preference_file_path_in(home);
    let written = save_to(&path, preferences);
    written_to(path, written)
}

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

fn write_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut line = contents.to_vec();
    line.push(b'\n');
    write_atomically(path, &line)
}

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
    let mut offered_harnesses_mask = None;
    let mut dismissed_announcement_id = None;
    let mut adopt_harness_plugins = None;
    let mut setup_step = None;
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
            "enabled_harnesses_mask" => enabled_harnesses_mask = Some(parse_mask(value)?),
            "offered_harnesses_mask" => offered_harnesses_mask = Some(parse_mask(value)?),
            "setup_step" => setup_step = Some(SavedSetupStep::from_wire(value)?),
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
        "6" | "7" | "8" | "9" | "10" | "11" | "12" | "13" => {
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
        "8" | "9" | "10" | "11" | "12" | "13" => (
            harness_configuration_confirmed.ok_or_else(missing_field)?,
            enabled_harnesses_mask.ok_or_else(missing_field)?,
        ),
        _ => (false, 0),
    };
    // Versions before 11 had no such setting: it starts on.
    let adopt_harness_plugins = match version {
        "11" | "12" | "13" => adopt_harness_plugins.ok_or_else(missing_field)?,
        _ => true,
    };
    // Versions before 12 recorded no offers: nothing counts as offered.
    let offered_harnesses_mask = match version {
        "12" | "13" => offered_harnesses_mask.ok_or_else(missing_field)?,
        _ => 0,
    };
    // Versions before 13 did not save the step: an unfinished Setup starts at Tools.
    let setup_step = match version {
        "13" => setup_step.ok_or_else(missing_field)?,
        _ => SavedSetupStep::Tools,
    };
    Ok(SetupPreferences {
        lifecycle,
        automatic_source_checks,
        launch_at_login,
        harness_configuration_confirmed,
        enabled_harnesses_mask,
        offered_harnesses_mask,
        adopt_harness_plugins,
        dismissed_announcement_id,
        setup_step,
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

fn parse_mask(value: &str) -> io::Result<u16> {
    value.parse::<u16>().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "a harness mask must be an unsigned integer",
        )
    })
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
            "version=13\nlifecycle={}\nautomatic_source_checks={}\nlaunch_at_login={}\nharness_configuration_confirmed={}\nenabled_harnesses_mask={}\noffered_harnesses_mask={}\nadopt_harness_plugins={}\ndismissed_announcement_id={}\nsetup_step={}\n",
            preferences.lifecycle.wire_value(),
            preferences.automatic_source_checks,
            preferences.launch_at_login,
            preferences.harness_configuration_confirmed,
            preferences.enabled_harnesses_mask,
            preferences.offered_harnesses_mask,
            preferences.adopt_harness_plugins,
            preferences.dismissed_announcement_id,
            preferences.setup_step.wire_value()
        )
        .as_bytes(),
    )
}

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
    use crate::test_support::TestResult;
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
            offered_harnesses_mask: 7,
            adopt_harness_plugins: false,
            dismissed_announcement_id: 3,
            setup_step: SavedSetupStep::Agents,
        };
        save_to(&path, preferences)?;
        assert_eq!(load_from(&path)?, preferences);
        Ok(())
    }

    #[test]
    fn the_setup_step_round_trips_and_defaults_to_tools() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("setup");
        for step in [
            SavedSetupStep::Tools,
            SavedSetupStep::Sources,
            SavedSetupStep::Agents,
            SavedSetupStep::Ready,
        ] {
            let mut preferences = SetupPreferences::default();
            preferences.mark_seen();
            preferences.set_setup_step(step);
            save_to(&path, preferences)?;
            let saved = std::fs::read_to_string(&path)?;
            assert!(saved.starts_with("version=13\n"), "{saved}");
            assert!(
                saved.ends_with(&format!("\nsetup_step={}\n", step.wire_value())),
                "{saved}"
            );
            assert_eq!(load_from(&path)?.setup_step(), step);
        }
        let twelve = parse(
            "version=12\nlifecycle=seen\nautomatic_source_checks=true\nlaunch_at_login=false\n\
             harness_configuration_confirmed=true\nenabled_harnesses_mask=1\n\
             offered_harnesses_mask=1\nadopt_harness_plugins=true\ndismissed_announcement_id=0\n",
        )?;
        assert_eq!(twelve.setup_step(), SavedSetupStep::Tools);
        assert!(twelve.is_setup_unfinished());
        Ok(())
    }

    #[test]
    fn finishing_setup_resets_its_step() {
        for finish in [
            SetupPreferences::mark_completed,
            SetupPreferences::mark_skipped,
        ] {
            let mut preferences = SetupPreferences::default();
            preferences.set_setup_step(SavedSetupStep::Agents);
            finish(&mut preferences);
            assert_eq!(preferences.setup_step(), SavedSetupStep::Tools);
        }
    }

    #[test]
    fn a_version_thirteen_file_needs_its_step() {
        assert_eq!(
            parse(
                "version=13\nlifecycle=seen\nautomatic_source_checks=true\nlaunch_at_login=false\n\
                 harness_configuration_confirmed=true\nenabled_harnesses_mask=1\n\
                 offered_harnesses_mask=1\nadopt_harness_plugins=true\ndismissed_announcement_id=0\n",
            )
            .map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn offered_harnesses_round_trip() -> io::Result<()> {
        let temporary = tempdir()?;
        let path = temporary.path().join("setup");
        let mut preferences = SetupPreferences::default();
        preferences.record_offered_harnesses(engine::harness_catalog::harnesses_to_mask([
            HarnessId::ClaudeCode,
            HarnessId::Gemini,
        ]));
        save_to(&path, preferences)?;
        let saved = std::fs::read_to_string(&path)?;
        assert!(saved.starts_with("version=13\n"), "{saved}");
        assert!(saved.contains("\noffered_harnesses_mask=65\n"), "{saved}");
        let loaded = load_from(&path)?;
        assert_eq!(loaded, preferences);
        assert_eq!(
            loaded.offered_harnesses(),
            [HarnessId::ClaudeCode, HarnessId::Gemini]
        );
        Ok(())
    }

    #[test]
    fn a_version_eleven_file_has_offered_nothing() -> io::Result<()> {
        let preferences = parse(
            "version=11\nlifecycle=complete\nautomatic_source_checks=false\nlaunch_at_login=false\n\
             harness_configuration_confirmed=true\nenabled_harnesses_mask=3\n\
             adopt_harness_plugins=true\ndismissed_announcement_id=0\n",
        )?;
        let mut expected = SetupPreferences::default();
        expected.mark_completed();
        expected.set_automatic_source_checks(false);
        expected.set_harness_configuration(true, 3);
        assert_eq!(preferences, expected);
        assert_eq!(preferences.offered_harnesses_mask(), 0);
        Ok(())
    }

    #[test]
    fn a_version_twelve_file_needs_its_offered_harnesses() {
        assert_eq!(
            parse(
                "version=12\nlifecycle=complete\nautomatic_source_checks=true\nlaunch_at_login=false\n\
                 harness_configuration_confirmed=true\nenabled_harnesses_mask=3\n\
                 adopt_harness_plugins=true\ndismissed_announcement_id=0\n",
            )
            .map_err(|error| error.kind()),
            Err(io::ErrorKind::InvalidData)
        );
    }

    #[test]
    fn offered_harnesses_are_never_forgotten() {
        let mut preferences = SetupPreferences::default();
        // (recorded now) => offered so far
        for (recorded, offered) in [
            (0b0011, 0b0011),
            (0b0100, 0b0111),
            (0, 0b0111),
            (0b0001, 0b0111),
        ] {
            preferences.record_offered_harnesses(recorded);
            assert_eq!(
                preferences.offered_harnesses_mask(),
                offered,
                "after recording {recorded:#06b}"
            );
        }
    }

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
                offered_harnesses_mask: 0,
                adopt_harness_plugins: true,
                dismissed_announcement_id: 0,
                setup_step: SavedSetupStep::Tools,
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
        assert!(saved.starts_with("version=13\n"));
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

    #[cfg(target_os = "macos")]
    #[test]
    fn agent_write_policy_in_a_home_stays_in_its_support_folder() -> TestResult {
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

    /// The desktop and CLI may save at once.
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
