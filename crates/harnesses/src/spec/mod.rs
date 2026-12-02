//! Declarative harness specifications.
//!
//! A [`HarnessSpec`] captures everything Kitling needs to know about one native harness as
//! plain data: where its roots live (with environment overrides), which discovery layouts it
//! reads, where each resource kind is installed, how frontmatter and invocation policy map onto
//! native fields, which supplemental files it owns, which resource kinds it supports, and how it
//! treats symbolic links. Formats that genuinely need code are delegated by id to a
//! [`FormatCodec`](codec::FormatCodec).
//!
//! The five built-in harnesses are embedded TOML files under `spec/builtin/` and are loaded with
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

/// Name of the root every spec must define: the harness's primary user configuration root.
pub const PRIMARY_ROOT: &str = "config";
/// Reserved root name that always resolves to the user's home directory.
pub const HOME_ROOT: &str = "home";
/// Reserved install-root name for the folder of Kitling's own plugin (`[user.plugin]`).
pub const PLUGIN_ROOT: &str = "plugin";

/// One declarative native harness definition.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HarnessSpec {
    /// Stable persisted wire id, for example `claude-code`.
    pub id: String,
    /// Display name shown to users.
    pub name: String,
    /// The `https` page where the harness's maker says how to install it. Kitling links to it
    /// for a harness not on this Mac and never runs an installer itself. `None`: no link.
    #[serde(default)]
    pub install_url: Option<String>,
    /// A built-in that gets only Skills (no Agents, Commands or Instructions). Settings lists it
    /// under "More AI harnesses · skills only", and one detected on this Mac is never turned on
    /// by itself: it waits for Turn on (`HarnessId::is_skills_only`, which a spec test keeps
    /// equal to this flag).
    #[serde(default)]
    pub skills_only: bool,
    /// Resource kinds this harness supports.
    pub kinds: Vec<ResourceKind>,
    /// Named user roots. `config` is required; `home` is reserved.
    #[serde(default)]
    pub roots: BTreeMap<String, RootSpec>,
    /// User-scope discovery, watch, and delivery targets.
    pub user: UserSpec,
    /// Project-scope detection, removal, and discovery layouts.
    pub project: ProjectSpec,
    /// Named discovery layouts referenced by `user` and `project`.
    #[serde(default)]
    pub layouts: BTreeMap<String, LayoutSpec>,
    /// Skill delivery.
    pub skill: Option<SkillSpec>,
    /// Agent delivery.
    pub agent: Option<AgentSpec>,
    /// Command delivery.
    pub command: Option<CommandSpec>,
    /// Instruction delivery.
    pub instruction: Option<InstructionSpec>,
    /// Invocation-policy field mappings.
    #[serde(default)]
    pub invocation: InvocationSpec,
    /// Symlink and linked-delivery behaviour.
    #[serde(default)]
    pub delivery: DeliverySpec,
    /// Inert runtime metadata files approved for bounded probing.
    #[serde(default)]
    pub runtime: Vec<RuntimeDescriptorSpec>,
    /// Local usage-evidence sources, each read by a registered parser.
    #[serde(default)]
    pub usage: Vec<UsageSourceSpec>,
    /// Where the harness records its installed and enabled plugins, read by a registered
    /// reader (sources plan, Phase 8). `None`: Kitling never treats a Target as provided by a
    /// plugin.
    #[serde(default)]
    pub plugins: Option<PluginsSpec>,
    /// How Kitling runs the harness headless for an eval trial (docs/evals-plan.md, Runner).
    /// `None`: the harness can't be evaluated.
    #[serde(default)]
    pub headless: Option<HeadlessSpec>,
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
    /// The command, looked for on `PATH` and in the harness's usual folders.
    pub command: String,
    /// Arguments that print the version.
    #[serde(default = "default_version_args")]
    pub version_args: Vec<String>,
    /// How a trial talks to the harness: one prompt in print mode, or an ACP conversation.
    pub transport: HeadlessTransport,
    /// Arguments every trial passes.
    pub args: Vec<String>,
    /// Arguments that choose a model, with `{model}`; left out when no model is pinned.
    #[serde(default)]
    pub model_args: Vec<String>,
    /// How Kitling asks the harness for its own model list, without spending tokens. `None`:
    /// the harness has no such list, so only typed model ids are offered.
    #[serde(default)]
    pub model_catalog: Option<ModelCatalogSpec>,
    /// Arguments that choose a reasoning effort, with `{effort}`; left out when no effort is
    /// chosen (the harness's or model's default).
    #[serde(default)]
    pub effort_args: Vec<String>,
    /// The effort levels the harness takes for `{effort}`, lowest first, offered for a model its
    /// catalog doesn't describe. Empty: the harness takes no effort.
    #[serde(default)]
    pub effort_levels: Vec<String>,
    /// Arguments that name the workspace, with `{workspace}`.
    #[serde(default)]
    pub workspace_args: Vec<String>,
    /// Arguments that load what was delivered into the trial home, with `{plugin}`.
    #[serde(default)]
    pub delivery_args: Vec<String>,
    /// Arguments that cap spend, with `{budget_usd}`, for a harness that has a cap.
    #[serde(default)]
    pub budget_args: Vec<String>,
    /// Arguments that cap a trigger trial's turns, with `{max_turns}`, for a harness that has a
    /// cap. Task trials never pass them.
    #[serde(default)]
    pub turn_args: Vec<String>,
    /// The harness's own workspace-write sandbox. Every trial uses it; nothing bypasses it.
    /// Empty only for an ACP agent, whose permission requests Kitling answers itself.
    #[serde(default)]
    pub sandbox: Vec<String>,
    /// Variables pointed into the trial home, and where each points. `HOME` keeps `~/.agents`
    /// out.
    #[serde(default)]
    pub isolate_env: BTreeMap<String, IsolatedPath>,
    /// How the trial logs in.
    pub auth: HeadlessAuth,
    /// The oldest version these arguments were checked against.
    #[serde(default)]
    pub min_version: Option<String>,
    /// Arguments after every option, such as an ACP agent's `acp` subcommand.
    #[serde(default)]
    pub subcommand: Vec<String>,
    /// Lowercase phrases the harness says when it isn't logged in. A trial whose turn didn't
    /// end normally and whose error or stderr holds one is "not logged in", not a failure.
    #[serde(default)]
    pub login_errors: Vec<String>,
    /// Lowercase phrases the harness says when it doesn't know the model it was asked to run
    /// on. A trial whose turn didn't end normally and whose error or stderr holds one is "the
    /// harness doesn't know the model", and the run stops there.
    #[serde(default)]
    pub model_errors: Vec<String>,
    /// Lowercase phrases the harness says when a usage or rate limit refused the trial. A trial
    /// whose turn didn't end normally and whose error or stderr holds one isn't a result: the run
    /// pauses until the limit resets and runs it again (docs/evals-plan.md, Engine: time 5).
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

