//! Setup's optional agents step: installing the `kitling` command-line tool, then connecting
//! each chosen AI tool to Kitling's MCP server in one click. A tool Kitling could not connect
//! shows the snippet to run or paste instead.
//!
//! What is installed and connected is read off the main thread when the step is built and
//! after every install or connect.

use crate::features::agent_facts::{self, AgentFacts};
use crate::features::harness_icons::icon as harness_icon;
use crate::routes::settings::agents_settings;
use crate::routes::setup::setup_route::{SetupRoute, ToolChoices};
use desktop_app::agent_setup::{self, CliInstall, McpClient, McpConnection};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::{Tone, status_line};
use domain::harness::HarnessId;
use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, Role, SharedString, Task, Window, div,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, clipboard::Clipboard, h_flex,
    separator::Separator, v_flex,
};
use runtime::preferences::AgentWritePolicy;
use std::path::Path;

/// The harness a client connects.
pub(crate) const fn client_harness(client: McpClient) -> HarnessId {
    match client {
        McpClient::ClaudeCode => HarnessId::ClaudeCode,
        McpClient::Codex => HarnessId::Codex,
        McpClient::Cursor => HarnessId::Cursor,
        McpClient::OpenCode => HarnessId::OpenCode,
        McpClient::Pi => HarnessId::Pi,
    }
}

/// The line under the agent rows: what agents may do, by the current policy.
pub(crate) const fn agent_access_note(policy: AgentWritePolicy) -> &'static str {
    match policy {
        AgentWritePolicy::Off => "Agents can read your Library but can’t change it.",
        AgentWritePolicy::On => {
            "Agents can change skills. Kitling asks you before they add tools or sources."
        }
    }
}

/// The status of a client's row: it needs the command-line tool first, or its connection.
/// Kitling's server runs through the `kitling` command, so a harness whose settings already
/// name it still needs the command before it connects.
fn client_status(cli: &CliInstall, client: McpClient, connection: McpConnection) -> (String, Tone) {
    if agents_settings::cli_runs_kitling(cli) {
        let (label, tone) = agents_settings::mcp_connection_status(client, connection);
        (label.to_owned(), tone)
    } else {
        ("Needs the command-line tool".to_owned(), Tone::Neutral)
    }
}

/// Whether the step offers its rows: always, unless the check found this build has no
/// command-line tool, which every connection runs through. A release build bundles it, so
/// there it is only ever installed or not yet.
const fn can_connect(cli: Option<&CliInstall>) -> bool {
    !matches!(cli, Some(CliInstall::Unavailable))
}

pub(crate) struct SetupAgentsView {
    route: Entity<SetupRoute>,
    /// `None` until the first check finishes.
    facts: Option<AgentFacts>,
    installing: bool,
    install_error: Option<SharedString>,
    connecting: Option<McpClient>,
    /// The client Kitling could not connect, and why; its row shows the snippet instead.
    connect_error: Option<(McpClient, SharedString)>,
    check_task: Option<Task<()>>,
    action_task: Option<Task<()>>,
}

impl SetupAgentsView {
    pub(crate) fn new(route: Entity<SetupRoute>, cx: &Context<Self>) -> Self {
        let mut this = Self {
            route,
            facts: None,
            installing: false,
            install_error: None,
            connecting: None,
            connect_error: None,
            check_task: None,
            action_task: None,
        };
        this.check(cx);
        this
    }

    /// Whether this build includes the `kitling` command-line tool that agent connections run
    /// through. Once the check reports `CliInstall::Unavailable`, Setup skips the step instead of
    /// showing a dead end.
    pub(crate) fn cli_available(&self) -> bool {
        can_connect(self.facts.as_ref().map(|facts| &facts.cli))
    }

