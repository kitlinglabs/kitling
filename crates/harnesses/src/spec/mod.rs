//! Declarative harness specifications.
//!
//! A [`HarnessSpec`] captures everything Kitling needs to know about one native harness as
//! plain data: where its roots live (with environment overrides), which discovery layouts it
//! reads, where each resource kind is installed, how frontmatter and invocation policy map onto
//! native fields, which supplemental files it owns, which resource kinds it supports, and how it
//! treats symbolic links. Formats that genuinely need code are delegated by id to a
//! [`FormatCodec`](codec::FormatCodec).
//!
//! The built-in harnesses are embedded TOML files under `spec/builtin/` and are loaded with
//! the same parser and validator that [`load_user_specs`] applies to user files, so a user spec
//! is exactly as expressive as a built-in one.
//!
//! User specs name a `custom:` Harness id (for example `id = "custom:my-harness"`). The desktop
//! app loads them from `~/Library/Application Support/Kitling/harnesses/*.toml` into a
//! [`registry::HarnessRegistry`] at startup; every per-Harness decision reads that registry.
//!
//! # Format
//!
//! Path templates are relative, use `/`, and may contain `{slug}`; they never contain `..` or an
//! absolute prefix. Root candidates are `~` / `~/<path>` (home-relative) or `$VAR` /
//! `$VAR/<path>` (environment-relative); the first candidate that resolves wins and `env`
//! overrides them all. Layout paths are relative to the discovered root (after an optional
//! project `prefix`); `.` is that root and `{parent}` its parent directory. Field `value`s are
//! templates escaped by the codec, while `raw` values are inserted verbatim. Available
//! placeholders: `{slug}`, `{slug_snake}`, `{name}`, `{description}`, `{instructions}`,
//! `{content}` and `{allow_model_invocation}`.
//!
//! ```toml
//! id = "example"
//! name = "Example"
//! kinds = ["skill", "instruction"]
//!
//! [roots.config]
//! env = "EXAMPLE_HOME"
//! default = ["~/.example"]
//!
//! [user]
//! discover = [{ root = "config" }]
//! watch = [{ root = "config" }]
//! default_layout = "native"
//!
//! [[user.targets]]
//! identity = "user"
//! root = "config"
//!
//! [project]
//! config_dirs = [".example"]
//! removal_roots = [".example"]
//! layouts = [{ layout = "native", prefix = ".example" }]
//!
//! [layouts.native]
//! skills = "skills"
//! instruction_roots = ["."]
//! instruction_files = ["AGENTS.md"]
//!
//! [skill]
//! paths = { user = "skills/{slug}", project = ".example/skills/{slug}" }
//!
//! [instruction]
//! paths = { user = "AGENTS.md", project = "AGENTS.md" }
//!
//! [invocation.model]
//! key = "disable-model-invocation"
//! denied = "true"
//! ```
#![expect(
    clippy::empty_enums,
    reason = "serde's `Deserialize` derive for `HeadlessAuth` generates an empty helper enum"
)]

pub mod codec;
pub mod mcp_client;
pub(crate) mod policy;
pub mod registry;
pub(crate) mod resolve;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use domain::{
    harness::HarnessId,
    resource::{Compatibility, RepresentationFormat, ResourceKind},
};
use serde::Deserialize;

use crate::runtime::{RuntimeProbeFormat, RuntimeProbeSpec};
use registry::HarnessRegistry;

pub(crate) mod validation;