/// How a trial talks to the harness.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HeadlessTransport {
    /// One prompt in print mode; the harness prints events in `format` and exits.
    Print {
        format: PrintFormat,
        /// How the prompt reaches the harness.
        #[serde(default)]
        prompt: PromptPlacement,
    },
    /// The Agent Client Protocol over the agent's stdio (Cursor, `OpenCode`): the prompt goes
    /// in the protocol's own prompt message.
    Acp {
        /// The `authenticate` method the dialect needs, such as Cursor's `cursor_login`.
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

/// How a model catalog's output reads.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum ModelCatalogKind {
    /// Claude Code's stream-json `initialize` control response: `response.response.models`.
    ClaudeInitialize,
    /// `codex debug models`: one JSON object with `models`.
    CodexDebugModels,
}

/// The event format a print-mode harness writes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PrintFormat {
    /// `claude -p --output-format stream-json`.
    ClaudeStreamJson,
    /// `codex exec --json`.
    CodexExecJsonl,
    /// `pi -p --mode json`.
    PiJson,
}

/// Where a print-mode prompt goes.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum PromptPlacement {
    /// As the last argument, after `--`, so it is never read as an option.
    #[default]
    Argument,
    /// As the last argument, for a harness that refuses `--` (Pi). A prompt that starts with
    /// `-` would read as an option, so the runner refuses it rather than pass it.
    BareArgument,
    /// On stdin, which is then closed.
    Stdin,
}

/// Where an isolated variable points in the trial home.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum IsolatedPath {
    /// The trial home itself.
    Home,
    /// The harness's configuration root in the trial home.
    Config,
    /// `.config` in the trial home, for `XDG_CONFIG_HOME`.
    XdgConfig,
}

impl IsolatedPath {
    /// The path this points at, given the trial `home` and its `configuration` root.
    #[must_use]
    pub fn in_trial(self, home: &Path, configuration: &Path) -> std::path::PathBuf {
        match self {
            Self::Home => home.to_path_buf(),
            Self::Config => configuration.to_path_buf(),
            Self::XdgConfig => home.join(".config"),
        }
    }
}

