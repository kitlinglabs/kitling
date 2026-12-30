//! Setup's optional agents step: installing the `kitling` command-line tool, then connecting
//! each chosen AI tool to Kitling's MCP server in one click. A tool Kitling could not connect
//! shows the snippet to run or paste instead.
//!
//! What is installed and connected is read off the main thread when the step is built and
//! after every install or connect.

use crate::features::agent_facts::{
    AgentActions, cli_install_button, cli_status_line, connect_client_button, mcp_snippet_box,
};
use crate::features::harness_icons::icon as harness_icon;
use crate::routes::discover::discover_presenters::harness_names;
use crate::routes::settings::agents_settings;
use crate::routes::setup::setup_route::{SetupRoute, ToolChoices};
use crate::routes::setup::setup_view::setup_item_row;
use desktop_app::agent_setup::{CliInstall, McpClient, McpConnection};
use desktop_ui::primitives::status::{Tone, muted_line, status_line};
use domain::harness::HarnessId;
use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, Role, SharedString, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Icon, IconName, separator::Separator, v_flex};
use runtime::preferences::AgentWritePolicy;
use std::path::Path;

pub(crate) const fn agent_access_note(policy: AgentWritePolicy) -> &'static str {
    match policy {
        AgentWritePolicy::Off => "Agents can read your Library but can’t change it.",
        AgentWritePolicy::On => {
            "Agents can change skills. Kitling asks you before they add tools or sources."
        }
    }
}

fn client_status(cli: &CliInstall, client: McpClient, connection: McpConnection) -> (String, Tone) {
    if agents_settings::cli_runs_kitling(cli) {
        agents_settings::mcp_connection_status(client, connection)
    } else {
        ("Needs the command-line tool".to_owned(), Tone::Neutral)
    }
}

const fn can_connect(cli: Option<&CliInstall>) -> bool {
    !matches!(cli, Some(CliInstall::Unavailable))
}

/// Why a chosen harness has no row here.
fn cannot_connect_line(harnesses: &[HarnessId]) -> String {
    let (verb, pronoun) = if harnesses.len() == 1 {
        ("gets", "It")
    } else {
        ("get", "They")
    };
    format!(
        "Kitling can’t connect {} yet. {pronoun} still {verb} your skills.",
        harness_names(harnesses)
    )
}

pub(crate) struct SetupAgentsView {
    route: Entity<SetupRoute>,
    actions: AgentActions,
}

impl SetupAgentsView {
    pub(crate) fn new(route: Entity<SetupRoute>, cx: &Context<Self>) -> Self {
        let mut this = Self {
            route,
            actions: AgentActions::default(),
        };
        this.check(cx);
        this
    }

    const fn actions(&mut self) -> &mut AgentActions {
        &mut self.actions
    }

    /// Whether this build includes the `kitling` command-line tool that agent connections run
    /// through. Once the check reports `CliInstall::Unavailable`, Setup skips the step instead of
    /// showing a dead end.
    pub(crate) fn cli_available(&self) -> bool {
        can_connect(self.actions.cli())
    }

    pub(crate) fn check(&mut self, cx: &Context<Self>) {
        self.actions.check(Self::actions, cx);
    }

    fn install_cli(&mut self, cx: &mut Context<Self>) {
        self.actions.install_cli(Self::actions, cx);
    }

    fn connect(&mut self, client: McpClient, cx: &mut Context<Self>) {
        self.actions.connect(client, Self::actions, cx);
    }

    fn render_cli_row(&self, cx: &Context<Self>) -> impl IntoElement {
        let install = self.actions.cli();
        let status = cli_status_line("setup-cli-status", install, cx);
        let action = cli_install_button(
            "setup-install-cli",
            install,
            self.actions.installing(),
            cx.listener(|this, _, _, cx| this.install_cli(cx)),
        )
        .map(IntoElement::into_any_element);
        setup_item_row(
            "setup-cli-row",
            Icon::new(IconName::SquareTerminal)
                .size_4()
                .text_color(cx.theme().foreground)
                .into_any_element(),
            cx.theme().secondary,
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child("Command-line tool"),
            status,
            action,
            cx,
        )
        .test_support()
        .role(Role::ListItem)
        .aria_label("Command-line tool")
    }

