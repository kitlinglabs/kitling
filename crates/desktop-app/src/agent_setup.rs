//! The agent setup port: how agents reach the Library from outside Kitling.
//!
//! The `kitling`
//! command-line tool ships inside the app bundle and is linked onto the user's PATH on request;
//! each [`McpClient`]'s MCP settings are read to show whether it is connected.
//!
//! The composition root installs the adapter (the machine's, or the verify sandbox's, which
//! runs no program and writes no system folder). With none installed, [`InertAgentSetup`]
//! answers.

use std::path::PathBuf;

/// The command agents run; the MCP server is its `mcp` subcommand.
pub const CLI_NAME: &str = "kitling";
/// Where "Install" links the bundled tool. It is on the default macOS shell PATH.
pub const CLI_LINK_PATH: &str = "/usr/local/bin/kitling";

/// Whether `kitling` can be run from a terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CliInstall {
    /// This app's own bundled `kitling` is installed at this path.
    Installed(PathBuf),
    /// The `kitling` at this path is another copy of Kitling: a link to another `Kitling.app`,
    /// or a development build in `~/.cargo/bin`. Reinstalling links this app's copy.
    OtherCopy(PathBuf),
    /// The `kitling` at this path is a file Kitling didn't put there, which installing won't
    /// replace.
    Foreign(PathBuf),
    /// Not installed, and this app can install its bundled copy.
    NotInstalled,
    /// Not installed, and this build has no bundled copy to install.
    Unavailable,
}

#[derive(Debug, thiserror::Error)]
pub enum CliInstallError {
    #[error("this build does not include the kitling command")]
    Unavailable,
    #[error("installation was cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
    /// The process is the verify sandbox, which never writes system folders.
    #[error("unavailable in the verify sandbox")]
    Sandboxed,
}

/// Whether an AI tool's MCP settings register Kitling's server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpConnection {
    /// Registered for every project.
    Connected,
    /// Registered only for some projects (Claude Code's default, project-local scope).
    SomeProjects,
    NotConnected,
    /// The tool runs MCP servers only through an extension that is not installed (Pi's
    /// `pi-mcp-adapter`).
    NeedsExtension,
    /// The settings file could not be read or parsed.
    Unknown,
}

/// The AI tools Kitling shows MCP setup for: every built-in harness that can run MCP servers.
/// Pi runs them through the `pi-mcp-adapter` extension. The `DeepSeek` harness documents no MCP
/// setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpClient {
    ClaudeCode,
    Codex,
    Cursor,
    OpenCode,
    Pi,
}

impl McpClient {
    pub const ALL: [Self; 5] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Cursor,
        Self::OpenCode,
        Self::Pi,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::ClaudeCode => 0,
            Self::Codex => 1,
            Self::Cursor => 2,
            Self::OpenCode => 3,
            Self::Pi => 4,
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::OpenCode => "OpenCode",
            Self::Pi => "Pi",
        }
    }

    /// Whether Kitling connects the tool by editing its settings file, which the person can
    /// also open and paste into, rather than by running the tool's own command.
    #[must_use]
    pub const fn uses_settings_file(self) -> bool {
        matches!(self, Self::Codex | Self::Cursor | Self::Pi)
    }
}

/// Why registering Kitling's MCP server with an AI tool failed.
#[derive(Debug, thiserror::Error)]
pub enum McpConnectError {
    /// The tool's command (`claude`, `opencode`) is not on the PATH or in any usual install
    /// location.
    #[error("the {0} command could not be found")]
    CommandNotFound(&'static str),
    /// The tool needs an extension, not installed, to run MCP servers; holds how to install it.
    #[error("{0}")]
    NeedsExtension(&'static str),
    /// The tool's command ran and reported a failure; holds its trimmed output.
    #[error("{0}")]
    CommandFailed(String),
    /// A settings file could not be read or written.
    #[error("{0}")]
    Io(String),
    /// The process is the verify sandbox, which never runs another program.
    #[error("unavailable in the verify sandbox")]
    Sandboxed,
}

impl From<std::io::Error> for McpConnectError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

/// The programs and settings files agents and sources reach Kitling through. Every method may
/// block on a process or the filesystem, so call it off the main thread.
pub trait AgentSetup: Send + Sync {
    /// Where `kitling` is installed, if anywhere.
    fn cli_install(&self) -> CliInstall;
    /// Links the bundled `kitling` at [`CLI_LINK_PATH`]; macOS asks for administrator rights
    /// when the folder needs them.
    ///
    /// # Errors
    ///
    /// The link could not be made, or the person cancelled.
    fn install_cli(&self) -> Result<PathBuf, CliInstallError>;
    /// The settings file `client` reads its MCP servers from.
    fn settings_path(&self, client: McpClient) -> Option<PathBuf>;
    /// Whether `client`'s settings register Kitling's server.
    fn connection(&self, client: McpClient) -> McpConnection;
    /// Opens `client`'s settings file in the default editor, creating it first.
    ///
    /// # Errors
    ///
    /// The file could not be created or the editor started.
    fn open_settings_file(&self, client: McpClient) -> std::io::Result<()>;
    /// Registers Kitling's MCP server with `client` for every project.
    ///
    /// # Errors
    ///
    /// The tool's command failed or its settings could not be written.
    fn connect(&self, client: McpClient) -> Result<(), McpConnectError>;
    /// Runs Claude Code's `plugin uninstall` for the plugin `id`.
    ///
    /// # Errors
    ///
    /// Why the uninstall failed.
    fn uninstall_claude_plugin(&self, id: &str) -> Result<(), String>;
    /// Asks macOS to install the command line tools, which include git.
    fn install_command_line_tools(&self);
}

/// Reaches nothing: no command is found or linked, no settings file is read or written, and no
/// program runs. Uninstalling reports success, as nothing was there to remove.
pub(crate) struct InertAgentSetup;

impl AgentSetup for InertAgentSetup {
    fn cli_install(&self) -> CliInstall {
        CliInstall::Unavailable
    }

    fn install_cli(&self) -> Result<PathBuf, CliInstallError> {
        Err(CliInstallError::Sandboxed)
    }

    fn settings_path(&self, _: McpClient) -> Option<PathBuf> {
        None
    }

    fn connection(&self, _: McpClient) -> McpConnection {
        McpConnection::NotConnected
    }

    fn open_settings_file(&self, _: McpClient) -> std::io::Result<()> {
        Ok(())
    }

    fn connect(&self, _: McpClient) -> Result<(), McpConnectError> {
        Err(McpConnectError::Sandboxed)
    }

    fn uninstall_claude_plugin(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn install_command_line_tools(&self) {}
}