/// How a trial logs in.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HeadlessAuth {
    /// The harness reads its own login (for Claude Code on macOS, the Keychain entry of its
    /// default configuration folder); the configuration folder is not moved. A struct variant,
    /// so a stray `files` or `vars` is refused rather than ignored.
    Inherit {},
    /// `files` are linked from the user's configuration root into the trial home's.
    LinkFile { files: Vec<String> },
    /// `vars` are passed through from the app's environment.
    EnvKey { vars: Vec<String> },
}

/// A named root: an optional environment override followed by fallback candidates.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RootSpec {
    /// Environment variable whose non-empty value overrides every candidate.
    pub env: Option<String>,
    /// Ordered `~/…` or `$VAR/…` candidates; the first that resolves wins.
    #[serde(default)]
    pub default: Vec<String>,
    /// Folders below this root that the harness itself manages (Claude Code's
    /// `skills/synced`, Codex's bundled `skills/.system`). Kitling never adopts, moves, removes,
    /// or delivers into anything inside them.
    #[serde(default)]
    pub managed: Vec<String>,
}

/// User-scope behaviour.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserSpec {
    /// Discovery is empty unless the primary root is an existing directory.
    #[serde(default = "default_true")]
    pub require_primary_dir: bool,
    /// Drop repeated paths (keeping the first) from discovery and watch lists.
    #[serde(default = "default_true")]
    pub dedupe: bool,
    /// Discovery roots in precedence order.
    pub discover: Vec<RootRef>,
    /// Activation roots to watch, including roots that may not exist yet.
    pub watch: Vec<RootRef>,
    /// First matching entry selects the layout for a user root.
    #[serde(default)]
    pub layouts: Vec<UserLayoutRef>,
    /// Layout used when no entry in `layouts` matches.
    pub default_layout: String,
    /// Delivery targets; the first is the primary target.
    pub targets: Vec<UserTargetSpec>,
    /// Kitling's own plugin, when the harness loads plugins from a folder with no install step.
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
    /// The plugin folder, relative to the `config` root.
    pub path: String,
    /// The plugin's name, which the harness shows as the namespace of its Resources.
    pub name: String,
    /// The manifest path, relative to the plugin folder.
    pub manifest: String,
}

impl KindRoots {
    /// The root a Resource kind installs into, when it overrides the Target root.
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

/// A reference to a named root with inclusion conditions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RootRef {
    /// Root name.
    pub root: String,
    /// Include only when the root is an existing directory.
    #[serde(default)]
    pub require_dir: bool,
    /// Include only when the primary root is an existing directory.
    #[serde(default)]
    pub when_primary_dir: bool,
}

/// Selects a layout for a user root by resolved root identity or by directory name.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserLayoutRef {
    /// Matches when the user root equals this named root.
    pub root: Option<String>,
    /// Matches when the user root's final component equals this name.
    pub dir_name: Option<String>,
    /// Layout name.
    pub layout: String,
}

/// One user delivery target.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct UserTargetSpec {
    /// Stable target identity suffix, for example `user`.
    pub identity: String,
    /// Optional label suffix appended to the display label.
    pub label_suffix: Option<String>,
    /// Target root name.
    pub root: String,
    /// Kinds delivered through this target; defaults to the spec's kinds.
    pub kinds: Option<Vec<ResourceKind>>,
    /// Per-kind install root overrides; unset kinds install below `root`.
    #[serde(default)]
    pub install: KindRoots,
    /// Only emit the target when its root is an existing directory.
    #[serde(default)]
    pub require_dir: bool,
    /// Only emit the target when the primary root is an existing directory.
    #[serde(default)]
    pub require_primary_dir: bool,
}

/// Per-kind root names.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KindRoots {
    pub skill: Option<String>,
    pub agent: Option<String>,
    pub command: Option<String>,
    pub instruction: Option<String>,
}

/// Project-scope behaviour. Paths are relative to the project root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectSpec {
    /// The harness is configured for a project when any of these directories exists.
    pub config_dirs: Vec<String>,
    /// Roots within which a project source may be removed.
    pub removal_roots: Vec<String>,
    /// Discovery layouts in precedence order.
    pub layouts: Vec<ProjectLayoutRef>,
}