pub const PRIMARY_ROOT: &str = "config";
pub const HOME_ROOT: &str = "home";
pub const PLUGIN_ROOT: &str = "plugin";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HarnessSpec {
    pub id: String,
    pub name: String,
    /// The `https` page where the harness's maker says how to install it. Kitling links to it
    /// for a harness not on this Mac and never runs an installer itself. `None`: no link.
    #[serde(default)]
    pub install_url: Option<String>,
    /// A built-in that gets only Skills (no Agents, Commands or Instructions). Settings lists it
    /// under "More AI harnesses (skills only)", and one detected on this Mac is never turned on
    /// by itself: it waits for Turn on (`HarnessId::is_skills_only`, which a spec test keeps
    /// equal to this flag).
    #[serde(default)]
    pub skills_only: bool,
    /// What a person types in the harness to run a delivered Skill by hand: `{slug}` is the
    /// Skill's name, `{plugin}` the name of Kitling's plugin. `None`: the harness runs a Skill
    /// only when its model chooses it.
    #[serde(default)]
    pub skill_command: Option<String>,
    pub kinds: Vec<ResourceKind>,
    #[serde(default)]
    pub roots: BTreeMap<String, RootSpec>,
    pub user: UserSpec,
    pub project: ProjectSpec,
    #[serde(default)]
    pub layouts: BTreeMap<String, LayoutSpec>,
    pub skill: Option<SkillSpec>,
    pub agent: Option<AgentSpec>,
    pub command: Option<CommandSpec>,
    pub instruction: Option<InstructionSpec>,
    #[serde(default)]
    pub invocation: InvocationSpec,
    /// Symlink and linked-delivery behaviour.
    #[serde(default)]
    pub delivery: DeliverySpec,
    #[serde(default)]
    pub runtime: Vec<RuntimeDescriptorSpec>,
    #[serde(default)]
    pub usage: Vec<UsageSourceSpec>,
    /// Where the harness records its installed and enabled plugins, read by a registered
    /// reader (sources plan, Phase 8). `None`: Kitling never treats a Target as provided by a
    /// plugin.
    #[serde(default)]
    pub plugins: Option<PluginsSpec>,
    /// How Kitling runs the harness headless for an eval trial.
    /// `None`: the harness can't be evaluated.
    #[serde(default)]
    pub headless: Option<HeadlessSpec>,
    /// Plugins Kitling only counts. `None`: every plugin the harness has is read, or it has none.
    #[serde(default)]
    pub unread_plugins: Option<UnreadPluginsSpec>,
    /// How Settings › Agents connects the harness to `kitling mcp`.
    /// `None`: Kitling shows no MCP setup for it.
    #[serde(default)]
    pub mcp_client: Option<mcp_client::McpClientSpec>,
    /// How Kitling detects whether this harness is actually installed on this Mac (pure `stat`
    /// checks; never runs a binary). Empty for custom specs, which fall back to checking whether
    /// the `config` root directory exists.
    #[serde(default)]
    pub detect: DetectSpec,
}

/// Strict install-detection signals for a harness (pure `stat` checks; never runs a binary).
///
/// When all lists are empty (custom user harnesses that only declare a skills folder), Kitling
/// falls back to checking whether the primary `config` root directory exists.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DetectSpec {
    /// Executable names to locate on `PATH` and standard installer folders.
    #[serde(default)]
    pub commands: Vec<String>,
    /// macOS `.app` bundle names under `/Applications` or `~/Applications`.
    #[serde(default)]
    pub apps: Vec<String>,
    /// VS Code / Cursor extension directory prefixes under `~/.vscode/extensions`,
    /// `~/.vscode-insiders/extensions`, and `~/.cursor/extensions`.
    #[serde(default)]
    pub extensions: Vec<String>,
}

impl DetectSpec {
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.apps.is_empty() && self.extensions.is_empty()
    }
}

