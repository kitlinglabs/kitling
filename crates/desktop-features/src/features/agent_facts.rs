//! What General's agent setup and Setup's agents step know about connecting AI harnesses.
//!
//! Whether the `kitling` command is installed, each harness's connection, and where its settings
//! file is. Everything here touches the disk or starts a process, so it runs off the main thread
//! through the installed [`Host`] ports (tests and the verify sandbox never read the real
//! user's settings).

use desktop_app::agent_setup::{AgentSetup, CliInstall, CliInstallError, McpClient, McpConnection};
use desktop_app::host::Host;
use gpui::{App, AppContext as _, SharedString, Task, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::path::{Path, PathBuf};

/// What the last check found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AgentFacts {
    pub(crate) cli: CliInstall,
    /// Each client's connection, at its [`McpClient::index`].
    connections: [McpConnection; McpClient::ALL.len()],
    /// Each client's settings file, at its [`McpClient::index`].
    settings_paths: [Option<PathBuf>; McpClient::ALL.len()],
}

impl AgentFacts {
    fn read(setup: &dyn AgentSetup) -> Self {
        Self {
            cli: setup.cli_install(),
            connections: McpClient::ALL.map(|client| setup.connection(client)),
            settings_paths: McpClient::ALL.map(|client| setup.settings_path(client)),
        }
    }

    pub(crate) const fn connection(&self, client: McpClient) -> McpConnection {
        self.connections[client.index()]
    }

    /// Whether any client has Kitling registered, everywhere or for some projects.
    pub(crate) fn any_connected(&self) -> bool {
        self.connections.iter().any(|connection| {
            matches!(
                connection,
                McpConnection::Connected | McpConnection::SomeProjects
            )
        })
    }

    /// The settings file `client` reads its MCP servers from.
    pub(crate) fn settings_path(&self, client: McpClient) -> Option<&Path> {
        self.settings_paths[client.index()].as_deref()
    }
}

/// Reads the install, the tools' settings, and where those settings live, in the background.
pub(crate) fn read_facts(cx: &App) -> Task<AgentFacts> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move { AgentFacts::read(setup.as_ref()) })
}

/// Installs the `kitling` command. It waits for the administrator prompt when one is needed, so
/// it runs off the main thread. Answers the line to show when it failed; cancelling is not a
/// failure.
pub(crate) fn install_cli(cx: &App) -> Task<Option<SharedString>> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move {
        match setup.install_cli() {
            Ok(_) | Err(CliInstallError::Cancelled) => None,
            Err(error) => Some(format!("Couldn’t install the command: {error}").into()),
        }
    })
}

/// Connects `client` to Kitling's MCP server off the main thread, for Setup and Settings →
/// Agent access alike. Answers the line to show when it failed.
pub(crate) fn connect_client(client: McpClient, cx: &App) -> Task<Option<SharedString>> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move {
        setup
            .connect(client)
            .err()
            .map(|error| format!("Couldn’t connect {}: {error}", client.label()).into())
    })
}

/// Opens `client`'s settings file in the default editor, creating it first, off the main
/// thread; a failure shows as a notification in `window`.
pub(crate) fn open_settings_file(client: McpClient, window: &Window, cx: &App) {
    let setup = Host::get(cx).agent_setup;
    let open = cx.background_spawn(async move { setup.open_settings_file(client) });
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = open.await {
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        Notification::error(format!("Couldn’t open the config file: {error}")),
                        cx,
                    );
                });
            }
        })
        .detach();
}
