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

use domain::harness::HarnessId;

pub const CLI_NAME: &str = "kitling";
/// Where "Install" links the bundled tool. It is on the default macOS shell PATH.
pub const CLI_LINK_PATH: &str = "/usr/local/bin/kitling";

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CliInstall {
    Installed(PathBuf),
    OtherCopy(PathBuf),
    /// The `kitling` at this path is a file Kitling didn't put there, which installing won't
    /// replace.
    Foreign(PathBuf),
    NotInstalled,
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpConnection {
    Connected,
    SomeProjects,
    NotConnected,
    NeedsExtension,
    Unknown,
}

/// The AI tools Kitling shows MCP setup for: every built-in harness that can run MCP servers.
///
/// Pi runs them through the `pi-mcp-adapter` extension. The `DeepSeek` harness documents no MCP
/// setup; omp reads `mcp.json`, which Kitling leaves alone. [`McpClient::for_harness`] names
/// every harness, so a new one must decide here whether Agent access lists it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum McpClient {
    ClaudeCode,
    Codex,
    Cursor,
    OpenCode,
    Pi,
    Antigravity,
    Gemini,
    Copilot,
    Cline,
    Kiro,
    Amp,
}

impl McpClient {
    pub const ALL: [Self; 11] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Cursor,
        Self::OpenCode,
        Self::Pi,
        Self::Antigravity,
        Self::Gemini,
        Self::Copilot,
        Self::Cline,
        Self::Kiro,
        Self::Amp,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::ClaudeCode => 0,
            Self::Codex => 1,
            Self::Cursor => 2,
            Self::OpenCode => 3,
            Self::Pi => 4,
            Self::Antigravity => 5,
            Self::Gemini => 6,
            Self::Copilot => 7,
            Self::Cline => 8,
            Self::Kiro => 9,
            Self::Amp => 10,
        }
    }

    /// The harness this client is.
    #[must_use]
    pub const fn harness(self) -> HarnessId {
        match self {
            Self::ClaudeCode => HarnessId::ClaudeCode,
            Self::Codex => HarnessId::Codex,
            Self::Cursor => HarnessId::Cursor,
            Self::OpenCode => HarnessId::OpenCode,
            Self::Pi => HarnessId::Pi,
            Self::Gemini => HarnessId::Gemini,
            Self::Copilot => HarnessId::Copilot,
            Self::Cline => HarnessId::Cline,
            Self::Kiro => HarnessId::Kiro,
            Self::Amp => HarnessId::Amp,
            Self::Antigravity => HarnessId::Antigravity,
        }
    }

    /// The client for a harness Kitling can connect to its MCP server, if it is one. Every
    /// harness is named, without a wildcard, so adding one does not compile until it is decided
    /// here.
    #[must_use]
    pub const fn for_harness(harness: HarnessId) -> Option<Self> {
        match harness {
            HarnessId::ClaudeCode => Some(Self::ClaudeCode),
            HarnessId::Codex => Some(Self::Codex),
            HarnessId::Cursor => Some(Self::Cursor),
            HarnessId::OpenCode => Some(Self::OpenCode),
            HarnessId::Pi => Some(Self::Pi),
            HarnessId::Gemini => Some(Self::Gemini),
            HarnessId::Copilot => Some(Self::Copilot),
            HarnessId::Cline => Some(Self::Cline),
            HarnessId::Kiro => Some(Self::Kiro),
            HarnessId::Amp => Some(Self::Amp),
            HarnessId::Antigravity => Some(Self::Antigravity),
            HarnessId::DeepSeek | HarnessId::Omp | HarnessId::Custom(_) => None,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        runtime::harness_catalog::display_name(self.harness())
    }

    /// Whether Kitling connects the tool by editing its settings file, which the person can
    /// also open and paste into, rather than by running the tool's own command.
    #[must_use]
    pub const fn uses_settings_file(self) -> bool {
        match self {
            Self::Codex
            | Self::Cursor
            | Self::Pi
            | Self::Gemini
            | Self::Copilot
            | Self::Cline
            | Self::Kiro
            | Self::Antigravity => true,
            Self::ClaudeCode | Self::OpenCode | Self::Amp => false,
        }
    }

    /// What a person types in this tool to run the Kitling MCP prompt named `prompt`, for a
    /// tool that runs MCP prompts the same way wherever it is used. Codex, Pi and Cursor's CLI
    /// cannot run them; Copilot CLI and Amp document no way to; Kiro and Cline run them
    /// differently in their editor and their CLI.
    #[must_use]
    pub fn prompt_command(self, prompt: &str) -> Option<String> {
        match self {
            Self::ClaudeCode => Some(format!("/mcp__kitling__{prompt}")),
            Self::OpenCode => Some(format!("/kitling:{prompt}")),
            // Without the server's name, unless another command already has the prompt's.
            Self::Gemini => Some(format!("/{prompt}")),
            Self::Codex
            | Self::Cursor
            | Self::Pi
            | Self::Copilot
            | Self::Cline
            | Self::Kiro
            | Self::Amp
            | Self::Antigravity => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum McpConnectError {
    #[error("the {0} command could not be found")]
    CommandNotFound(&'static str),
    #[error("{0}")]
    NeedsExtension(&'static str),
    #[error("{0}")]
    CommandFailed(String),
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

pub trait AgentSetup: Send + Sync {
    fn cli_install(&self) -> CliInstall;
    /// Links the bundled `kitling` at [`CLI_LINK_PATH`]; macOS asks for administrator rights
    /// when the folder needs them.
    fn install_cli(&self) -> Result<PathBuf, CliInstallError>;
    fn settings_path(&self, client: McpClient) -> Option<PathBuf>;
    fn connection(&self, client: McpClient) -> McpConnection;
    /// The client's settings file, created empty when missing; `None` when this process may not
    /// open it.
    fn settings_file_to_open(&self, client: McpClient) -> std::io::Result<Option<PathBuf>>;
    fn connect(&self, client: McpClient) -> Result<(), McpConnectError>;
    /// Asks macOS to install the command line tools, which include git.
    fn install_command_line_tools(&self);
    /// Uninstalls the user-scope plugin `id` (`name@marketplace`) from `harness` with the
    /// harness's own command (`claude plugin uninstall`, `codex plugin remove`). Blocks until it
    /// finishes; run it off the main thread.
    ///
    /// # Errors
    ///
    /// Why nothing was uninstalled, in words to show.
    fn uninstall_plugin(&self, harness: HarnessId, id: &str) -> Result<(), String>;
    /// Turns the plugin skill `name` (`plugin:skill`) of `harness` off or on with the
    /// harness's own app server (Codex's `skills/config/write`), leaving the rest of the plugin
    /// as it is. Blocks until it answers; run it off the main thread.
    ///
    /// # Errors
    ///
    /// Why the skill was not switched, in words to show.
    fn switch_plugin_skill(
        &self,
        harness: HarnessId,
        name: &str,
        enabled: bool,
    ) -> Result<(), String>;
}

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

    fn settings_file_to_open(&self, _: McpClient) -> std::io::Result<Option<PathBuf>> {
        Ok(None)
    }

    fn connect(&self, _: McpClient) -> Result<(), McpConnectError> {
        Err(McpConnectError::Sandboxed)
    }

    fn install_command_line_tools(&self) {}

    fn uninstall_plugin(&self, _: HarnessId, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn switch_plugin_skill(&self, _: HarnessId, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_harness_that_can_connect_is_a_client_in_catalog_order() {
        let connectable: Vec<_> = HarnessId::BUILT_IN
            .into_iter()
            .filter_map(McpClient::for_harness)
            .collect();
        assert_eq!(connectable, McpClient::ALL);
        for (index, client) in McpClient::ALL.into_iter().enumerate() {
            assert_eq!(client.index(), index);
            assert_eq!(McpClient::for_harness(client.harness()), Some(client));
        }
    }
}
