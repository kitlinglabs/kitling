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

/// An AI harness Kitling shows MCP setup for: one whose spec says how to connect it to
/// `kitling mcp` (`[mcp_client]`). Its facts come from the harness catalog.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct McpClient(HarnessId);

impl McpClient {
    /// Every harness Kitling shows MCP setup for, in registry order.
    #[must_use]
    pub fn all() -> Vec<Self> {
        runtime::harness_catalog::mcp_clients()
            .into_iter()
            .map(Self)
            .collect()
    }

    /// The first client in catalog order, chosen until the person picks another; `None` only
    /// when no harness offers MCP setup.
    #[must_use]
    pub fn first() -> Option<Self> {
        Self::all().into_iter().next()
    }

    /// The client for `harness`, when Kitling shows MCP setup for it.
    #[must_use]
    pub fn for_harness(harness: HarnessId) -> Option<Self> {
        runtime::harness_catalog::mcp_clients()
            .contains(&harness)
            .then_some(Self(harness))
    }

    /// The harness this client is.
    #[must_use]
    pub const fn harness(self) -> HarnessId {
        self.0
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        runtime::harness_catalog::display_name(self.0)
    }

    /// Whether Kitling connects the tool by editing its settings file, which the person can
    /// also open and paste into, rather than by running the tool's own command.
    #[must_use]
    pub fn uses_settings_file(self) -> bool {
        runtime::harness_catalog::mcp_uses_settings_file(self.0)
    }

    /// What a person types in this tool to run the Kitling MCP prompt named `prompt`; `None` when
    /// it has no one way to run MCP prompts.
    #[must_use]
    pub fn prompt_command(self, prompt: &str) -> Option<String> {
        runtime::harness_catalog::mcp_prompt_command(self.0, prompt)
    }

    /// What a person runs in Terminal, or pastes into the settings file, to connect by hand.
    #[must_use]
    pub fn setup_snippet(self) -> String {
        runtime::harness_catalog::mcp_setup_snippet(self.0).unwrap_or_default()
    }

    /// Where the tool's settings file is by default, as a person reads it.
    #[must_use]
    pub fn default_settings_path(self) -> Option<String> {
        runtime::harness_catalog::mcp_default_settings_path(self.0)
    }

    /// A package the tool needs before it runs MCP servers.
    #[must_use]
    pub fn extension(self) -> Option<runtime::harness_catalog::McpExtension> {
        runtime::harness_catalog::mcp_extension(self.0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum McpConnectError {
    #[error("the {0} command could not be found")]
    CommandNotFound(String),
    #[error("{0}")]
    NeedsExtension(String),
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

    /// Every built-in harness offers MCP setup, in catalog order, except the `DeepSeek` harness,
    /// which documents none, and omp, whose `mcp.json` Kitling leaves alone.
    #[test]
    fn every_built_in_but_deepseek_and_omp_offers_mcp_setup() {
        let offered: Vec<HarnessId> = McpClient::all()
            .into_iter()
            .map(McpClient::harness)
            .collect();
        let expected: Vec<HarnessId> = HarnessId::BUILT_IN
            .into_iter()
            .filter(|harness| !matches!(harness, HarnessId::DeepSeek | HarnessId::Omp))
            .collect();
        assert_eq!(offered, expected);
        assert_eq!(McpClient::for_harness(HarnessId::Omp), None);
    }
}
