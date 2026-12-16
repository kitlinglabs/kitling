//! How Kitling connects a harness to its MCP server, `kitling mcp --agent <harness>`: the
//! `[mcp_client]` section of a spec, and the entry, command and setup snippet it implies.
//!
//! The launch, not the client's self-reported name, fixes who the server acts as for the whole
//! process, so every entry and command names the harness.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::{HarnessSpec, PRIMARY_ROOT};

/// The name Kitling's MCP server is registered under.
pub const SERVER_NAME: &str = "kitling";
/// The command that runs Kitling's MCP server.
pub const CLI: &str = "kitling";
const SERVER_PLACEHOLDER: &str = "{server}";
const CLI_PLACEHOLDER: &str = "{cli}";
const HARNESS_PLACEHOLDER: &str = "{harness}";
/// The placeholders `mcp_client.connect.args` may hold.
pub const CONNECT_PLACEHOLDERS: [&str; 3] =
    [SERVER_PLACEHOLDER, CLI_PLACEHOLDER, HARNESS_PLACEHOLDER];
/// The placeholder `mcp_client.prompt_command` holds for the prompt's name.
pub const PROMPT: &str = "{prompt}";

/// How Kitling connects a harness to its MCP server (`kitling mcp --agent <id>`).
///
/// ```toml
/// [mcp_client]
/// settings = { files = ["mcp.json"], format = "mcp-servers-json" }
/// entry = { tools = ["*"] }
/// prompt_command = "/mcp__kitling__{prompt}"
/// ```
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpClientSpec {
    pub settings: McpSettingsSpec,
    /// Runs the harness's own command to add the server, instead of editing its settings file.
    #[serde(default)]
    pub connect: Option<McpConnectCommandSpec>,
    /// Fields the harness's server entry needs besides `command` and `args`
    /// (`mcp-servers-json` only).
    #[serde(default)]
    pub entry: BTreeMap<String, serde_json::Value>,
    /// A package the harness needs before it runs MCP servers.
    #[serde(default)]
    pub extension: Option<McpExtensionSpec>,
    /// What a person types to run the Kitling MCP prompt `{prompt}`. `None`: the harness has no
    /// one way to run MCP prompts.
    #[serde(default)]
    pub prompt_command: Option<String>,
}

/// The settings file holding a harness's MCP servers, under its `config` root.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpSettingsSpec {
    /// Candidate files, relative to the root, in the order the harness reads them: the first
    /// that exists is the one.
    pub files: Vec<String>,
    /// The file a new setup creates; the first candidate unless set.
    #[serde(default)]
    pub new_file: Option<String>,
    pub format: McpSettingsFormat,
    /// The file sits in the home folder beside the default root, and inside the root only when
    /// the root's environment variable names it (Claude Code's `.claude.json`).
    #[serde(default)]
    pub beside_default_root: bool,
}

impl McpSettingsSpec {
    /// The file a new setup creates.
    #[must_use]
    pub fn new_file(&self) -> &str {
        self.new_file
            .as_deref()
            .or_else(|| self.files.first().map(String::as_str))
            .unwrap_or_default()
    }
}

/// The placeholders `mcp_client.connect.args` may hold.
pub const MCP_CONNECT_PLACEHOLDERS: [&str; 3] = ["server", "cli", "harness"];
/// The placeholder `mcp_client.prompt_command` holds for the prompt's name.
pub const MCP_PROMPT: &str = "{prompt}";

/// How a harness's MCP settings file lists its servers.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum McpSettingsFormat {
    /// JSON with a top-level `mcpServers` object.
    McpServersJson,
    /// Claude Code's `.claude.json`: `mcpServers` at the top or under a project.
    ClaudeJson,
    /// Codex's `config.toml`: a `[mcp_servers.<name>]` table.
    CodexToml,
    /// `OpenCode`'s config: an `mcp` object.
    OpencodeJson,
    /// Amp's JSONC settings: the dotted key `amp.mcpServers`.
    AmpJsonc,
}

/// The harness's own command for adding an MCP server. `args` may hold `{server}` (Kitling's
/// server name), `{cli}` (the `kitling` command) and `{harness}` (this harness's id).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpConnectCommandSpec {
    pub program: String,
    /// Where an installer puts the program in the home folder, tried when it is not on `PATH`.
    #[serde(default)]
    pub home_locations: Vec<String>,
    pub args: Vec<String>,
}

/// A package a harness needs before it runs MCP servers, listed under `packages` in the
/// `settings.json` beside its MCP settings file (Pi's `pi-mcp-adapter`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct McpExtensionSpec {
    pub package: String,
    /// The command that installs it, shown to the person.
    pub install: String,
}

