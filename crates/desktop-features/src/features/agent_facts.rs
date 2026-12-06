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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AgentFacts {
    pub(crate) cli: CliInstall,
    connections: [McpConnection; McpClient::ALL.len()],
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

    pub(crate) fn any_connected(&self) -> bool {
        self.connections.iter().any(|connection| {
            matches!(
                connection,
                McpConnection::Connected | McpConnection::SomeProjects
            )
        })
    }

    pub(crate) fn settings_path(&self, client: McpClient) -> Option<&Path> {
        self.settings_paths[client.index()].as_deref()
    }
}

/// The harnesses a Kitling prompt's command is shown for: the connected ones that can run MCP
/// prompts, or, with none of those connected (or the facts not read yet), every one that can, so
/// the page still says how.
pub(crate) fn prompt_clients(facts: Option<&AgentFacts>) -> Vec<McpClient> {
    let capable = || {
        McpClient::ALL
            .into_iter()
            .filter(|client| client.prompt_command("").is_some())
    };
    let connected: Vec<_> = capable()
        .filter(|client| {
            facts.is_some_and(|facts| {
                matches!(
                    facts.connection(*client),
                    McpConnection::Connected | McpConnection::SomeProjects
                )
            })
        })
        .collect();
    if connected.is_empty() {
        capable().collect()
    } else {
        connected
    }
}

pub(crate) fn read_facts(cx: &App) -> Task<AgentFacts> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move { AgentFacts::read(setup.as_ref()) })
}

pub(crate) fn install_cli(cx: &App) -> Task<Option<SharedString>> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move {
        match setup.install_cli() {
            Ok(_) | Err(CliInstallError::Cancelled) => None,
            Err(error) => Some(format!("Couldn’t install the command: {error}").into()),
        }
    })
}

pub(crate) fn connect_client(client: McpClient, cx: &App) -> Task<Option<SharedString>> {
    let setup = Host::get(cx).agent_setup;
    cx.background_spawn(async move {
        setup
            .connect(client)
            .err()
            .map(|error| format!("Couldn’t connect {}: {error}", client.label()).into())
    })
}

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