    /// Reads the install and the tools' settings in the background, then shows them.
    pub(crate) fn check(&mut self, cx: &Context<Self>) {
        let read = agent_facts::read_facts(cx);
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let facts = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.facts.as_ref() != Some(&facts) {
                    this.facts = Some(facts);
                    cx.notify();
                }
            });
        }));
    }

    fn install_cli(&mut self, cx: &mut Context<Self>) {
        if self.installing {
            return;
        }
        self.installing = true;
        self.install_error = None;
        cx.notify();
        let install = agent_facts::install_cli(cx);
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let error = install.await;
            let _ = this.update(cx, |this, cx| {
                this.installing = false;
                this.install_error = error;
                this.check(cx);
                cx.notify();
            });
        }));
    }

    fn connect(&mut self, client: McpClient, cx: &mut Context<Self>) {
        if self.connecting.is_some() {
            return;
        }
        self.connecting = Some(client);
        self.connect_error = None;
        cx.notify();
        let connect = agent_facts::connect_client(client, cx);
        self.action_task = Some(cx.spawn(async move |this, cx| {
            let error = connect.await;
            let _ = this.update(cx, |this, cx| {
                this.connecting = None;
                this.connect_error = error.map(|error| (client, error));
                this.check(cx);
                cx.notify();
            });
        }));
    }

    fn row(
        id: impl Into<SharedString>,
        mark: AnyElement,
        name: &'static str,
        status: impl IntoElement,
        action: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id(id.into())
            .w_full()
            .gap_3()
            .px_4()
            .py_3()
            .items_center()
            .child(
                div()
                    .size(px(36.))
                    .flex_none()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(mark),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(name),
                    )
                    .child(status),
            )
            .children(action)
    }

    fn render_cli_row(&self, cx: &Context<Self>) -> impl IntoElement {
        let install = self.facts.as_ref().map(|facts| &facts.cli);
        let status = install.map_or_else(
            || {
                status_line(
                    "setup-cli-status",
                    "Checking",
                    Tone::Neutral,
                    IconName::LoaderCircle,
                    cx,
                )
                .into_any_element()
            },
            |install| {
                let (label, tone) = agents_settings::cli_install_status(install);
                let icon = match install {
                    CliInstall::Installed(_) => IconName::CircleCheck,
                    CliInstall::NotInstalled => IconName::Info,
                    CliInstall::OtherCopy(_) | CliInstall::Foreign(_) | CliInstall::Unavailable => {
                        IconName::TriangleAlert
                    }
                };
                status_line("setup-cli-status", label, tone, icon, cx).into_any_element()
            },
        );
        let install_action = install.and_then(agents_settings::cli_install_action);
        let action = (install_action.is_some() || self.installing).then(|| {
            app_button("setup-install-cli", ButtonRole::Neutral)
                .label(install_action.unwrap_or("Install"))
                .loading(self.installing)
                .disabled(self.installing)
                .tooltip(format!(
                    "Link the kitling command at {}",
                    agent_setup::CLI_LINK_PATH
                ))
                .on_click(cx.listener(|this, _, _, cx| this.install_cli(cx)))
                .into_any_element()
        });
        Self::row(
            "setup-cli-row",
            Icon::new(IconName::SquareTerminal)
                .size_4()
                .text_color(cx.theme().foreground)
                .into_any_element(),
            "Command-line tool",
            status,
            action,
            cx,
        )
    }

    fn render_client_row(&self, client: McpClient, cx: &Context<Self>) -> impl IntoElement {
        let harness = client_harness(client);
        let facts = self.facts.as_ref();
        let cli_ready = facts.is_some_and(|facts| agents_settings::cli_runs_kitling(&facts.cli));
        let connection = facts.map(|facts| facts.connection(client));
        let status = match (facts, connection) {
            (Some(facts), Some(connection)) => {
                let (label, tone) = client_status(&facts.cli, client, connection);
                let icon = tone.icon();
                status_line(("setup-mcp-status", client.index()), label, tone, icon, cx)
                    .into_any_element()
            }
            _ => status_line(
                ("setup-mcp-status", client.index()),
                "Checking",
                Tone::Neutral,
                IconName::LoaderCircle,
                cx,
            )
            .into_any_element(),
        };
        let connecting = self.connecting == Some(client);
        let action = (connection.is_some_and(|connection| connection != McpConnection::Connected))
            .then(|| {
                app_button(("setup-connect", client.index()), ButtonRole::Neutral)
                    .label("Connect")
                    .accessibility_label(format!("Connect {}", client.label()))
                    .loading(connecting)
                    .disabled(!cli_ready || self.connecting.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| this.connect(client, cx)))
                    .into_any_element()
            });
        let failed = self
            .connect_error
            .as_ref()
            .filter(|(failed, _)| *failed == client)
            .map(|(_, error)| error.clone());
        v_flex()
            .w_full()
            .child(Self::row(
                SharedString::from(format!("setup-client-row-{}", client.index())),
                harness_icon(harness, cx.theme().mode.is_dark()),
                client.label(),
                status,
                action,
                cx,
            ))
            .when_some(failed, |this, error| {
                let path = facts.and_then(|facts| facts.settings_path(client));
                this.child(Self::render_fallback(client, path, error, cx))
            })
    }

    /// The snippet to run or paste when Kitling could not connect a tool itself.
    fn render_fallback(
        client: McpClient,
        settings_path: Option<&Path>,
        error: SharedString,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let snippet = agents_settings::mcp_snippet(client);
        v_flex()
            .px_4()
            .pb_3()
            .gap_2()
            .child(status_line(
                ("setup-connect-error", client.index()),
                error,
                Tone::Error,
                IconName::TriangleAlert,
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(agents_settings::mcp_instruction(client, settings_path)),
            )
            .child(
                h_flex()
                    .id(("setup-mcp-snippet", client.index()))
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
                            .child(snippet),
                    )
                    .child(
                        Clipboard::new(("setup-mcp-snippet-copy", client.index()))
                            .value(snippet)
                            .tooltip("Copy")
                            .with_size(gpui_component::Size::Small),
                    ),
            )
    }
}

