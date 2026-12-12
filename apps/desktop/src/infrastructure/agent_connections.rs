//! How agents reach the Library from outside Kitling: the `kitling` command-line tool, which ships
//! inside the app bundle and is linked onto the user's PATH on request, and the MCP settings of
//! each [`McpClient`], read to show whether it is connected. The [`AgentSetup`] adapter.

use desktop_app::agent_setup::{
    AgentSetup, CLI_LINK_PATH, CLI_NAME, CliInstall, CliInstallError, McpClient, McpConnectError,
    McpConnection,
};
use domain::harness::HarnessId;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reach {
    Machine,
    #[cfg_attr(
        not(any(test, feature = "verify")),
        allow(
            dead_code,
            reason = "only the verify sandbox, which needs `verify`, is confined"
        )
    )]
    Sandbox,
}

impl Reach {
    fn permits(self, effect: &str) -> bool {
        match self {
            Self::Machine => true,
            Self::Sandbox => {
                tracing::info!("verify sandbox: not {effect}");
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct AgentConnections {
    reach: Reach,
}

impl AgentConnections {
    pub(crate) const fn machine() -> Self {
        Self {
            reach: Reach::Machine,
        }
    }

    #[cfg(any(test, feature = "verify"))]
    pub(crate) const fn sandboxed() -> Self {
        Self {
            reach: Reach::Sandbox,
        }
    }
}

impl AgentSetup for AgentConnections {
    fn cli_install(&self) -> CliInstall {
        cli_install(self.reach)
    }

    fn install_cli(&self) -> Result<PathBuf, CliInstallError> {
        install_cli(self.reach)
    }

    fn settings_path(&self, client: McpClient) -> Option<PathBuf> {
        settings_path(client)
    }

    fn connection(&self, client: McpClient) -> McpConnection {
        connection(client)
    }

    fn open_settings_file(&self, client: McpClient) -> std::io::Result<()> {
        open_settings_file(client, self.reach)
    }

    fn connect(&self, client: McpClient) -> Result<(), McpConnectError> {
        connect(client, self.reach)
    }

    fn install_command_line_tools(&self) {
        if !self
            .reach
            .permits("asking macOS to install the command line tools")
        {
            return;
        }
        if let Err(error) = Command::new("/usr/bin/xcode-select")
            .arg("--install")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
        {
            tracing::warn!(%error, "could not ask macOS to install the command line tools");
        }
    }

    fn uninstall_plugin(&self, harness: HarnessId, id: &str) -> Result<(), String> {
        if !self.reach.permits("running a harness's plugin uninstall") {
            return Ok(());
        }
        let command = runtime::harness_cli::find_command(
            harness,
            std::env::var_os("PATH").as_deref(),
            home_directory().as_deref(),
        );
        runtime::harness_cli::uninstall_plugin(harness, id, command.as_deref())
            .map_err(|error| error.to_string())?;
        // Amp loads every version Claude Code leaves in its cache: clear the ones it left.
        if harness == HarnessId::ClaudeCode
            && let Some(cache) = harnesses::plugins::plugin_cache(
                &harnesses::inventory::HarnessEnvironment::from_current_process(),
                harness,
            )
        {
            let removed = runtime::plugin_leftovers::remove_leftover_versions(&cache, id);
            tracing::info!(removed, "cleared plugin versions Claude Code left");
        }
        Ok(())
    }

    fn switch_plugin_skill(
        &self,
        harness: HarnessId,
        name: &str,
        enabled: bool,
    ) -> Result<(), String> {
        if !self
            .reach
            .permits("turning a harness's plugin skill off or on")
        {
            return Ok(());
        }
        // Amp has no switch of its own: a placeholder in its skills folder hides the plugin's.
        let environment = harnesses::inventory::HarnessEnvironment::from_current_process();
        if harnesses::skill_placeholders::folder(&environment, harness).is_some() {
            return if enabled {
                harnesses::skill_placeholders::remove(&environment, harness, name)
            } else {
                harnesses::skill_placeholders::write(&environment, harness, name)
            }
            .map_err(|error| error.to_string());
        }
        let command = runtime::harness_cli::find_command(
            harness,
            std::env::var_os("PATH").as_deref(),
            home_directory().as_deref(),
        );
        runtime::harness_cli::switch_plugin_skill(harness, name, enabled, command.as_deref())
            .map_err(|error| error.to_string())
    }
}

const MCP_SERVER_NAME: &str = "kitling";
fn bundled_cli() -> Option<PathBuf> {
    let executable = std::env::current_exe().ok()?;
    bundled_cli_beside(&executable)
}

fn bundled_cli_beside(executable: &Path) -> Option<PathBuf> {
    let directory = executable.parent()?;
    [
        directory.join("../Helpers").join(CLI_NAME),
        directory.join(CLI_NAME),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// The places a terminal finds `kitling` on macOS. Apps launched from the Dock get a minimal
/// PATH, so the usual install locations are checked directly. A sandboxed process looks only
/// under its own `home`, so what it shows never depends on the machine's system folders.
fn cli_candidates(home: Option<&Path>, access: Reach) -> Vec<PathBuf> {
    let mut candidates = match access {
        Reach::Machine => vec![
            PathBuf::from(CLI_LINK_PATH),
            PathBuf::from("/opt/homebrew/bin").join(CLI_NAME),
        ],
        Reach::Sandbox => Vec::new(),
    };
    if let Some(home) = home {
        candidates.push(home.join(".cargo/bin").join(CLI_NAME));
        candidates.push(home.join(".local/bin").join(CLI_NAME));
    }
    candidates
}

/// Where `kitling` is installed, if anywhere, given the install `candidates`, the bundled copy,
/// and the folder Cargo installs development builds in. A link to a binary that no longer
/// exists does not count. The first `kitling` found is what a terminal runs: it is this app's
/// only when it resolves to the bundled copy; a link elsewhere or a development build is
/// another copy of Kitling, and any other file is not Kitling's.
fn cli_install_among(
    candidates: &[PathBuf],
    bundled: Option<&Path>,
    cargo_bin: Option<&Path>,
) -> CliInstall {
    if let Some(found) = candidates.iter().find(|candidate| candidate.is_file()) {
        let bundled = bundled.and_then(|bundled| std::fs::canonicalize(bundled).ok());
        let target = std::fs::canonicalize(found).ok();
        if target.is_some() && target == bundled {
            return CliInstall::Installed(found.clone());
        }
        if found.is_symlink() || cargo_bin.is_some_and(|folder| found.starts_with(folder)) {
            return CliInstall::OtherCopy(found.clone());
        }
        return CliInstall::Foreign(found.clone());
    }
    if bundled.is_some() {
        CliInstall::NotInstalled
    } else {
        CliInstall::Unavailable
    }
}

fn cli_install(access: Reach) -> CliInstall {
    let home = home_directory();
    let cargo_bin = home.as_deref().map(|home| home.join(".cargo/bin"));
    cli_install_among(
        &cli_candidates(home.as_deref(), access),
        bundled_cli().as_deref(),
        cargo_bin.as_deref(),
    )
}

/// Links the bundled `kitling` at [`CLI_LINK_PATH`], replacing an earlier link. When the
/// folder needs administrator rights, macOS asks for them. A file that is not a link is left
/// alone. This blocks until the link is made or the person cancels, so run it off the main
/// thread. A sandboxed process links nothing and asks for nothing.
fn install_cli(access: Reach) -> Result<PathBuf, CliInstallError> {
    if !access.permits("linking the kitling command") {
        return Err(CliInstallError::Sandboxed);
    }
    let bundled = bundled_cli().ok_or(CliInstallError::Unavailable)?;
    let link = Path::new(CLI_LINK_PATH);
    if link.exists() && !link.is_symlink() {
        return Err(CliInstallError::Failed(format!(
            "{CLI_LINK_PATH} already exists and is not a link Kitling made."
        )));
    }
    if link_without_privileges(&bundled, link).is_ok() {
        return Ok(link.to_path_buf());
    }
    link_with_administrator_rights(&bundled, link)?;
    Ok(link.to_path_buf())
}

fn link_without_privileges(bundled: &Path, link: &Path) -> std::io::Result<()> {
    if link.is_symlink() {
        std::fs::remove_file(link)?;
    }
    std::os::unix::fs::symlink(bundled, link)
}

fn link_with_administrator_rights(bundled: &Path, link: &Path) -> Result<(), CliInstallError> {
    let directory = link.parent().unwrap_or_else(|| Path::new("/usr/local/bin"));
    let shell = format!(
        "mkdir -p {} && ln -sf {} {}",
        shell_quote(&directory.display().to_string()),
        shell_quote(&bundled.display().to_string()),
        shell_quote(&link.display().to_string()),
    );
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        applescript_escape(&shell)
    );
    let output = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|error| CliInstallError::Failed(error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    // osascript reports a cancelled password prompt as error -128.
    if message.contains("-128") {
        Err(CliInstallError::Cancelled)
    } else {
        Err(CliInstallError::Failed(message.trim().to_owned()))
    }
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

fn applescript_escape(value: &str) -> String {
    value.replace('\\', r"\\").replace('"', "\\\"")
}

fn settings_path(client: McpClient) -> Option<PathBuf> {
    if let Some(home) = harness_home_override() {
        return Some(settings_path_in(client, &home));
    }
    settings_path_from(
        client,
        &harnesses::inventory::HarnessEnvironment::from_current_process(),
    )
}

fn settings_path_from(
    client: McpClient,
    environment: &harnesses::inventory::HarnessEnvironment,
) -> Option<PathBuf> {
    let folder = |harness| {
        environment
            .configuration_root(harness)
            .map(Path::to_path_buf)
    };
    match client {
        // `.claude.json` sits beside `~/.claude`, or inside `CLAUDE_CONFIG_DIR` when set.
        McpClient::ClaudeCode => if environment
            .configuration_root_variable(HarnessId::ClaudeCode)
            .is_some()
        {
            folder(HarnessId::ClaudeCode)
        } else {
            environment.home_dir().map(Path::to_path_buf)
        }
        .map(|directory| directory.join(".claude.json")),
        McpClient::Codex => folder(HarnessId::Codex).map(|directory| directory.join("config.toml")),
        McpClient::Cursor => folder(HarnessId::Cursor).map(|directory| directory.join("mcp.json")),
        McpClient::OpenCode => {
            folder(HarnessId::OpenCode).map(|directory| opencode_config_file(&directory))
        }
        McpClient::Pi => folder(HarnessId::Pi).map(|directory| directory.join("mcp.json")),
        McpClient::Gemini => {
            folder(HarnessId::Gemini).map(|directory| directory.join("settings.json"))
        }
        McpClient::Copilot => {
            folder(HarnessId::Copilot).map(|directory| directory.join("mcp-config.json"))
        }
        McpClient::Cline => {
            folder(HarnessId::Cline).map(|directory| cline_settings_file(&directory))
        }
        McpClient::Kiro => folder(HarnessId::Kiro).map(|directory| kiro_settings_file(&directory)),
        McpClient::Amp => folder(HarnessId::Amp).map(|directory| amp_settings_file(&directory)),
        McpClient::Antigravity => {
            folder(HarnessId::Antigravity).map(|directory| directory.join("mcp_config.json"))
        }
    }
}

fn settings_path_in(client: McpClient, home: &Path) -> PathBuf {
    match client {
        McpClient::ClaudeCode => home.join(".claude.json"),
        McpClient::Codex => home.join(".codex").join("config.toml"),
        McpClient::Cursor => home.join(".cursor").join("mcp.json"),
        McpClient::OpenCode => opencode_config_file(&home.join(".config").join("opencode")),
        McpClient::Pi => home.join(".pi").join("agent").join("mcp.json"),
        McpClient::Gemini => home.join(".gemini").join("settings.json"),
        McpClient::Copilot => home.join(".copilot").join("mcp-config.json"),
        McpClient::Cline => cline_settings_file(&home.join(".cline")),
        McpClient::Kiro => kiro_settings_file(&home.join(".kiro")),
        McpClient::Amp => amp_settings_file(&home.join(".config").join("amp")),
        McpClient::Antigravity => home.join(".gemini").join("config").join("mcp_config.json"),
    }
}

const OPENCODE_CONFIG_FILES: [&str; 3] = ["opencode.jsonc", "opencode.json", "config.json"];

fn opencode_config_file(directory: &Path) -> PathBuf {
    OPENCODE_CONFIG_FILES
        .iter()
        .map(|name| directory.join(name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| directory.join("opencode.json"))
}

/// Cline's CLI and its editor extensions share one file under `~/.cline`.
fn cline_settings_file(directory: &Path) -> PathBuf {
    directory
        .join("data")
        .join("settings")
        .join("cline_mcp_settings.json")
}

/// Kiro's editor and `kiro-cli` share one file.
fn kiro_settings_file(directory: &Path) -> PathBuf {
    directory.join("settings").join("mcp.json")
}

/// Amp reads `settings.jsonc` or `settings.json`; a new one is `settings.json`.
fn amp_settings_file(directory: &Path) -> PathBuf {
    let commented = directory.join("settings.jsonc");
    if commented.is_file() {
        commented
    } else {
        directory.join("settings.json")
    }
}

fn connection(client: McpClient) -> McpConnection {
    settings_path(client).map_or(McpConnection::Unknown, |path| connection_at(client, &path))
}

fn connection_at(client: McpClient, path: &Path) -> McpConnection {
    if client == McpClient::Pi {
        match pi_adapter_installed(path) {
            Some(true) => {}
            Some(false) => return McpConnection::NeedsExtension,
            None => return McpConnection::Unknown,
        }
    }
    match std::fs::read_to_string(path) {
        Ok(contents) => match client {
            McpClient::ClaudeCode => claude_code_connection(&contents),
            McpClient::Codex => codex_connection(&contents),
            McpClient::Cursor
            | McpClient::Pi
            | McpClient::Gemini
            | McpClient::Copilot
            | McpClient::Cline
            | McpClient::Kiro
            | McpClient::Antigravity => mcp_servers_connection(&contents),
            McpClient::OpenCode => opencode_connection(&contents),
            McpClient::Amp => amp_connection(&contents),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => McpConnection::NotConnected,
        Err(_) => McpConnection::Unknown,
    }
}

fn claude_code_connection(contents: &str) -> McpConnection {
    let Ok(settings) = serde_json::from_str::<serde_json::Value>(contents) else {
        return McpConnection::Unknown;
    };
    let registers = |value: &serde_json::Value| {
        value
            .get("mcpServers")
            .and_then(|servers| servers.get(MCP_SERVER_NAME))
            .is_some()
    };
    if registers(&settings) {
        return McpConnection::Connected;
    }
    let in_a_project = settings
        .get("projects")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|projects| projects.values().any(registers));
    if in_a_project {
        McpConnection::SomeProjects
    } else {
        McpConnection::NotConnected
    }
}

fn codex_connection(contents: &str) -> McpConnection {
    let Ok(settings) = contents.parse::<toml::Table>() else {
        return McpConnection::Unknown;
    };
    let registered = settings
        .get("mcp_servers")
        .and_then(toml::Value::as_table)
        .is_some_and(|servers| servers.contains_key(MCP_SERVER_NAME));
    if registered {
        McpConnection::Connected
    } else {
        McpConnection::NotConnected
    }
}

const PI_MCP_ADAPTER: &str = "pi-mcp-adapter";

/// Whether Pi's `settings.json`, beside its `mcp.json` at `mcp_json`, lists the
/// `pi-mcp-adapter` package; `None` when the file cannot be read or parsed. No settings file
/// means no packages.
fn pi_adapter_installed(mcp_json: &Path) -> Option<bool> {
    let settings = mcp_json.with_file_name("settings.json");
    match std::fs::read_to_string(settings) {
        Ok(contents) => pi_settings_list_adapter(&contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

fn pi_settings_list_adapter(contents: &str) -> Option<bool> {
    let settings = serde_json::from_str::<serde_json::Value>(contents).ok()?;
    let Some(packages) = settings
        .get("packages")
        .and_then(serde_json::Value::as_array)
    else {
        return Some(false);
    };
    Some(packages.iter().any(|package| {
        package
            .as_str()
            .or_else(|| package.get("source").and_then(serde_json::Value::as_str))
            .and_then(|source| source.strip_prefix("npm:"))
            .is_some_and(|name| {
                name == PI_MCP_ADAPTER
                    || name
                        .strip_prefix(PI_MCP_ADAPTER)
                        .is_some_and(|version| version.starts_with('@'))
            })
    }))
}

/// Reads a settings file's `mcpServers`, comments and trailing commas allowed (Gemini CLI's
/// `settings.json` may hold them).
fn mcp_servers_connection(contents: &str) -> McpConnection {
    if contents.trim().is_empty() {
        return McpConnection::NotConnected;
    }
    let Ok(settings) = json5::from_str::<serde_json::Value>(contents) else {
        return McpConnection::Unknown;
    };
    if settings
        .get("mcpServers")
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .is_some()
    {
        McpConnection::Connected
    } else {
        McpConnection::NotConnected
    }
}

/// Amp keeps its servers under the dotted key `amp.mcpServers` of its JSONC settings.
fn amp_connection(contents: &str) -> McpConnection {
    if contents.trim().is_empty() {
        return McpConnection::NotConnected;
    }
    let Ok(settings) = json5::from_str::<serde_json::Value>(contents) else {
        return McpConnection::Unknown;
    };
    if settings
        .get("amp.mcpServers")
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .is_some()
    {
        McpConnection::Connected
    } else {
        McpConnection::NotConnected
    }
}

fn opencode_connection(contents: &str) -> McpConnection {
    if contents.trim().is_empty() {
        return McpConnection::NotConnected;
    }
    let Ok(settings) = json5::from_str::<serde_json::Value>(contents) else {
        return McpConnection::Unknown;
    };
    let Some(mcp) = settings.get("mcp") else {
        return McpConnection::NotConnected;
    };
    let registered = mcp
        .get("servers")
        .and_then(|servers| servers.get(MCP_SERVER_NAME))
        .or_else(|| mcp.get(MCP_SERVER_NAME))
        .is_some();
    if registered {
        McpConnection::Connected
    } else {
        McpConnection::NotConnected
    }
}

const fn empty_settings(client: McpClient) -> &'static str {
    match client {
        McpClient::Codex => "",
        McpClient::Cursor
        | McpClient::Pi
        | McpClient::Gemini
        | McpClient::Copilot
        | McpClient::Cline
        | McpClient::Kiro
        | McpClient::Antigravity => "{\n  \"mcpServers\": {}\n}\n",
        McpClient::ClaudeCode | McpClient::OpenCode | McpClient::Amp => "{}\n",
    }
}

fn open_settings_file(client: McpClient, access: Reach) -> std::io::Result<()> {
    if !access.permits("opening a settings file in the default editor") {
        return Ok(());
    }
    let path = settings_path(client).ok_or_else(|| std::io::Error::other("no home folder"))?;
    if !path.exists() {
        if let Some(directory) = path.parent() {
            std::fs::create_dir_all(directory)?;
        }
        std::fs::write(&path, empty_settings(client))?;
    }
    Command::new("open")
        .arg("-t")
        .arg(&path)
        .spawn()
        .map(|_| ())
}

const CODEX_KITLING_TABLE: &str =
    "[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\", \"--agent\", \"codex\"]\n";

fn connect(client: McpClient, access: Reach) -> Result<(), McpConnectError> {
    match client {
        McpClient::ClaudeCode if !access.permits("running claude mcp add") => {
            Err(McpConnectError::Sandboxed)
        }
        McpClient::OpenCode if !access.permits("running opencode mcp add") => {
            Err(McpConnectError::Sandboxed)
        }
        McpClient::Amp if !access.permits("running amp mcp add") => Err(McpConnectError::Sandboxed),
        McpClient::ClaudeCode => run_mcp_add(
            "claude",
            &CLAUDE_HOME_LOCATIONS,
            &[
                "mcp",
                "add",
                "--scope",
                "user",
                MCP_SERVER_NAME,
                "--",
                CLI_NAME,
                "mcp",
                "--agent",
                "claude-code",
            ],
        ),
        // OpenCode's and Amp's own commands write whichever config shape the installed version
        // reads, and keep the comments of Amp's JSONC settings.
        McpClient::OpenCode | McpClient::Amp if connection(client) == McpConnection::Connected => {
            Ok(())
        }
        McpClient::OpenCode => run_mcp_add(
            "opencode",
            &OPENCODE_HOME_LOCATIONS,
            &[
                "mcp",
                "add",
                MCP_SERVER_NAME,
                "--global",
                "--",
                CLI_NAME,
                "mcp",
                "--agent",
                "opencode",
            ],
        ),
        McpClient::Amp => run_mcp_add(
            "amp",
            &AMP_HOME_LOCATIONS,
            &[
                "mcp",
                "add",
                MCP_SERVER_NAME,
                "--",
                CLI_NAME,
                "mcp",
                "--agent",
                "amp",
            ],
        ),
        McpClient::Codex => add_kitling_to_settings_file(&settings_file(client)?, |existing| {
            Ok(codex_config_with_kitling(existing))
        }),
        McpClient::Cursor
        | McpClient::Gemini
        | McpClient::Copilot
        | McpClient::Cline
        | McpClient::Kiro
        | McpClient::Antigravity => {
            add_kitling_to_settings_file(&settings_file(client)?, |existing| {
                mcp_servers_with_kitling(existing, kitling_server_entry(client))
            })
        }
        McpClient::Pi => {
            let path = settings_file(client)?;
            if pi_adapter_installed(&path) != Some(true) {
                return Err(McpConnectError::NeedsExtension(
                    "Pi needs the pi-mcp-adapter extension first: run pi install npm:pi-mcp-adapter",
                ));
            }
            add_kitling_to_settings_file(&path, |existing| {
                mcp_servers_with_kitling(existing, kitling_server_entry(client))
            })
        }
    }
}

/// The `kitling` entry a tool's `mcpServers` gets: `kitling mcp --agent <harness>`, plus the
/// fields the tool requires. Copilot CLI needs `tools`; Cline's documented entry states
/// `disabled` and `autoApprove`.
fn kitling_server_entry(client: McpClient) -> serde_json::Value {
    let args = serde_json::json!(["mcp", "--agent", client.harness().wire_value()]);
    match client {
        McpClient::Copilot => serde_json::json!({
            "type": "local",
            "command": CLI_NAME,
            "args": args,
            "tools": ["*"],
        }),
        McpClient::Cline => serde_json::json!({
            "command": CLI_NAME,
            "args": args,
            "disabled": false,
            "autoApprove": [],
        }),
        _ => serde_json::json!({ "command": CLI_NAME, "args": args }),
    }
}

fn settings_file(client: McpClient) -> Result<PathBuf, McpConnectError> {
    settings_path(client).ok_or_else(|| McpConnectError::Io("no home folder".to_owned()))
}

const CLAUDE_HOME_LOCATIONS: [&str; 2] = [".claude/local/claude", ".local/bin/claude"];
const OPENCODE_HOME_LOCATIONS: [&str; 3] = [
    ".opencode/bin/opencode",
    ".local/bin/opencode",
    ".bun/bin/opencode",
];
const AMP_HOME_LOCATIONS: [&str; 3] = [".amp/bin/amp", ".local/bin/amp", ".bun/bin/amp"];

fn run_mcp_add(
    program: &'static str,
    home_locations: &[&str],
    args: &[&str],
) -> Result<(), McpConnectError> {
    let home = home_directory();
    let path_variable = std::env::var_os("PATH");
    let found = command_candidates(
        program,
        home_locations,
        home.as_deref(),
        path_variable.as_deref(),
    )
    .into_iter()
    .find(|candidate| candidate.is_file())
    .ok_or(McpConnectError::CommandNotFound(program))?;
    let output = Command::new(&found)
        .args(args)
        .env("PATH", child_path(&found, path_variable.as_deref()))
        .stdin(std::process::Stdio::null())
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    if stderr.contains("already exists") || stdout.contains("already exists") {
        return Ok(());
    }
    let message = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(McpConnectError::CommandFailed(message.to_owned()))
}

fn command_candidates(
    program: &str,
    home_locations: &[&str],
    home: Option<&Path>,
    path_variable: Option<&std::ffi::OsStr>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = path_variable.map_or_default(|value| {
        std::env::split_paths(value)
            .filter(|directory| !directory.as_os_str().is_empty())
            .map(|directory| directory.join(program))
            .collect()
    });
    if let Some(home) = home {
        candidates.extend(home_locations.iter().map(|location| home.join(location)));
    }
    candidates.push(Path::new("/opt/homebrew/bin").join(program));
    candidates.push(Path::new("/usr/local/bin").join(program));
    candidates
}

fn child_path(program: &Path, path_variable: Option<&std::ffi::OsStr>) -> std::ffi::OsString {
    let mut directories: Vec<PathBuf> = program
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .collect();
    directories.push(PathBuf::from("/opt/homebrew/bin"));
    directories.push(PathBuf::from("/usr/local/bin"));
    if let Some(value) = path_variable {
        directories.extend(std::env::split_paths(value));
    }
    std::env::join_paths(directories).unwrap_or_else(|_| path_variable.unwrap_or_default().into())
}

fn add_kitling_to_settings_file(
    path: &Path,
    with_kitling: impl FnOnce(&str) -> Result<Option<String>, McpConnectError>,
) -> Result<(), McpConnectError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error.into()),
    };
    let Some(updated) = with_kitling(&existing)? else {
        return Ok(());
    };
    let target = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let directory = target
        .parent()
        .ok_or_else(|| McpConnectError::Io("the settings file has no folder".to_owned()))?;
    std::fs::create_dir_all(directory)?;
    let file_name = target
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let temporary = directory.join(format!(".{file_name}.kitling-tmp"));
    std::fs::write(&temporary, updated)?;
    if let Ok(metadata) = std::fs::metadata(&target) {
        std::fs::set_permissions(&temporary, metadata.permissions())?;
    }
    std::fs::rename(&temporary, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })?;
    Ok(())
}

fn codex_config_with_kitling(existing: &str) -> Option<String> {
    let registered = codex_connection(existing) == McpConnection::Connected
        || existing
            .lines()
            .any(|line| line.trim() == "[mcp_servers.kitling]");
    if registered {
        return None;
    }
    let separator = if existing.is_empty() {
        ""
    } else if existing.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    Some(format!("{existing}{separator}{CODEX_KITLING_TABLE}"))
}

fn mcp_servers_with_kitling(
    existing: &str,
    entry: serde_json::Value,
) -> Result<Option<String>, McpConnectError> {
    let mut settings = if existing.trim().is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str::<serde_json::Value>(existing).map_err(|error| {
            McpConnectError::Io(format!("its settings file isn’t plain JSON: {error}"))
        })?
    };
    let not_an_object = || McpConnectError::Io("its settings file isn’t a JSON object".to_owned());
    let servers = settings
        .as_object_mut()
        .ok_or_else(not_an_object)?
        .entry("mcpServers")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
        .as_object_mut()
        .ok_or_else(not_an_object)?;
    if servers.contains_key(MCP_SERVER_NAME) {
        return Ok(None);
    }
    servers.insert(MCP_SERVER_NAME.to_owned(), entry);
    let mut updated = serde_json::to_string_pretty(&settings)
        .map_err(|error| McpConnectError::Io(error.to_string()))?;
    updated.push('\n');
    Ok(Some(updated))
}

#[cfg(test)]
const UNIT_TEST_HARNESS_HOME: &str = "/nonexistent/kitling-unit-test-home";

fn harness_home_override() -> Option<PathBuf> {
    #[cfg(test)]
    let home = Some(std::ffi::OsString::from(UNIT_TEST_HARNESS_HOME));
    #[cfg(not(test))]
    let home = std::env::var_os("KITLING_HARNESS_HOME");
    home.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn home_directory() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sandboxed_process_links_no_command_and_runs_no_program() {
        // Refused before the bundled copy or the link is looked at, and before `claude` is
        // looked for on the PATH.
        assert!(matches!(
            install_cli(Reach::Sandbox),
            Err(CliInstallError::Sandboxed)
        ));
        for client in [McpClient::ClaudeCode, McpClient::OpenCode, McpClient::Amp] {
            assert!(matches!(
                connect(client, Reach::Sandbox),
                Err(McpConnectError::Sandboxed)
            ));
        }
        // Opening the file would start the default editor; creating it would write outside the
        // sandbox when the tool's folder variable points elsewhere.
        assert!(open_settings_file(McpClient::Codex, Reach::Sandbox).is_ok());
    }

    #[test]
    fn a_sandboxed_process_looks_for_the_command_only_under_its_home() {
        let home = Path::new("/sandbox/home");
        let granted = cli_candidates(Some(home), Reach::Machine);
        assert!(granted.contains(&PathBuf::from(CLI_LINK_PATH)));
        let sandboxed = cli_candidates(Some(home), Reach::Sandbox);
        assert!(!sandboxed.is_empty());
        assert!(
            sandboxed
                .iter()
                .all(|candidate| candidate.starts_with(home)),
            "{sandboxed:?}"
        );
    }

    #[test]
    fn claude_code_connection_reads_user_and_project_scopes() {
        assert_eq!(
            claude_code_connection(r#"{"mcpServers":{"kitling":{"command":"kitling"}}}"#),
            McpConnection::Connected
        );
        assert_eq!(
            claude_code_connection(
                r#"{"projects":{"/repo":{"mcpServers":{"kitling":{"command":"kitling"}}}}}"#
            ),
            McpConnection::SomeProjects
        );
        assert_eq!(
            claude_code_connection(r#"{"mcpServers":{"other":{}}}"#),
            McpConnection::NotConnected
        );
        assert_eq!(claude_code_connection("not json"), McpConnection::Unknown);
    }

    #[test]
    fn codex_connection_reads_the_mcp_servers_table() {
        assert_eq!(
            codex_connection(
                "model = \"o3\"\n[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\"]\n"
            ),
            McpConnection::Connected
        );
        assert_eq!(
            codex_connection("[mcp_servers.other]\ncommand = \"x\"\n"),
            McpConnection::NotConnected
        );
        assert_eq!(codex_connection(""), McpConnection::NotConnected);
        assert_eq!(codex_connection("[broken"), McpConnection::Unknown);
    }

    #[test]
    fn unit_tests_never_resolve_the_real_settings_files() {
        for client in McpClient::ALL {
            assert_eq!(
                settings_path(client).map(|path| path.starts_with(UNIT_TEST_HARNESS_HOME)),
                Some(true)
            );
        }
    }

    #[test]
    fn connections_are_read_from_the_settings_files_under_a_harness_home() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        std::fs::create_dir_all(home.path().join(".pi/agent"))?;
        std::fs::write(
            home.path().join(".pi/agent/settings.json"),
            r#"{"packages":["npm:pi-mcp-adapter"]}"#,
        )?;
        for client in McpClient::ALL {
            assert_eq!(
                connection_at(client, &settings_path_in(client, home.path())),
                McpConnection::NotConnected
            );
        }
        std::fs::write(
            home.path().join(".claude.json"),
            r#"{"mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
        )?;
        std::fs::create_dir_all(home.path().join(".codex"))?;
        std::fs::write(
            home.path().join(".codex/config.toml"),
            "[mcp_servers.kitling]\ncommand = \"kitling\"\n",
        )?;
        std::fs::create_dir_all(home.path().join(".cursor"))?;
        std::fs::write(
            home.path().join(".cursor/mcp.json"),
            r#"{"mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
        )?;
        std::fs::create_dir_all(home.path().join(".config/opencode"))?;
        std::fs::write(
            home.path().join(".config/opencode/opencode.jsonc"),
            "{\n  // added by opencode mcp add\n  \"mcp\": { \"servers\": { \"kitling\": { \"type\": \"local\", \"command\": [\"kitling\", \"mcp\"] }, }, },\n}\n",
        )?;
        std::fs::write(
            home.path().join(".pi/agent/mcp.json"),
            r#"{"mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
        )?;
        for folder in [
            ".gemini/config",
            ".gemini",
            ".copilot",
            ".cline/data/settings",
            ".kiro/settings",
            ".config/amp",
        ] {
            std::fs::create_dir_all(home.path().join(folder))?;
        }
        for file in [
            ".gemini/config/mcp_config.json",
            ".gemini/settings.json",
            ".copilot/mcp-config.json",
            ".cline/data/settings/cline_mcp_settings.json",
            ".kiro/settings/mcp.json",
        ] {
            std::fs::write(
                home.path().join(file),
                r#"{"mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
            )?;
        }
        std::fs::write(
            home.path().join(".config/amp/settings.json"),
            r#"{"amp.mcpServers":{"kitling":{"command":"kitling","args":["mcp"]}}}"#,
        )?;
        for client in McpClient::ALL {
            assert_eq!(
                connection_at(client, &settings_path_in(client, home.path())),
                McpConnection::Connected
            );
        }
        Ok(())
    }

    #[test]
    fn mcp_servers_connection_reads_server_names() {
        assert_eq!(
            mcp_servers_connection(r#"{"mcpServers":{"kitling":{"command":"kitling"}}}"#),
            McpConnection::Connected
        );
        assert_eq!(
            mcp_servers_connection(r#"{"mcpServers":{"context7":{}}}"#),
            McpConnection::NotConnected
        );
        assert_eq!(mcp_servers_connection(""), McpConnection::NotConnected);
        assert_eq!(mcp_servers_connection("{broken"), McpConnection::Unknown);
    }

    #[test]
    fn opencode_connection_reads_both_config_shapes_with_comments() {
        assert_eq!(
            opencode_connection(r#"{"mcp":{"servers":{"kitling":{"type":"local"}}}}"#),
            McpConnection::Connected
        );
        assert_eq!(
            opencode_connection(r#"{"mcp":{"kitling":{"type":"local","enabled":true}}}"#),
            McpConnection::Connected
        );
        assert_eq!(
            opencode_connection("{\n  // theme\n  \"theme\": \"dark\",\n}"),
            McpConnection::NotConnected
        );
        assert_eq!(
            opencode_connection(r#"{"mcp":{"servers":{"other":{}}}}"#),
            McpConnection::NotConnected
        );
        assert_eq!(opencode_connection(""), McpConnection::NotConnected);
        assert_eq!(opencode_connection("{broken"), McpConnection::Unknown);
    }

    #[test]
    fn opencode_prefers_an_existing_jsonc_config_then_opencode_json() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        assert_eq!(
            opencode_config_file(directory.path()),
            directory.path().join("opencode.json")
        );
        std::fs::write(directory.path().join("config.json"), "{}")?;
        assert_eq!(
            opencode_config_file(directory.path()),
            directory.path().join("config.json")
        );
        std::fs::write(directory.path().join("opencode.jsonc"), "{}")?;
        assert_eq!(
            opencode_config_file(directory.path()),
            directory.path().join("opencode.jsonc")
        );
        Ok(())
    }

    #[test]
    fn mcp_servers_with_kitling_keeps_other_servers_and_is_idempotent() {
        let existing = r#"{"mcpServers":{"context7":{"command":"npx"}},"other":1}"#;
        let updated = mcp_servers_with_kitling(existing, kitling_server_entry(McpClient::Cursor))
            .ok()
            .flatten();
        let parsed = updated
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
        assert_eq!(
            parsed,
            Some(serde_json::json!({
                "mcpServers": {
                    "context7": { "command": "npx" },
                    "kitling": { "command": "kitling", "args": ["mcp", "--agent", "cursor"] },
                },
                "other": 1,
            }))
        );
        assert!(matches!(
            updated.as_deref().map(|existing| mcp_servers_with_kitling(
                existing,
                kitling_server_entry(McpClient::Cursor)
            )),
            Some(Ok(None))
        ));
        assert_eq!(
            mcp_servers_with_kitling("", kitling_server_entry(McpClient::Cursor))
                .ok()
                .flatten()
                .as_deref()
                .map(mcp_servers_connection),
            Some(McpConnection::Connected)
        );
    }

    const NOT_PLAIN_JSON: &str = "its settings file isn’t plain JSON";
    const NOT_AN_OBJECT: &str = "its settings file isn’t a JSON object";

    /// Asserts the settings file was refused for `reason`, not for some other failure.
    #[track_caller]
    fn assert_refused<T: std::fmt::Debug>(result: &Result<T, McpConnectError>, reason: &str) {
        assert!(
            matches!(result, Err(McpConnectError::Io(message)) if message.starts_with(reason)),
            "{result:?}"
        );
    }

    /// A file Kitling cannot parse is left alone rather than replaced, so nothing the person
    /// wrote is lost.
    #[test]
    fn mcp_servers_with_kitling_refuses_a_file_it_cannot_read() -> std::io::Result<()> {
        let add = |existing: &str| {
            mcp_servers_with_kitling(existing, kitling_server_entry(McpClient::Cursor))
        };
        assert_refused(&add("{broken"), NOT_PLAIN_JSON);
        assert_refused(&add("[]"), NOT_AN_OBJECT);
        assert_refused(&add(r#"{"mcpServers":[]}"#), NOT_AN_OBJECT);

        let home = tempfile::tempdir()?;
        let path = settings_path_in(McpClient::Cursor, home.path());
        std::fs::create_dir_all(home.path().join(".cursor"))?;
        std::fs::write(&path, "{broken")?;
        assert_refused(&add_kitling_to_settings_file(&path, add), NOT_PLAIN_JSON);
        assert_eq!(std::fs::read_to_string(&path)?, "{broken");
        Ok(())
    }

    #[test]
    fn settings_paths_follow_the_harness_environment() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let environment = harnesses::inventory::HarnessEnvironment::for_home(home.path());
        for client in McpClient::ALL {
            assert_eq!(
                settings_path_from(client, &environment),
                Some(settings_path_in(client, home.path())),
                "{client:?}"
            );
        }
        Ok(())
    }

    /// Each tool's own required fields come with the entry, and the entry reads back as
    /// connected from the file it was written to.
    #[test]
    fn adding_kitling_writes_each_tools_entry_into_its_own_file() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        for client in [
            McpClient::Gemini,
            McpClient::Copilot,
            McpClient::Cline,
            McpClient::Kiro,
        ] {
            let path = settings_path_in(client, home.path());
            assert!(
                add_kitling_to_settings_file(&path, |existing| {
                    mcp_servers_with_kitling(existing, kitling_server_entry(client))
                })
                .is_ok(),
                "{client:?}"
            );
            assert_eq!(connection_at(client, &path), McpConnection::Connected);
        }
        let copilot: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(
            settings_path_in(McpClient::Copilot, home.path()),
        )?)
        .map_err(std::io::Error::other)?;
        assert_eq!(
            copilot["mcpServers"]["kitling"],
            serde_json::json!({
                "type": "local",
                "command": "kitling",
                "args": ["mcp", "--agent", "copilot"],
                "tools": ["*"],
            })
        );
        Ok(())
    }

    /// Gemini CLI keeps every setting in one file: adding Kitling keeps the others in place.
    #[test]
    fn adding_kitling_to_gemini_keeps_its_other_settings_in_order() {
        let existing = r#"{"theme":"Dracula","mcpServers":{"context7":{"command":"npx"}},"general":{"vimMode":true}}"#;
        let updated = mcp_servers_with_kitling(existing, kitling_server_entry(McpClient::Gemini))
            .ok()
            .flatten()
            .unwrap_or_default();
        let keys: Vec<String> =
            serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&updated)
                .map_or_default(|settings| settings.keys().cloned().collect());
        assert_eq!(keys, ["theme", "mcpServers", "general"]);
        assert_eq!(mcp_servers_connection(&updated), McpConnection::Connected);
        // A file with comments is refused, not rewritten without them.
        assert_refused(
            &mcp_servers_with_kitling(
                "{\n  // mine\n  \"theme\": \"Dracula\"\n}",
                kitling_server_entry(McpClient::Gemini),
            ),
            NOT_PLAIN_JSON,
        );
    }

    #[test]
    fn amp_connection_reads_its_dotted_key_with_comments() {
        assert_eq!(
            amp_connection(
                "{\n  // mine\n  \"amp.mcpServers\": { \"kitling\": { \"command\": \"kitling\" }, },\n}"
            ),
            McpConnection::Connected
        );
        assert_eq!(
            amp_connection(r#"{"mcpServers":{"kitling":{}}}"#),
            McpConnection::NotConnected,
            "Amp reads only amp.mcpServers"
        );
        assert_eq!(amp_connection(""), McpConnection::NotConnected);
        assert_eq!(amp_connection("{broken"), McpConnection::Unknown);
    }

    #[test]
    fn amp_prefers_an_existing_settings_jsonc() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        assert_eq!(
            amp_settings_file(directory.path()),
            directory.path().join("settings.json")
        );
        std::fs::write(directory.path().join("settings.jsonc"), "{}")?;
        assert_eq!(
            amp_settings_file(directory.path()),
            directory.path().join("settings.jsonc")
        );
        Ok(())
    }

    #[test]
    fn adding_kitling_to_cursor_creates_mcp_json() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let path = settings_path_in(McpClient::Cursor, home.path());
        assert!(
            add_kitling_to_settings_file(&path, |existing| {
                mcp_servers_with_kitling(existing, kitling_server_entry(McpClient::Cursor))
            })
            .is_ok()
        );
        assert_eq!(
            connection_at(McpClient::Cursor, &path),
            McpConnection::Connected
        );
        Ok(())
    }

    #[test]
    fn opencode_is_looked_for_on_the_path_then_in_its_install_folder() {
        let path_variable = std::env::join_paths(["/first/bin"]).ok();
        let candidates = command_candidates(
            "opencode",
            &OPENCODE_HOME_LOCATIONS,
            Some(Path::new("/home/me")),
            path_variable.as_deref(),
        );
        let expected: Vec<PathBuf> = [
            "/first/bin/opencode",
            "/home/me/.opencode/bin/opencode",
            "/home/me/.local/bin/opencode",
            "/home/me/.bun/bin/opencode",
            "/opt/homebrew/bin/opencode",
            "/usr/local/bin/opencode",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(candidates, expected);
    }

    #[test]
    fn pi_settings_name_the_adapter_by_source() {
        assert_eq!(
            pi_settings_list_adapter(r#"{"packages":["npm:pi-mcp-adapter"]}"#),
            Some(true)
        );
        assert_eq!(
            pi_settings_list_adapter(r#"{"packages":["npm:pi-mcp-adapter@7.0.1"]}"#),
            Some(true)
        );
        assert_eq!(
            pi_settings_list_adapter(r#"{"packages":[{"source":"npm:pi-mcp-adapter"}]}"#),
            Some(true)
        );
        assert_eq!(
            pi_settings_list_adapter(r#"{"packages":["npm:pi-mcp-adapter-fork"]}"#),
            Some(false)
        );
        assert_eq!(
            pi_settings_list_adapter(r#"{"defaultModel":"x"}"#),
            Some(false)
        );
        assert_eq!(pi_settings_list_adapter("{broken"), None);
    }

    #[test]
    fn pi_connects_only_once_its_adapter_is_installed() -> std::io::Result<()> {
        let home = tempfile::tempdir()?;
        let agent = home.path().join(".pi/agent");
        let path = settings_path_in(McpClient::Pi, home.path());
        assert_eq!(
            connection_at(McpClient::Pi, &path),
            McpConnection::NeedsExtension
        );

        std::fs::create_dir_all(&agent)?;
        std::fs::write(agent.join("settings.json"), r#"{"packages":[]}"#)?;
        std::fs::write(&path, r#"{"mcpServers":{"context7":{"command":"npx"}}}"#)?;
        assert_eq!(
            connection_at(McpClient::Pi, &path),
            McpConnection::NeedsExtension
        );

        std::fs::write(
            agent.join("settings.json"),
            r#"{"packages":["npm:pi-mcp-adapter"]}"#,
        )?;
        assert_eq!(
            connection_at(McpClient::Pi, &path),
            McpConnection::NotConnected
        );
        assert!(
            add_kitling_to_settings_file(&path, |existing| mcp_servers_with_kitling(
                existing,
                kitling_server_entry(McpClient::Pi)
            ))
            .is_ok()
        );
        assert_eq!(
            connection_at(McpClient::Pi, &path),
            McpConnection::Connected
        );
        let servers = serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(&path)?)
            .ok()
            .and_then(|settings| settings.get("mcpServers").cloned());
        assert_eq!(
            servers,
            Some(serde_json::json!({
                "context7": { "command": "npx" },
                "kitling": { "command": "kitling", "args": ["mcp", "--agent", "pi"] },
            }))
        );
        Ok(())
    }

    #[test]
    fn the_bundled_cli_is_found_in_helpers_or_beside_a_development_binary() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let macos = root.path().join("Kitling.app/Contents/MacOS");
        let helpers = root.path().join("Kitling.app/Contents/Helpers");
        std::fs::create_dir_all(&macos)?;
        std::fs::create_dir_all(&helpers)?;
        let executable = macos.join("Kitling");
        assert_eq!(bundled_cli_beside(&executable), None);

        std::fs::write(helpers.join(CLI_NAME), "")?;
        assert_eq!(
            bundled_cli_beside(&executable).map(|path| path.ends_with("Helpers/kitling")),
            Some(true)
        );

        let target = root.path().join("target/debug");
        std::fs::create_dir_all(&target)?;
        std::fs::write(target.join(CLI_NAME), "")?;
        assert_eq!(
            bundled_cli_beside(&target.join("kitling-desktop")),
            Some(target.join(CLI_NAME))
        );
        Ok(())
    }

    #[test]
    fn cli_install_is_ours_only_when_it_resolves_to_the_bundled_copy() -> std::io::Result<()> {
        let root = tempfile::tempdir()?;
        let bin = root.path().join("bin");
        let linked = bin.join(CLI_NAME);
        let candidates = vec![linked.clone()];
        let helpers = root.path().join("Helpers");
        let bundled = helpers.join(CLI_NAME);
        let cargo_bin = root.path().join(".cargo/bin");

        assert_eq!(
            cli_install_among(&candidates, None, None),
            CliInstall::Unavailable
        );
        assert_eq!(
            cli_install_among(&candidates, Some(&bundled), None),
            CliInstall::NotInstalled
        );
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(&helpers)?;
        std::fs::write(&bundled, "")?;

        // A plain file Kitling didn't put there.
        std::fs::write(&linked, "")?;
        assert_eq!(
            cli_install_among(&candidates, Some(&bundled), Some(&cargo_bin)),
            CliInstall::Foreign(linked.clone())
        );

        // A link to this app's bundled copy.
        std::fs::remove_file(&linked)?;
        std::os::unix::fs::symlink(&bundled, &linked)?;
        assert_eq!(
            cli_install_among(&candidates, Some(&bundled), Some(&cargo_bin)),
            CliInstall::Installed(linked.clone())
        );

        // A link to another Kitling.app's copy.
        let other = root.path().join("Other.app/Contents/Helpers");
        std::fs::create_dir_all(&other)?;
        std::fs::write(other.join(CLI_NAME), "")?;
        std::fs::remove_file(&linked)?;
        std::os::unix::fs::symlink(other.join(CLI_NAME), &linked)?;
        assert_eq!(
            cli_install_among(&candidates, Some(&bundled), Some(&cargo_bin)),
            CliInstall::OtherCopy(linked)
        );

        // A development build Cargo installed.
        std::fs::create_dir_all(&cargo_bin)?;
        let dev_build = cargo_bin.join(CLI_NAME);
        std::fs::write(&dev_build, "")?;
        assert_eq!(
            cli_install_among(
                std::slice::from_ref(&dev_build),
                Some(&bundled),
                Some(&cargo_bin)
            ),
            CliInstall::OtherCopy(dev_build)
        );
        Ok(())
    }

    #[test]
    fn codex_config_with_kitling_appends_to_an_empty_config() {
        assert_eq!(
            codex_config_with_kitling("").as_deref(),
            Some(CODEX_KITLING_TABLE)
        );
    }

    #[test]
    fn codex_config_with_kitling_keeps_existing_content_without_a_trailing_newline() {
        let updated = codex_config_with_kitling("model = \"o3\"");
        assert_eq!(
            updated.as_deref(),
            Some(
                "model = \"o3\"\n\n[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\", \"--agent\", \"codex\"]\n"
            )
        );
        assert_eq!(
            updated.as_deref().map(codex_connection),
            Some(McpConnection::Connected)
        );
        assert_eq!(
            codex_config_with_kitling("model = \"o3\"\n").as_deref(),
            Some(
                "model = \"o3\"\n\n[mcp_servers.kitling]\ncommand = \"kitling\"\nargs = [\"mcp\", \"--agent\", \"codex\"]\n"
            )
        );
    }

    #[test]
    fn codex_config_with_kitling_is_idempotent() {
        let once = codex_config_with_kitling("[mcp_servers.other]\ncommand = \"x\"\n");
        assert_eq!(once.as_deref().map(codex_config_with_kitling), Some(None));
        assert_eq!(
            codex_config_with_kitling("[mcp_servers.kitling]\ncommand = \"elsewhere\"\n"),
            None
        );
    }

    #[test]
    fn adding_kitling_to_codex_creates_the_config_and_leaves_it_alone_after() -> std::io::Result<()>
    {
        let home = tempfile::tempdir()?;
        let path = settings_path_in(McpClient::Codex, home.path());
        let add = || {
            add_kitling_to_settings_file(&path, |existing| Ok(codex_config_with_kitling(existing)))
        };
        assert!(add().is_ok());
        assert_eq!(std::fs::read_to_string(&path)?, CODEX_KITLING_TABLE);
        assert!(add().is_ok());
        assert_eq!(std::fs::read_to_string(&path)?, CODEX_KITLING_TABLE);
        assert_eq!(
            connection_at(McpClient::Codex, &path),
            McpConnection::Connected
        );
        Ok(())
    }

    #[test]
    fn claude_is_looked_for_on_the_path_then_in_install_locations() {
        let path_variable = std::env::join_paths(["/first/bin", "/second/bin"]).ok();
        let claude = |home: Option<&Path>, path_variable: Option<&std::ffi::OsStr>| {
            command_candidates("claude", &CLAUDE_HOME_LOCATIONS, home, path_variable)
        };
        let candidates = claude(Some(Path::new("/home/me")), path_variable.as_deref());
        let expected: Vec<PathBuf> = [
            "/first/bin/claude",
            "/second/bin/claude",
            "/home/me/.claude/local/claude",
            "/home/me/.local/bin/claude",
            "/opt/homebrew/bin/claude",
            "/usr/local/bin/claude",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(candidates, expected);
        assert_eq!(
            claude(None, None),
            vec![
                PathBuf::from("/opt/homebrew/bin/claude"),
                PathBuf::from("/usr/local/bin/claude"),
            ]
        );
    }

    #[test]
    fn the_privileged_install_command_is_quoted() {
        assert_eq!(shell_quote("/Apps/K's.app"), r"'/Apps/K'\''s.app'");
        assert_eq!(applescript_escape(r#"a "b" \c"#), r#"a \"b\" \\c"#);
    }
}