/// How a harness runs one prompt headless: its command, arguments, isolation and login.
///
/// Trial arguments may hold placeholders the runner fills: `{model}`, `{workspace}`, `{plugin}`
/// (the trial home's Kitling plugin folder), `{skill}` (the delivered skill folder) and
/// `{budget_usd}`. Nothing from a case is ever placed in an argument other than the prompt.
///
/// ```toml
/// [headless]
/// command = "codex"
/// transport = { kind = "print", format = "codex-exec-jsonl" }
/// args = ["exec", "--json"]
/// sandbox = ["-s", "workspace-write"]
/// isolate_env = { CODEX_HOME = "config", HOME = "home" }
/// auth = { kind = "link-file", files = ["auth.json"] }
/// ```
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HeadlessSpec {
    pub command: String,
    #[serde(default = "default_version_args")]
    pub version_args: Vec<String>,
    pub transport: HeadlessTransport,
    pub args: Vec<String>,
    #[serde(default)]
    pub model_args: Vec<String>,
    #[serde(default)]
    pub model_catalog: Option<ModelCatalogSpec>,
    #[serde(default)]
    pub effort_args: Vec<String>,
    /// The effort levels the harness takes for `{effort}`, lowest first, offered for a model its
    /// catalog doesn't describe. Empty: the harness takes no effort.
    #[serde(default)]
    pub effort_levels: Vec<String>,
    #[serde(default)]
    pub workspace_args: Vec<String>,
    #[serde(default)]
    pub delivery_args: Vec<String>,
    #[serde(default)]
    pub budget_args: Vec<String>,
    /// Arguments that cap a trigger trial's turns, with `{max_turns}`, for a harness that has a
    /// cap. Task trials never pass them.
    #[serde(default)]
    pub turn_args: Vec<String>,
    #[serde(default)]
    pub sandbox: Vec<String>,
    #[serde(default)]
    pub isolate_env: BTreeMap<String, IsolatedPath>,
    pub auth: HeadlessAuth,
    #[serde(default)]
    pub min_version: Option<String>,
    #[serde(default)]
    pub subcommand: Vec<String>,
    #[serde(default)]
    pub login_errors: Vec<String>,
    /// Lowercase phrases the harness says when it doesn't know the model it was asked to run
    /// on. A trial whose turn didn't end normally and whose error or stderr holds one is "the
    /// harness doesn't know the model", and the run stops there.
    #[serde(default)]
    pub model_errors: Vec<String>,
    /// Lowercase phrases the harness says when a usage or rate limit refused the trial. A trial
    /// whose turn didn't end normally and whose error or stderr holds one isn't a result: the run
    /// pauses until the limit resets and runs it again.
    #[serde(default)]
    pub limit_errors: Vec<String>,
    /// Arguments that ask the harness whether it is signed in, exiting 0 when it is. A run paused
    /// because the harness signed out checks this at a slow interval and resumes once it passes.
    /// Empty: the harness has no such check, so the paused trial is tried again instead.
    #[serde(default)]
    pub login_check_args: Vec<String>,
    /// Arguments for a one-shot, read-only question with no tools whose answer follows a JSON
    /// schema (model judges, drafted tests), with `{model}` and `{schema}`; the prompt follows
    /// `--`. Empty: the harness answers no such question.
    #[serde(default)]
    pub helper_args: Vec<String>,
}