impl McpSettingsFormat {
    /// Whether Kitling adds its server to this format itself. The other formats are only ever
    /// changed by the harness's own command.
    #[must_use]
    pub const fn kitling_edits(self) -> bool {
        match self {
            Self::McpServersJson | Self::CodexToml => true,
            Self::ClaudeJson | Self::OpencodeJson | Self::AmpJsonc => false,
        }
    }
}

impl McpClientSpec {
    /// Kitling's entry under `mcpServers` for `harness`: `command`, `args`, then the spec's
    /// extra fields.
    #[must_use]
    pub fn server_entry(&self, harness: &str) -> serde_json::Value {
        let mut entry = serde_json::Map::new();
        entry.insert("command".to_owned(), CLI.into());
        entry.insert("args".to_owned(), server_args(harness).into());
        entry.extend(self.entry.clone());
        entry.into()
    }

    /// The harness's own command for adding Kitling's server, its placeholders filled.
    #[must_use]
    pub fn connect_command(&self, harness: &str) -> Option<(&str, Vec<String>)> {
        let connect = self.connect.as_ref()?;
        let args = connect
            .args
            .iter()
            .map(|argument| {
                argument
                    .replace(SERVER_PLACEHOLDER, SERVER_NAME)
                    .replace(CLI_PLACEHOLDER, CLI)
                    .replace(HARNESS_PLACEHOLDER, harness)
            })
            .collect();
        Some((connect.program.as_str(), args))
    }

    /// What a person runs in Terminal, or pastes into the settings file, to connect `harness`
    /// by hand.
    #[must_use]
    pub fn setup_snippet(&self, harness: &str) -> String {
        if let Some((program, args)) = self.connect_command(harness) {
            return std::iter::once(program.to_owned())
                .chain(args)
                .collect::<Vec<_>>()
                .join(" ");
        }
        match self.settings.format {
            McpSettingsFormat::CodexToml => codex_table(harness).trim_end().to_owned(),
            McpSettingsFormat::McpServersJson
            | McpSettingsFormat::ClaudeJson
            | McpSettingsFormat::OpencodeJson
            | McpSettingsFormat::AmpJsonc => self.mcp_servers_snippet(harness),
        }
    }

    /// `{"mcpServers": {"kitling": <entry>}}`, indented, with arrays on one line.
    fn mcp_servers_snippet(&self, harness: &str) -> String {
        let fields = [
            ("command", serde_json::Value::from(CLI)),
            ("args", server_args(harness).into()),
        ];
        let lines: Vec<String> = fields
            .iter()
            .map(|(name, value)| (*name, value))
            .chain(
                self.entry
                    .iter()
                    .map(|(name, value)| (name.as_str(), value)),
            )
            .map(|(name, value)| {
                format!(
                    "      {}: {}",
                    inline_json(&name.into()),
                    inline_json(value)
                )
            })
            .collect();
        format!(
            "{{\n  \"mcpServers\": {{\n    \"{SERVER_NAME}\": {{\n{}\n    }}\n  }}\n}}",
            lines.join(",\n")
        )
    }
}

/// The arguments that start Kitling's MCP server for `harness`.
fn server_args(harness: &str) -> Vec<String> {
    vec!["mcp".to_owned(), "--agent".to_owned(), harness.to_owned()]
}

/// The `config.toml` table that registers Kitling's server with a Codex-format harness.
#[must_use]
pub fn codex_table(harness: &str) -> String {
    format!(
        "[mcp_servers.{SERVER_NAME}]\ncommand = \"{CLI}\"\nargs = [\"mcp\", \"--agent\", \"{harness}\"]\n"
    )
}

/// `value` as JSON on one line, with a space after each array comma.
fn inline_json(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Array(items) => format!(
            "[{}]",
            items.iter().map(inline_json).collect::<Vec<_>>().join(", ")
        ),
        other => other.to_string(),
    }
}

/// Where `spec`'s MCP settings file is by default, as a person reads it (`~/.codex/config.toml`).
/// `None` when it has no MCP setup or no default root in the home folder.
#[must_use]
pub fn default_settings_path(spec: &HarnessSpec) -> Option<String> {
    let settings = &spec.mcp_client.as_ref()?.settings;
    let folder = if settings.beside_default_root {
        "~"
    } else {
        spec.roots
            .get(PRIMARY_ROOT)?
            .default
            .iter()
            .find(|candidate| *candidate == "~" || candidate.starts_with("~/"))?
    };
    Some(format!("{folder}/{}", settings.new_file()))
}
