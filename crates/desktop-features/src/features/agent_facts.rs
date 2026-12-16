//! What General's agent setup and Setup's agents step know about connecting AI harnesses.
//!
//! Whether the `kitling` command is installed, each harness's connection, and where its settings
//! file is. Everything here touches the disk or starts a process, so it runs off the main thread
//! through the installed [`Host`] ports (tests and the verify sandbox never read the real
//! user's settings).

use crate::routes::settings::agents_settings;
use desktop_app::agent_setup::{
    self, AgentSetup, CliInstall, CliInstallError, McpClient, McpConnection,
};
use desktop_app::host::Host;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone, status_line};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, ElementId, SharedString, Task, Window,
    div, prelude::*,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _, button::Button,
    clipboard::Clipboard, h_flex, notification::Notification,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One client's connection, and where its settings file is.
#[derive(Clone, Debug, Eq, PartialEq)]
struct ClientFacts {
    connection: McpConnection,
    settings_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AgentFacts {
    pub(crate) cli: CliInstall,
    clients: BTreeMap<McpClient, ClientFacts>,
}

impl AgentFacts {
    fn read(setup: &dyn AgentSetup) -> Self {
        Self {
            cli: setup.cli_install(),
            clients: McpClient::all()
                .into_iter()
                .map(|client| {
                    let facts = ClientFacts {
                        connection: setup.connection(client),
                        settings_path: setup.settings_path(client),
                    };
                    (client, facts)
                })
                .collect(),
        }
    }

    pub(crate) fn connection(&self, client: McpClient) -> McpConnection {
        self.clients
            .get(&client)
            .map_or(McpConnection::Unknown, |facts| facts.connection)
    }

    pub(crate) fn any_connected(&self) -> bool {
        self.clients.values().any(|facts| {
            matches!(
                facts.connection,
                McpConnection::Connected | McpConnection::SomeProjects
            )
        })
    }

    pub(crate) fn settings_path(&self, client: McpClient) -> Option<&Path> {
        self.clients
            .get(&client)
            .and_then(|facts| facts.settings_path.as_deref())
    }
}

/// The harnesses a Kitling prompt's command is shown for: the connected ones that can run MCP
/// prompts, or, with none of those connected (or the facts not read yet), every one that can, so
/// the page still says how.
pub(crate) fn prompt_clients(facts: Option<&AgentFacts>) -> Vec<McpClient> {
    let capable = || {
        McpClient::all()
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
    let open = cx.background_spawn(async move { setup.settings_file_to_open(client) });
    window
        .spawn(cx, async move |cx| {
            let file = open.await;
            let _ = cx.update(|window, cx| match file {
                Ok(Some(path)) => desktop_app::editors::open(&path, cx),
                Ok(None) => {}
                Err(error) => window.push_notification(
                    Notification::error(format!("Couldn’t open the config file: {error}")),
                    cx,
                ),
            });
        })
        .detach();
}

/// Shared background-task state for Settings' `AgentSetupView` and Setup's `SetupAgentsView`:
/// checking CLI/MCP facts, installing the `kitling` command, and connecting a harness.
#[derive(Default)]
pub(crate) struct AgentActions {
    facts: Option<AgentFacts>,
    installing: bool,
    install_error: Option<SharedString>,
    connecting: Option<McpClient>,
    connect_error: Option<(McpClient, SharedString)>,
    check_task: Option<Task<()>>,
    install_task: Option<Task<()>>,
    connect_task: Option<Task<()>>,
}

impl AgentActions {
    pub(crate) const fn facts(&self) -> Option<&AgentFacts> {
        self.facts.as_ref()
    }

    pub(crate) fn cli(&self) -> Option<&CliInstall> {
        self.facts.as_ref().map(|facts| &facts.cli)
    }

    pub(crate) const fn installing(&self) -> bool {
        self.installing
    }

    pub(crate) const fn install_error(&self) -> Option<&SharedString> {
        self.install_error.as_ref()
    }

    pub(crate) const fn connecting(&self) -> Option<McpClient> {
        self.connecting
    }

    pub(crate) fn connect_error(&self, client: McpClient) -> Option<SharedString> {
        self.connect_error
            .as_ref()
            .filter(|(failed, _)| *failed == client)
            .map(|(_, error)| error.clone())
    }

    #[cfg(test)]
    pub(crate) const fn has_check_task(&self) -> bool {
        self.check_task.is_some()
    }

    pub(crate) fn check<V: 'static>(&mut self, project: fn(&mut V) -> &mut Self, cx: &Context<V>) {
        let read = read_facts(cx);
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let facts = read.await;
            let _ = this.update(cx, |this, cx| {
                let actions = project(this);
                if actions.facts.as_ref() != Some(&facts) {
                    actions.facts = Some(facts);
                    cx.notify();
                }
            });
        }));
    }

    pub(crate) fn install_cli<V: 'static>(
        &mut self,
        project: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.install_error = None;
        cx.notify();
        let install = install_cli(cx);
        self.install_task = Some(cx.spawn(async move |this, cx| {
            let error = install.await;
            let _ = this.update(cx, |this, cx| {
                let actions = project(this);
                actions.installing = false;
                actions.install_error = error;
                actions.check(project, cx);
                cx.notify();
            });
        }));
    }

    pub(crate) fn connect<V: 'static>(
        &mut self,
        client: McpClient,
        project: fn(&mut V) -> &mut Self,
        cx: &mut Context<V>,
    ) {
        if self.connecting.is_some() {
            return;
        }
        self.connecting = Some(client);
        self.connect_error = None;
        cx.notify();
        let connect = connect_client(client, cx);
        self.connect_task = Some(cx.spawn(async move |this, cx| {
            let error = connect.await;
            let _ = this.update(cx, |this, cx| {
                let actions = project(this);
                actions.connecting = None;
                actions.connect_error = error.map(|error| (client, error));
                actions.check(project, cx);
                cx.notify();
            });
        }));
    }
}