fn default_version_args() -> Vec<String> {
    vec!["--version".to_owned()]
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HeadlessTransport {
    Print {
        format: PrintFormat,
        #[serde(default)]
        prompt: PromptPlacement,
    },
    Acp {
        #[serde(default)]
        auth_method: Option<String>,
    },
}

/// The command that prints a harness's own model catalog: `command` with `args`, `stdin`
/// written as one line and then closed (none: stdin is null), and its output read as `kind`.
///
/// ```toml
/// model_catalog = { kind = "codex-debug-models", args = ["debug", "models"] }
/// ```
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalogSpec {
    pub kind: ModelCatalogKind,
    pub args: Vec<String>,
    #[serde(default)]
    pub stdin: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelCatalogKind {
    ClaudeInitialize,
    CodexDebugModels,
    AgyModels,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PrintFormat {
    ClaudeStreamJson,
    CodexExecJsonl,
    PiJson,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PromptPlacement {
    /// As the last argument, after `--`, so it is never read as an option.
    #[default]
    Argument,
    /// As the last argument, for a harness that refuses `--` (Pi). A prompt that starts with
    /// `-` would read as an option, so the runner refuses it rather than pass it.
    BareArgument,
    Stdin,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum IsolatedPath {
    Home,
    Config,
    XdgConfig,
}

impl IsolatedPath {
    #[must_use]
    pub fn in_trial(self, home: &Path, configuration: &Path) -> std::path::PathBuf {
        match self {
            Self::Home => home.to_path_buf(),
            Self::Config => configuration.to_path_buf(),
            Self::XdgConfig => home.join(".config"),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HeadlessAuth {
    /// The harness reads its own login (for Claude Code on macOS, the Keychain entry of its
    /// default configuration folder); the configuration folder is not moved. A struct variant,
    /// so a stray `files` or `vars` is refused rather than ignored.
    Inherit {},
    LinkFile {
        files: Vec<String>,
    },
    EnvKey {
        vars: Vec<String>,
    },
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RootSpec {
    pub env: Option<String>,
    #[serde(default)]
    pub default: Vec<String>,
    /// Folders below this root that the harness itself manages (Claude Code's
    /// `skills/synced`, Codex's bundled `skills/.system`). Kitling never adopts, moves, removes,
    /// or delivers into anything inside them.
    #[serde(default)]
    pub managed: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserSpec {
    #[serde(default = "default_true")]
    pub require_primary_dir: bool,
    #[serde(default = "default_true")]
    pub dedupe: bool,
    pub discover: Vec<RootRef>,
    pub watch: Vec<RootRef>,
    #[serde(default)]
    pub layouts: Vec<UserLayoutRef>,
    pub default_layout: String,
    pub targets: Vec<UserTargetSpec>,
    #[serde(default)]
    pub plugin: Option<UserPluginSpec>,
}

/// A plugin folder Kitling owns inside the `config` root.
///
/// User Targets install Skills, Agents and Commands into it by naming the reserved
/// [`PLUGIN_ROOT`] in `install`; its manifest makes the harness load it (Claude Code's
/// skills-directory plugins).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserPluginSpec {
    pub path: String,
    pub name: String,
    pub manifest: String,
}

impl KindRoots {
    #[must_use]
    pub const fn for_kind(&self, kind: ResourceKind) -> Option<&String> {
        match kind {
            ResourceKind::Skill => self.skill.as_ref(),
            ResourceKind::Agent => self.agent.as_ref(),
            ResourceKind::Command => self.command.as_ref(),
            ResourceKind::Instruction => self.instruction.as_ref(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RootRef {
    pub root: String,
    /// Include only when the root is an existing directory.
    #[serde(default)]
    pub require_dir: bool,
    /// Include only when the primary root is an existing directory.
    #[serde(default)]
    pub when_primary_dir: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserLayoutRef {
    pub root: Option<String>,
    pub dir_name: Option<String>,
    pub layout: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserTargetSpec {
    pub identity: String,
    pub label_suffix: Option<String>,
    pub root: String,
    pub kinds: Option<Vec<ResourceKind>>,
    #[serde(default)]
    pub install: KindRoots,
    #[serde(default)]
    pub require_dir: bool,
    #[serde(default)]
    pub require_primary_dir: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KindRoots {
    pub skill: Option<String>,
    pub agent: Option<String>,
    pub command: Option<String>,
    pub instruction: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectSpec {
    pub config_dirs: Vec<String>,
    pub removal_roots: Vec<String>,
    pub layouts: Vec<ProjectLayoutRef>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectLayoutRef {
    pub layout: String,
    pub prefix: Option<String>,
    /// When set and this project-relative directory is missing, `otherwise` is used instead.
    pub require_dir: Option<String>,
    pub otherwise: Option<String>,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors independent TOML layout switches"
)]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LayoutSpec {
    #[serde(default = "default_dot")]
    pub base: String,
    #[serde(default = "default_skills")]
    pub skills: String,
    #[serde(default)]
    pub additional_skills: Vec<String>,
    pub agents: Option<String>,
    pub commands: Option<String>,
    #[serde(default)]
    pub instruction_roots: Vec<String>,
    #[serde(default)]
    pub instruction_files: Vec<String>,
    #[serde(default)]
    pub first_instruction_file_only: bool,
    #[serde(default)]
    pub direct_child_skills: bool,
    #[serde(default)]
    pub root_markdown_skills: bool,
    #[serde(default)]
    pub skip_system_skills: bool,
    #[serde(default)]
    pub scan_agents: bool,
    #[serde(default)]
    pub scan_commands: bool,
    #[serde(default = "default_portable")]
    pub agent_format: RepresentationFormat,
    pub command_format: Option<RepresentationFormat>,
    #[serde(default = "default_md")]
    pub agent_extension: String,
    #[serde(default = "default_md")]
    pub command_extension: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScopePaths {
    pub user: String,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SkillSpec {
    #[serde(default = "default_markdown_codec")]
    pub codec: String,
    pub paths: ScopePaths,
    #[serde(default)]
    pub supplemental: Vec<SupplementalSpec>,
    #[serde(default)]
    pub capability_fields: Vec<String>,
    #[serde(default)]
    pub capability_files: Vec<CapabilityFileSpec>,
    pub description_limit: Option<usize>,
    /// Other Harnesses (by id) that also read this Harness's user skills folder. Delivery into
    /// that folder renders every reader's invocation fields too, so each reads the Skill the same
    /// way, and Settings says a reader turned off still gets the Skills written there.
    #[serde(default)]
    pub user_readers: Vec<HarnessId>,
    /// Other Harnesses (by id) that also read this Harness's project skills folder (for example
    /// `.agents/skills` or `.claude/skills`). Those harnesses step aside at project scope while
    /// this folder holds the Skill, avoiding redundant dotfolders inside repositories.
    #[serde(default)]
    pub project_readers: Vec<HarnessId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapabilityFileSpec {
    pub path: String,
    pub keys: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum CreatePolicy {
    Always,
    Never,
    ModelInvocationDenied,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SupplementalSpec {
    pub path: String,
    pub codec: String,
    pub media_type: String,
    pub create_if_missing: CreatePolicy,
    pub fields: Vec<FieldTemplate>,
    pub model_invocation_key: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FieldTemplate {
    pub key: String,
    pub value: Option<String>,
    pub raw: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    pub codec: String,
    pub native_format: RepresentationFormat,
    pub media_type: String,
    pub paths: ScopePaths,
    #[serde(default)]
    pub fields: Vec<FieldTemplate>,
    pub body: Option<String>,
    #[serde(default = "default_exact")]
    pub compatibility: Compatibility,
    #[serde(default = "default_agent_note")]
    pub note: String,
    pub mapped_compatibility: Option<Compatibility>,
    pub mapped_note: Option<String>,
    #[serde(default)]
    pub capability_fields: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    #[serde(default = "default_passthrough_codec")]
    pub codec: String,
    pub native_format: Option<RepresentationFormat>,
    pub compatibility: Compatibility,
    pub user: CommandTarget,
    pub project: CommandTarget,
    #[serde(default)]
    pub fields: Vec<FieldTemplate>,
    pub body: Option<String>,
    #[serde(default)]
    pub capability_fields: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandTarget {
    pub path: String,
    #[serde(default)]
    pub as_skill: bool,
    pub note: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InstructionSpec {
    #[serde(default = "default_passthrough_codec")]
    pub codec: String,
    pub paths: ScopePaths,
    /// Honour a safe `InstructionConfig::relative_path` instead of the default path.
    #[serde(default)]
    pub configurable_path: bool,
    /// A file in the user Target's instruction root that the Harness reads instead of the user
    /// instruction file while it exists and is not empty (Codex's `AGENTS.override.md`). Kitling
    /// never reads it into the Library nor writes it; the detail only says it is in use.
    #[serde(default)]
    pub user_override: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InvocationSpec {
    pub model: Option<ModelInvocationField>,
    /// Emitted only when the mapped value is present.
    pub user: Option<UserInvocationField>,
    pub command_skill_user: Option<UserInvocationField>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelInvocationField {
    pub key: String,
    pub allowed: Option<String>,
    pub denied: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserInvocationField {
    pub key: String,
    pub allow: Option<String>,
    pub deny: Option<String>,
    pub inherit: Option<String>,
}

/// Symlink behaviour used to derive linked delivery.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DeliverySpec {
    /// The harness reads a single-file resource through a file symlink.
    #[serde(default)]
    pub follows_file_symlinks: bool,
    /// The harness reads a skill directory through a directory symlink.
    #[serde(default)]
    pub follows_dir_symlinks: bool,
    /// Harnesses whose delivered file this harness may alias instead of owning a copy.
    #[serde(default)]
    pub link_owners: Vec<HarnessId>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RuntimeDescriptorSpec {
    pub path: String,
    pub format: RuntimeProbeFormat,
}

/// One local usage-evidence source: a watched directory below a named root, read by a parser.
///
/// Where the evidence lives is data; how a native log format maps onto activity observations is
/// code, selected by `parser` from the registry in [`crate::usage`] exactly as codecs are.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UsageSourceSpec {
    pub source_id: String,
    pub root: String,
    pub path: String,
    pub parser: crate::usage::UsageParser,
    /// Most characters of Resource listings (each Skill's, Agent's and Command's rendered name
    /// and description) the harness loads at session start, when its budget is known. Leave it
    /// unset until the number is verified against a current release; `None` hides the budget.
    #[serde(default)]
    pub listing_budget_chars: Option<u64>,
}

/// Where one harness records its installed and enabled plugins.
///
/// A registered reader in [`crate::plugins`] reads them. Every path is relative to `root`
/// except `project_settings`, which are relative to a Project folder (lowest precedence first).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PluginsSpec {
    pub reader: crate::plugins::PluginReader,
    pub root: String,
    pub cache: String,
    #[serde(default)]
    pub records: Option<String>,
    #[serde(default)]
    pub marketplaces: Option<String>,
    /// The folder that holds the harness's local clone of each marketplace, for a harness that
    /// keeps one: a recorded clone location is used only when it lies below this folder.
    #[serde(default)]
    pub marketplace_clones: Option<String>,
    /// The member kinds the harness loads from an installed plugin. A member of another kind
    /// is never read, so it never counts as provided.
    pub kinds: Vec<ResourceKind>,
    pub user_settings: String,
    #[serde(default)]
    pub project_settings: Vec<String>,
    #[serde(default)]
    pub managed: Option<ManagedSettingsSpec>,
    /// Marketplaces the harness ships and updates itself (local folders with no git
    /// repository): Kitling reads their skills so it does not duplicate them, but never asks
    /// to bring them into the Library.
    #[serde(default)]
    pub bundled_marketplaces: Vec<String>,
    /// The marketplace catalog a repository publishes in this harness's format. `None`: the
    /// harness reads no catalog of its own.
    #[serde(default)]
    pub catalog: Option<CatalogSpec>,
}

/// Where a repository keeps a marketplace catalog in one harness's format, relative to the
/// repository root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CatalogSpec {
    pub folder: String,
    pub file: String,
    /// A bare plugin name in the catalog is a folder of the repository (under
    /// `metadata.pluginRoot` when it names one), as Cursor reads it.
    #[serde(default)]
    pub bare_names_at_root: bool,
}

/// Plugins a harness installs whose skills Kitling can't read yet, only counted so Settings ›
/// Harnesses can say so.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UnreadPluginsSpec {
    /// Where they are recorded, under the `config` root.
    pub path: String,
    pub count: UnreadPluginsCount,
}

/// How the plugins at an [`UnreadPluginsSpec`]'s path are counted.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum UnreadPluginsCount {
    /// Each entry of the `packages` list of a JSON settings file.
    SettingsPackages,
    /// Each folder in the folder.
    Folders,
    /// Each folder in each folder of the folder (plugins grouped by kind).
    FoldersOfFolders,
}

/// Where a harness reads machine-wide managed settings.
///
/// That is a system folder per operating system, a settings file in it, and an optional folder of drop-in files merged after it in name
/// order. The folder is never read under `KITLING_HARNESS_HOME` or a fixture home unless one of
/// this crate's tests sets one (`HarnessEnvironment::with_managed_root`, test-only).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManagedSettingsSpec {
    /// Absolute system folder on macOS.
    #[serde(default)]
    pub macos: Option<String>,
    #[serde(default)]
    pub linux: Option<String>,
    #[serde(default)]
    pub windows: Option<String>,
    pub settings: String,
    #[serde(default)]
    pub drop_ins: Option<String>,
}

impl ManagedSettingsSpec {
    #[must_use]
    pub fn system_folder(&self) -> Option<&str> {
        if cfg!(target_os = "macos") {
            self.macos.as_deref()
        } else if cfg!(target_os = "linux") {
            self.linux.as_deref()
        } else if cfg!(windows) {
            self.windows.as_deref()
        } else {
            None
        }
    }
}

const fn default_true() -> bool {
    true
}
fn default_dot() -> String {
    ".".to_owned()
}
fn default_skills() -> String {
    "skills".to_owned()
}
fn default_md() -> String {
    "md".to_owned()
}
const fn default_portable() -> RepresentationFormat {
    RepresentationFormat::PortableMarkdown
}
const fn default_exact() -> Compatibility {
    Compatibility::Exact
}
fn default_agent_note() -> String {
    "Rendered as a native custom-agent definition.".to_owned()
}
fn default_markdown_codec() -> String {
    codec::MARKDOWN_FRONTMATTER.to_owned()
}
fn default_passthrough_codec() -> String {
    codec::PASSTHROUGH.to_owned()
}

#[derive(Debug, thiserror::Error)]
pub enum SpecError {
    #[error("failed to read harness spec {path}: {source}")]
    Io {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse harness spec {origin}: {message}")]
    Parse { origin: String, message: String },
    #[error("harness spec {id}: {message}")]
    Invalid { id: String, message: String },
    #[error("duplicate harness spec id {0}")]
    DuplicateId(String),
}

impl HarnessSpec {
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, SpecError> {
        let spec: Self = toml::from_str(text).map_err(|error| SpecError::Parse {
            origin: origin.to_owned(),
            message: error.to_string(),
        })?;
        spec.validate()?;
        Ok(spec)
    }

    #[must_use]
    pub fn supports_kind(&self, kind: ResourceKind) -> bool {
        self.kinds.contains(&kind)
    }

    /// Returns the file name the Harness reads instead of its user instruction file while that
    /// file exists and is not empty, when its spec declares one.
    #[must_use]
    pub fn instruction_user_override(&self) -> Option<&str> {
        self.instruction
            .as_ref()
            .and_then(|instruction| instruction.user_override.as_deref())
    }

    #[must_use]
    pub fn kind_codec(&self, kind: ResourceKind) -> Option<&str> {
        match kind {
            ResourceKind::Skill => self.skill.as_ref().map(|skill| skill.codec.as_str()),
            ResourceKind::Agent => self.agent.as_ref().map(|agent| agent.codec.as_str()),
            ResourceKind::Command => self.command.as_ref().map(|command| command.codec.as_str()),
            ResourceKind::Instruction => self
                .instruction
                .as_ref()
                .map(|instruction| instruction.codec.as_str()),
        }
    }
}

#[derive(Debug, Default)]
pub struct UserSpecs {
    pub specs: Vec<HarnessSpec>,
    pub rejected: Vec<SpecError>,
}

/// Loads and validates every `*.toml` spec in a directory, in file-name order.
///
/// Each file stands alone: an unreadable, malformed, or invalid file, an id outside the
/// `custom:` namespace, or an id that repeats an earlier file or shadows a built-in Harness is
/// reported in [`UserSpecs::rejected`] while every other file still loads. A missing directory
/// yields nothing.
#[must_use]
pub fn load_user_specs(dir: &Path) -> UserSpecs {
    let mut loaded = UserSpecs::default();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return loaded,
        Err(source) => {
            loaded.rejected.push(SpecError::Io {
                path: dir.to_path_buf(),
                source,
            });
            return loaded;
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(source) => loaded.rejected.push(SpecError::Io {
                path: dir.to_path_buf(),
                source,
            }),
        }
    }
    paths.retain(|path| {
        path.extension()
            .is_some_and(|extension| extension == "toml")
    });
    paths.sort();
    let mut ids = BUILTIN_SOURCES
        .iter()
        .map(|(harness, _, _)| harness.wire_value().to_owned())
        .collect::<BTreeSet<_>>();
    for path in paths {
        let spec = std::fs::read_to_string(&path)
            .map_err(|source| SpecError::Io {
                path: path.clone(),
                source,
            })
            .and_then(|text| HarnessSpec::from_toml(&text, &path.to_string_lossy()))
            .and_then(|spec| match HarnessId::user_defined(&spec.id) {
                Ok(_) => Ok(spec),
                Err(error) => Err(SpecError::Invalid {
                    id: spec.id,
                    message: error.message,
                }),
            })
            .and_then(|spec| {
                if ids.insert(spec.id.clone()) {
                    Ok(spec)
                } else {
                    Err(SpecError::DuplicateId(spec.id))
                }
            });
        match spec {
            Ok(spec) => loaded.specs.push(spec),
            Err(error) => loaded.rejected.push(error),
        }
    }
    loaded
}

const BUILTIN_SOURCES: [(HarnessId, &str, &str); 13] = [
    (
        HarnessId::ClaudeCode,
        "builtin/claude-code.toml",
        include_str!("builtin/claude-code.toml"),
    ),
    (
        HarnessId::Codex,
        "builtin/codex.toml",
        include_str!("builtin/codex.toml"),
    ),
    (
        HarnessId::Cursor,
        "builtin/cursor.toml",
        include_str!("builtin/cursor.toml"),
    ),
    (
        HarnessId::OpenCode,
        "builtin/opencode.toml",
        include_str!("builtin/opencode.toml"),
    ),
    (
        HarnessId::DeepSeek,
        "builtin/deepseek.toml",
        include_str!("builtin/deepseek.toml"),
    ),
    (
        HarnessId::Pi,
        "builtin/pi.toml",
        include_str!("builtin/pi.toml"),
    ),
    (
        HarnessId::Antigravity,
        "builtin/antigravity.toml",
        include_str!("builtin/antigravity.toml"),
    ),
    (
        HarnessId::Omp,
        "builtin/omp.toml",
        include_str!("builtin/omp.toml"),
    ),
    (
        HarnessId::Gemini,
        "builtin/gemini.toml",
        include_str!("builtin/gemini.toml"),
    ),
    (
        HarnessId::Copilot,
        "builtin/copilot.toml",
        include_str!("builtin/copilot.toml"),
    ),
    (
        HarnessId::Cline,
        "builtin/cline.toml",
        include_str!("builtin/cline.toml"),
    ),
    (
        HarnessId::Kiro,
        "builtin/kiro.toml",
        include_str!("builtin/kiro.toml"),
    ),
    (
        HarnessId::Amp,
        "builtin/amp.toml",
        include_str!("builtin/amp.toml"),
    ),
];

pub(crate) fn parse_builtin_specs() -> Vec<(HarnessId, HarnessSpec)> {
    BUILTIN_SOURCES
        .iter()
        .map(
            |(harness, origin, text)| match HarnessSpec::from_toml(text, origin) {
                Ok(spec) if spec.id == harness.wire_value() => (*harness, spec),
                Ok(spec) => panic!(
                    "built-in spec {origin} has id {} but backs {harness:?}",
                    spec.id
                ),
                Err(error) => panic!("built-in harness spec is invalid: {error}"),
            },
        )
        .collect()
}

/// Returns the spec owning a Harness's policy in the process registry.
///
/// A Harness without a registered spec gets an inert spec with no roots, targets, or kinds.
#[must_use]
pub fn spec(harness: HarnessId) -> &'static HarnessSpec {
    HarnessRegistry::current().policy(harness)
}

/// Returns the display name a Harness's spec declares; an unknown Harness shows its id.
///
/// Harness-owned presentation lives in spec data; this is the single source of user-facing
/// Harness names.
#[must_use]
pub fn display_name(harness: HarnessId) -> &'static str {
    HarnessRegistry::current().display_name(harness)
}

#[must_use]
pub fn install_url(harness: HarnessId) -> Option<&'static str> {
    HarnessRegistry::current()
        .spec(harness)
        .and_then(|spec| spec.install_url.as_deref())
}

/// The placeholders a `skill_command` names: the Skill's name and Kitling's plugin's.
pub(crate) const SKILL_COMMAND_SLUG: &str = "{slug}";
const SKILL_COMMAND_PLUGIN: &str = "{plugin}";

/// What a person types in `harness` to run the delivered Skill `slug` by hand, with `plugin`
/// the name of Kitling's plugin; `None` when the harness runs Skills only by its model's choice.
#[must_use]
pub fn skill_command(harness: HarnessId, slug: &str, plugin: &str) -> Option<String> {
    HarnessRegistry::current()
        .spec(harness)
        .and_then(|spec| spec.skill_command.as_deref())
        .map(|template| {
            template
                .replace(SKILL_COMMAND_PLUGIN, plugin)
                .replace(SKILL_COMMAND_SLUG, slug)
        })
}

pub(crate) fn runtime_probe_specs(harness: HarnessId) -> Vec<RuntimeProbeSpec> {
    spec(harness)
        .runtime
        .iter()
        .map(|descriptor| {
            RuntimeProbeSpec::from_authoritative_descriptor(&descriptor.path, descriptor.format)
        })
        .collect()
}

/// Returns whether `alias` may deliver `kind` as a symlink to `owner`'s delivered file.
///
/// Derived purely from spec data: the alias must name the owner in `link_owners`, both must
/// support the kind with the same codec, and the alias must follow the symlink shape the kind
/// needs (directory for skills, file for instructions). Rendered-byte equality is verified per
/// resource when the link is planned.
#[must_use]
pub fn linked_delivery_eligible(owner: HarnessId, alias: HarnessId, kind: ResourceKind) -> bool {
    let owner_id = owner;
    let (owner, alias) = (spec(owner), spec(alias));
    let follows = match kind {
        ResourceKind::Skill => alias.delivery.follows_dir_symlinks,
        ResourceKind::Instruction => alias.delivery.follows_file_symlinks,
        ResourceKind::Agent | ResourceKind::Command => false,
    };
    owner.id != alias.id
        && follows
        && alias.delivery.link_owners.contains(&owner_id)
        && owner.supports_kind(kind)
        && alias.supports_kind(kind)
        && owner.kind_codec(kind) == alias.kind_codec(kind)
}

/// [`linked_delivery_eligible`] at `scope`: never for a kind the alias installs into Kitling's
/// own plugin, whose files are regular copies.
#[must_use]
pub fn linked_delivery_eligible_at(
    owner: HarnessId,
    alias: HarnessId,
    kind: ResourceKind,
    scope: domain::resource::Scope,
) -> bool {
    linked_delivery_eligible(owner, alias, kind) && !spec(alias).installs_into_plugin(scope, kind)
}

#[cfg(test)]
mod tests;