    fn render_client_row(&self, client: McpClient, cx: &Context<Self>) -> impl IntoElement {
        let harness = client.harness();
        let facts = self.actions.facts();
        let cli_ready = facts.is_some_and(|facts| agents_settings::cli_runs_kitling(&facts.cli));
        let connection = facts.map(|facts| facts.connection(client));
        let status = match (facts, connection) {
            (Some(facts), Some(connection)) => {
                let (label, tone) = client_status(&facts.cli, client, connection);
                let icon = tone.icon();
                status_line(
                    crate::features::agent_facts::client_element_id("setup-mcp-status", client),
                    label,
                    tone,
                    icon,
                    cx,
                )
                .into_any_element()
            }
            _ => status_line(
                crate::features::agent_facts::client_element_id("setup-mcp-status", client),
                "Checking",
                Tone::Neutral,
                IconName::LoaderCircle,
                cx,
            )
            .into_any_element(),
        };
        let action = connect_client_button(
            crate::features::agent_facts::client_element_id("setup-connect", client),
            client,
            cli_ready,
            connection,
            self.actions.connecting(),
            cx.listener(move |this, _, _, cx| this.connect(client, cx)),
        )
        .map(IntoElement::into_any_element);
        let said = match (facts, connection) {
            (Some(facts), Some(connection)) => client_status(&facts.cli, client, connection).0,
            _ => "Checking".to_owned(),
        };
        let failed = self.actions.connect_error(client);
        v_flex()
            .w_full()
            .child(
                setup_item_row(
                    SharedString::from(format!(
                        "setup-client-row-{}",
                        client.harness().wire_value()
                    )),
                    harness_icon(harness, cx.theme().mode.is_dark()),
                    cx.theme().secondary,
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(client.label()),
                    status,
                    action,
                    cx,
                )
                .test_support()
                .role(Role::ListItem)
                .aria_label(format!("{}, {said}", client.label())),
            )
            .when_some(failed, |this, error| {
                let path = facts.and_then(|facts| facts.settings_path(client));
                this.child(Self::render_fallback(client, path, error, cx))
            })
    }

    fn render_fallback(
        client: McpClient,
        settings_path: Option<&Path>,
        error: SharedString,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .px_4()
            .pb_3()
            .gap_2()
            .child(status_line(
                crate::features::agent_facts::client_element_id("setup-connect-error", client),
                error,
                Tone::Error,
                IconName::TriangleAlert,
                cx,
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(agents_settings::mcp_instruction(
                        client,
                        settings_path,
                        crate::routes::resources::resource_presenters::display_home(cx).as_deref(),
                    )),
            )
            .child(mcp_snippet_box(
                crate::features::agent_facts::client_element_id("setup-mcp-snippet", client),
                crate::features::agent_facts::client_element_id("setup-mcp-snippet-copy", client),
                client,
                cx,
            ))
    }
}

impl Render for SetupAgentsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !can_connect(self.actions.cli()) {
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
        let clients = McpClient::all()
            .into_iter()
            .filter(|client| choices.chosen.contains(&client.harness()));
        let without_connection = choices
            .chosen
            .iter()
            .copied()
            .filter(|harness| McpClient::for_harness(*harness).is_none())
            .collect::<Vec<_>>();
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
                    .role(Role::List)
                    .aria_label("Agent connections")
                    .w_full()
                    .rounded(cx.theme().radius_lg)
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .children(rows),
            )
            .when(!without_connection.is_empty(), |this| {
                this.child(muted_line(
                    "setup-agents-without-connection",
                    cannot_connect_line(&without_connection),
                    cx,
                ))
            })
            .when_some(self.actions.install_error().cloned(), |this, error| {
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
            client_status(
                &missing,
                McpClient::for_harness(domain::harness::HarnessId::Codex)
                    .unwrap_or_else(|| panic!("an MCP client")),
                McpConnection::NotConnected
            ),
            ("Needs the command-line tool".to_owned(), Tone::Neutral)
        );
        assert_eq!(
            client_status(
                &missing,
                McpClient::for_harness(domain::harness::HarnessId::ClaudeCode)
                    .unwrap_or_else(|| panic!("an MCP client")),
                McpConnection::Connected
            )
            .0,
            "Needs the command-line tool"
        );
        let installed = CliInstall::Installed("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(
                &installed,
                McpClient::for_harness(domain::harness::HarnessId::Codex)
                    .unwrap_or_else(|| panic!("an MCP client")),
                McpConnection::NotConnected
            )
            .0,
            "Not set up"
        );
        let other = CliInstall::OtherCopy("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(
                &other,
                McpClient::for_harness(domain::harness::HarnessId::Codex)
                    .unwrap_or_else(|| panic!("an MCP client")),
                McpConnection::NotConnected
            )
            .0,
            "Not set up",
            "another copy of Kitling runs the server too"
        );
        let foreign = CliInstall::Foreign("/usr/local/bin/kitling".into());
        assert_eq!(
            client_status(
                &foreign,
                McpClient::for_harness(domain::harness::HarnessId::Codex)
                    .unwrap_or_else(|| panic!("an MCP client")),
                McpConnection::Connected
            )
            .0,
            "Needs the command-line tool"
        );
    }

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