pub(crate) fn cli_status_line(
    id: impl Into<ElementId>,
    install: Option<&CliInstall>,
    cx: &App,
) -> AnyElement {
    match install {
        None => status_line(id, "Checking", Tone::Neutral, IconName::LoaderCircle, cx)
            .into_any_element(),
        Some(install) => {
            let (label, tone) = agents_settings::cli_install_status(install);
            let icon = match install {
                CliInstall::Installed(_) => IconName::CircleCheck,
                CliInstall::NotInstalled => IconName::Info,
                CliInstall::OtherCopy(_) | CliInstall::Foreign(_) | CliInstall::Unavailable => {
                    IconName::TriangleAlert
                }
            };
            status_line(id, label, tone, icon, cx).into_any_element()
        }
    }
}

pub(crate) fn cli_install_button(
    id: impl Into<ElementId>,
    install: Option<&CliInstall>,
    installing: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<Button> {
    let action = install.and_then(agents_settings::cli_install_action);
    (action.is_some() || installing).then(|| {
        app_button(id, ButtonRole::Neutral)
            .label(action.unwrap_or("Install"))
            .loading(installing)
            .disabled(installing)
            .tooltip(format!(
                "Link the kitling command at {}",
                agent_setup::CLI_LINK_PATH
            ))
            .on_click(on_click)
    })
}

pub(crate) fn connect_client_button(
    id: impl Into<ElementId>,
    client: McpClient,
    cli_ready: bool,
    connection: Option<McpConnection>,
    connecting: Option<McpClient>,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Option<Button> {
    connection
        .is_some_and(|connection| connection != McpConnection::Connected)
        .then(|| {
            app_button(id, ButtonRole::Neutral)
                .label("Connect")
                .accessibility_label(format!("Connect {}", client.label()))
                .loading(connecting == Some(client))
                .disabled(!cli_ready || connecting.is_some())
                .on_click(on_click)
        })
}

pub(crate) fn mcp_snippet_box(
    id: impl Into<ElementId>,
    copy_id: impl Into<ElementId>,
    client: McpClient,
    cx: &App,
) -> impl IntoElement {
    let snippet = agents_settings::mcp_snippet(client);
    // A settings file's entry is pasted, not run.
    let copy_label = if client.uses_settings_file() {
        "Copy config"
    } else {
        "Copy command"
    };
    h_flex()
        .id(id)
        .w_full()
        .items_start()
        .justify_between()
        .gap_2()
        .p_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .child(
            div()
                .min_w_0()
                .flex_1()
                .text_xs()
                .font_family(cx.theme().mono_font_family.clone())
                .child(snippet.clone()),
        )
        .child(
            Clipboard::new(copy_id)
                .value(snippet)
                .tooltip(copy_label)
                .with_size(gpui_component::Size::Small),
        )
}

/// The element id `prefix` names for `client`'s copy of a control.
pub(crate) fn client_element_id(prefix: &str, client: McpClient) -> SharedString {
    format!("{prefix}-{}", client.harness().wire_value()).into()
}