impl Render for SetupAgentsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !can_connect(self.facts.as_ref().map(|facts| &facts.cli)) {
            // Nothing here can be used: one plain line instead of rows that cannot act.
            return v_flex()
                .id("setup-agents")
                .w_full()
                .child(
                    div()
                        .id("setup-no-cli")
                        .test_support()
                        .role(Role::Note)
                        .aria_label(agents_settings::CLI_NOT_INCLUDED)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(agents_settings::CLI_NOT_INCLUDED),
                )
                .into_any_element();
        }
        let chosen = self.route.read(cx).chosen_harnesses().map(<[_]>::to_vec);
        let choices = ToolChoices::current(chosen.as_deref(), cx);
        let clients = McpClient::ALL
            .into_iter()
            .filter(|client| choices.chosen.contains(&client_harness(*client)));
        let mut rows: Vec<AnyElement> = vec![self.render_cli_row(cx).into_any_element()];
        for client in clients {
            rows.push(Separator::horizontal().into_any_element());
            rows.push(self.render_client_row(client, cx).into_any_element());
        }
        v_flex()
            .id("setup-agents")
            .w_full()
            .gap_4()
            .child(
                v_flex()
                    .id("setup-agent-rows")
                    .role(Role::Group)
                    .aria_label("Agent connections")
                    .w_full()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(rows),
            )
            .when_some(self.install_error.clone(), |this, error| {
                this.child(status_line(
                    "setup-cli-install-error",
                    error,
                    Tone::Error,
                    IconName::TriangleAlert,
                    cx,
                ))
            })
            .child(super::setup_view::setup_note(
                "setup-agents-note",
                IconName::Info,
                agent_access_note(desktop_app::preference_writer::current_agent_writes(cx).0),
                "Settings → Agent access",
                cx,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_harness_needs_the_command_line_tool_even_when_its_settings_name_kitling() {
        let missing = CliInstall::NotInstalled;
        assert_eq!(
            client_status(&missing, McpClient::Codex, McpConnection::NotConnected),
            ("Needs the command-line tool".to_owned(), Tone::Neutral)
        );
        // The server runs through the kitling command, so without it nothing connects.
        assert_eq!(
            client_status(&missing, McpClient::ClaudeCode, McpConnection::Connected).0,
            "Needs the command-line tool"
        );
        let installed = CliInstall::Installed("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(&installed, McpClient::Codex, McpConnection::NotConnected).0,
            "Not set up"
        );
        let other = CliInstall::OtherCopy("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(&other, McpClient::Codex, McpConnection::NotConnected).0,
            "Not set up",
            "another copy of Kitling runs the server too"
        );
        let foreign = CliInstall::Foreign("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(&foreign, McpClient::Codex, McpConnection::Connected).0,
            "Needs the command-line tool"
        );
    }

    /// Only a build without the command-line tool loses the step's rows; a release build, which
    /// bundles it, keeps them whether or not it is installed yet.
    #[test]
    fn the_step_offers_connections_unless_the_build_lacks_the_command_line_tool() {
        assert!(can_connect(None), "rows show while checking");
        assert!(can_connect(Some(&CliInstall::NotInstalled)));
        assert!(can_connect(Some(&CliInstall::Installed(
            "/usr/local/bin/kitling".into()
        ))));
        assert!(!can_connect(Some(&CliInstall::Unavailable)));
    }

    #[test]
    fn the_access_note_follows_the_policy() {
        assert_eq!(
            agent_access_note(AgentWritePolicy::default()),
            "Agents can change skills. Kitling asks you before they add tools or sources."
        );
        assert_ne!(
            agent_access_note(AgentWritePolicy::Off),
            agent_access_note(AgentWritePolicy::On)
        );
    }
}