/// A project layout reference.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ProjectLayoutRef {
    /// Layout name.
    pub layout: String,
    /// Directory below the project root that the layout's paths are relative to.
    pub prefix: Option<String>,
    /// When set and this project-relative directory is missing, `otherwise` is used instead.
    pub require_dir: Option<String>,
    /// Fallback layout for a missing `require_dir`.
    pub otherwise: Option<String>,
}

/// A native discovery layout. Paths are relative to the layout root.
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
    /// The harness loads only the first of `instruction_files` present in a root (Pi reads
    /// `AGENTS.md`, else `CLAUDE.md`), so discovery stops at that file.
    #[serde(default)]
    pub first_instruction_file_only: bool,
    #[serde(default)]
    pub direct_child_skills: bool,
    /// Top-level `*.md` files in the primary skill root are Skills, while skill folders are
    /// still found at any depth (Pi). `direct_child_skills` reads both only one level deep.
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
    /// Defaults to `agent_format`.
    pub command_format: Option<RepresentationFormat>,
    #[serde(default = "default_md")]
    pub agent_extension: String,
    #[serde(default = "default_md")]
    pub command_extension: String,
}

/// User and project install path templates.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ScopePaths {
    pub user: String,
    /// `None`: the harness reads no Project folder of its own for this kind, so a Project gets
    /// no copy for it.
    #[serde(default)]
    pub project: Option<String>,
}

/// Skill delivery.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SkillSpec {
    /// Codec of the skill entrypoint.
    #[serde(default = "default_markdown_codec")]
    pub codec: String,
    /// Skill directory templates.
    pub paths: ScopePaths,
    /// Harness-owned files composed into the skill bundle.
    #[serde(default)]
    pub supplemental: Vec<SupplementalSpec>,
    /// Entrypoint frontmatter fields that widen what an agent may do without asking.
    #[serde(default)]
    pub capability_fields: Vec<String>,
    /// Bundle files whose top-level keys widen what an agent may do without asking.
    #[serde(default)]
    pub capability_files: Vec<CapabilityFileSpec>,
    /// Longest description the harness loads, in characters.
    pub description_limit: Option<usize>,
    /// Other Harnesses (by id) that also read this Harness's user skills folder. Delivery into
    /// that folder renders every reader's invocation fields too, so each reads the Skill the same
    /// way, and Settings says a reader turned off still gets the Skills written there.
    #[serde(default)]
    pub user_readers: Vec<HarnessId>,
}

/// A bundle file whose named top-level keys are capability fields, such as Codex's
/// `agents/openai.yaml` dependencies.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CapabilityFileSpec {
    /// Bundle-relative path.
    pub path: String,
    /// Top-level keys that are capability fields.
    pub keys: Vec<String>,
}

/// When a supplemental file is created if the canonical bundle lacks it.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum CreatePolicy {
    Always,
    Never,
    ModelInvocationDenied,
}

/// A harness-owned file inside a skill bundle.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SupplementalSpec {
    /// Bundle-relative path.
    pub path: String,
    /// Codec used to render and merge the file.
    pub codec: String,
    pub media_type: String,
    pub create_if_missing: CreatePolicy,
    /// Kitling-owned fields; unknown content in an existing file is preserved.
    pub fields: Vec<FieldTemplate>,
    /// Field from which discovery reads the default model-invocation policy.
    pub model_invocation_key: Option<String>,
}

/// One rendered metadata field.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FieldTemplate {
    pub key: String,
    /// Template escaped by the codec.
    pub value: Option<String>,
    /// Template inserted verbatim.
    pub raw: Option<String>,
}

/// Agent delivery.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    pub codec: String,
    /// Resources already in this format are delivered byte-for-byte.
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
    /// Compatibility when the resource is not already in `native_format`.
    pub mapped_compatibility: Option<Compatibility>,
    /// Note when the resource is not already in `native_format`.
    pub mapped_note: Option<String>,
    /// Entrypoint frontmatter fields that widen what an agent may do without asking.
    #[serde(default)]
    pub capability_fields: Vec<String>,
}

/// Command delivery.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandSpec {
    #[serde(default = "default_passthrough_codec")]
    pub codec: String,
    /// Resources already in this format are delivered byte-for-byte.
    pub native_format: Option<RepresentationFormat>,
    pub compatibility: Compatibility,
    pub user: CommandTarget,
    pub project: CommandTarget,
    #[serde(default)]
    pub fields: Vec<FieldTemplate>,
    pub body: Option<String>,
    /// Entrypoint frontmatter fields that widen what a command may do without asking.
    #[serde(default)]
    pub capability_fields: Vec<String>,
}

/// Where a command lands in one scope.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CommandTarget {
    pub path: String,
    /// The command is delivered as a skill directory.
    #[serde(default)]
    pub as_skill: bool,
    pub note: String,
}

/// Instruction delivery.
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

/// Invocation-policy field mappings.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InvocationSpec {
    /// Always emitted; an absent value removes the key.
    pub model: Option<ModelInvocationField>,
    /// Emitted only when the mapped value is present.
    pub user: Option<UserInvocationField>,
    /// Extra defaults applied when a command is delivered as a skill.
    pub command_skill_user: Option<UserInvocationField>,
}

/// Model-invocation mapping.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ModelInvocationField {
    pub key: String,
    pub allowed: Option<String>,
    pub denied: Option<String>,
}

/// User-invocation mapping.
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

/// One inert runtime metadata file.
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
    /// Stable source id persisted in usage checkpoints, for example `sessions-jsonl-v1`.
    pub source_id: String,
    /// Root containing the evidence directory.
    pub root: String,
    /// Evidence directory below `root`; it is both watched and scanned.
    pub path: String,
    /// Usage parser, by id.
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
    /// Plugin reader, by id.
    pub reader: crate::plugins::PluginReader,
    /// Root the other paths are relative to.
    pub root: String,
    /// The plugin cache: only a plugin folder below it is ever read.
    pub cache: String,
    /// The install records file, for a harness that keeps one.
    #[serde(default)]
    pub records: Option<String>,
    /// The record of known marketplaces (name to repository), for a harness that keeps one.
    #[serde(default)]
    pub marketplaces: Option<String>,
    /// The folder that holds the harness's local clone of each marketplace, for a harness that
    /// keeps one: a recorded clone location is used only when it lies below this folder.
    #[serde(default)]
    pub marketplace_clones: Option<String>,
    /// The member kinds the harness loads from an installed plugin. A member of another kind
    /// is never read, so it never counts as provided.
    pub kinds: Vec<ResourceKind>,
    /// The user settings file that enables plugins.
    pub user_settings: String,
    /// Project settings files that enable plugins, lowest precedence first.
    #[serde(default)]
    pub project_settings: Vec<String>,
    /// Settings an organization deploys to the machine, which override every other file.
    #[serde(default)]
    pub managed: Option<ManagedSettingsSpec>,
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
    /// Absolute system folder on Linux.
    #[serde(default)]
    pub linux: Option<String>,
    /// Absolute system folder on Windows.
    #[serde(default)]
    pub windows: Option<String>,
    /// The settings file, relative to the folder.
    pub settings: String,
    /// The drop-in folder, relative to the folder: its `*.json` files (not hidden) merge after
    /// `settings` in name order.
    #[serde(default)]
    pub drop_ins: Option<String>,
}

impl ManagedSettingsSpec {
    /// This operating system's folder.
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

/// A spec failed to load or validate.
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
    /// Parses and validates one spec from TOML text.
    ///
    /// # Errors
    ///
    /// Returns [`SpecError::Parse`] for malformed TOML or unknown fields and
    /// [`SpecError::Invalid`] when the spec fails validation.
    pub fn from_toml(text: &str, origin: &str) -> Result<Self, SpecError> {
        let spec: Self = toml::from_str(text).map_err(|error| SpecError::Parse {
            origin: origin.to_owned(),
            message: error.to_string(),
        })?;
        spec.validate()?;
        Ok(spec)
    }

    /// Returns whether the harness supports a resource kind.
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

    /// Returns the codec id used for one resource kind.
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

/// The outcome of loading a directory of user specs.
#[derive(Debug, Default)]
pub struct UserSpecs {
    /// Valid specs in file-name order.
    pub specs: Vec<HarnessSpec>,
    /// Files that were skipped, with the reason for each.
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

const BUILTIN_SOURCES: [(HarnessId, &str, &str); 11] = [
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

/// Parses the embedded built-in specs, which are validated by the same rules as user specs.
///
/// # Panics
///
/// Panics when an embedded spec is invalid or names the wrong Harness: a build defect caught by
/// every test run, never a runtime condition.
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

/// The page a Harness's spec links to for installing it; `None` when the spec names none.
#[must_use]
pub fn install_url(harness: HarnessId) -> Option<&'static str> {
    HarnessRegistry::current()
        .spec(harness)
        .and_then(|spec| spec.install_url.as_deref())
}

/// Returns the bounded probe specifications for the inert runtime metadata a Harness's spec
/// approves; empty when the spec declares no safe inert metadata.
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
