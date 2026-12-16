//! The General page's agent setup: installing the `kitling` command-line tool, and connecting
//! each harness that can run MCP servers ([`McpClient`]) to Kitling's MCP server with the exact
//! snippet to run or paste and whether each tool is connected.
//!
//! The view reads the install and the tools' settings files off the main thread, and only while
//! it is drawn: when General is shown, when the window becomes active again (after the person
//! ran the command in Terminal), after an install, and on "Check again". A window that became
//! active while another page showed is checked when General shows next.

use crate::features::agent_facts::{
    self, AgentActions, cli_install_button, cli_status_line, connect_client_button, mcp_snippet_box,
};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::settings_layout::settings_panel;
use crate::routes::settings::agents_settings;
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::settings::settings_view::settings_error;
use crate::shell::navigation::SettingsPage;
use desktop_app::agent_setup::{self, CliInstall, McpClient, McpConnection};
use desktop_ui::primitives::button::{
    ButtonRole, CONTROL_HEIGHT, button as app_button, icon_button,
};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, status_line};
use gpui::{
    Axis, ClickEvent, Context, Entity, IntoElement, Render, Subscription, Window, div, prelude::*,
    px,
};
use gpui_base::RadioGroup;
use gpui_component::{ActiveTheme as _, IconName, h_flex, v_flex};

pub(crate) const SHOW_SETUP_COMMAND: &str = "Show setup command";
const HIDE_SETUP_COMMAND: &str = "Hide setup command";

pub(crate) struct AgentSetupView {
    actions: AgentActions,
    /// The harness whose setup shows; `None` only when no harness offers MCP setup.
    client: Option<McpClient>,
    page: SettingsPage,
    stale: bool,
    setup_command_open: bool,
    _subscriptions: Vec<Subscription>,
    window_activation: Option<Subscription>,
}

impl AgentSetupView {
    pub(crate) fn new(settings_route: &Entity<SettingsRoute>, cx: &mut Context<Self>) -> Self {
        let page = settings_route.read(cx).page();
        let subscriptions = vec![cx.observe(settings_route, |this, route, cx| {
            let page = route.read(cx).page();
            if page != this.page {
                this.page = page;
                if page == SettingsPage::Agents {
                    this.stale = true;
                    cx.notify();
                }
            }
        })];
        Self {
            actions: AgentActions::default(),
            client: McpClient::first(),
            page,
            stale: true,
            setup_command_open: false,
            _subscriptions: subscriptions,
            window_activation: None,
        }
    }

    const fn actions(&mut self) -> &mut AgentActions {
        &mut self.actions
    }

    fn check(&mut self, cx: &Context<Self>) {
        self.actions.check(Self::actions, cx);
    }

    fn install_cli(&mut self, cx: &mut Context<Self>) {
        self.actions.install_cli(Self::actions, cx);
    }

    fn connect(&mut self, client: McpClient, cx: &mut Context<Self>) {
        self.actions.connect(client, Self::actions, cx);
    }

    fn select_client(&mut self, client: McpClient, cx: &mut Context<Self>) {
        if self.client != Some(client) {
            self.client = Some(client);
            cx.notify();
        }
    }

    fn render_cli_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let install = self.actions.cli();
        let status = cli_status_line("cli-install-status", install, cx);
        let install_button = cli_install_button(
            "install-cli",
            install,
            self.actions.installing(),
            cx.listener(|this, _, _, cx| this.install_cli(cx)),
        );
        settings_panel("Command-line tool")
            .description("Agents and scripts reach your Library with the kitling command.")
            .child(
                SettingRow::new("cli-install-row", agent_setup::CLI_NAME)
                    .description(status)
                    .field(h_flex().children(install_button)),
            )
            .when_some(self.actions.install_error().cloned(), |this, error| {
                this.child(settings_error("cli-install-error", error))
            })
    }

    fn render_client_choice(&self, cx: &Context<Self>) -> RadioGroup {
        let is_dark = cx.theme().mode.is_dark();
        RadioGroup::new("mcp-client-group")
            .aria_label("AI harness")
            .axis(Axis::Horizontal)
            .flex()
            // Every harness that can connect does not fit one row.
            .flex_wrap()
            .gap_1()
            .children(McpClient::all().into_iter().map(|client| {
                let select = cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select_client(client, cx);
                });
                choice(
                    crate::features::agent_facts::client_element_id("mcp-client-option", client),
                    client.label(),
                    Some(client) == self.client,
                    false,
                    cx,
                )
                .h(px(CONTROL_HEIGHT))
                .px_3()
                .flex()
                .items_center()
                .text_sm()
                .on_change(move |_, event, window, cx| select(event, window, cx))
                // The mark beside the name, as on the setup step: most marks aren't known well
                // enough to stand alone.
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(harness_icon(client.harness(), is_dark))
                        .child(client.label()),
                )
            }))
    }

    fn render_setup_command_toggle(&self, cx: &Context<Self>) -> impl IntoElement {
        let open = self.setup_command_open;
        h_flex().child(
            app_button("mcp-show-setup-command", ButtonRole::Neutral)
                .label(if open {
                    HIDE_SETUP_COMMAND
                } else {
                    SHOW_SETUP_COMMAND
                })
                .aria_expanded(open)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.setup_command_open = !this.setup_command_open;
                    cx.notify();
                })),
        )
    }

    fn render_connection_status(
        client: McpClient,
        connection: Option<McpConnection>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        connection.map_or_else(
            || {
                status_line(
                    "mcp-connection-status",
                    "Checking",
                    Tone::Neutral,
                    IconName::LoaderCircle,
                    cx,
                )
                .into_any_element()
            },
            |connection| {
                let (label, tone) = agents_settings::mcp_connection_status(client, connection);
                let icon = tone.icon();
                status_line("mcp-connection-status", label, tone, icon, cx).into_any_element()
            },
        )
    }

    fn render_connect_button(
        &self,
        client: McpClient,
        connection: Option<McpConnection>,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let cli_ready = self
            .actions
            .cli()
            .is_some_and(agents_settings::cli_runs_kitling);
        connect_client_button(
            "mcp-connect",
            client,
            cli_ready,
            connection,
            self.actions.connecting(),
            cx.listener(move |this, _, _, cx| this.connect(client, cx)),
        )
        .map(gpui_component::Sizable::small)
    }

    fn render_mcp_settings(&self, client: McpClient, cx: &Context<Self>) -> impl IntoElement {
        let facts = self.actions.facts();
        let connection = facts.map(|facts| facts.connection(client));
        let status = Self::render_connection_status(client, connection, cx);
        let cli = self.actions.cli();
        let cli_missing = cli.and_then(agents_settings::cli_missing_note);
        let connect = self.render_connect_button(client, connection, cx);
        let connect_error = self.actions.connect_error(client);
        let steps = agents_settings::shows_connection_steps(cli);
        // A connected harness needs no setup: the command stays behind a closed disclosure.
        let connected = connection == Some(McpConnection::Connected);
        let steps_open = steps && (!connected || self.setup_command_open);
        // Installing comes first when it can; a build without the tool only says so.
        let (cli_tone, cli_icon) = if matches!(cli, Some(CliInstall::Unavailable)) {
            (Tone::Neutral, IconName::Info)
        } else {
            (Tone::Warning, IconName::TriangleAlert)
        };
        settings_panel("MCP connection")
        .description("Your AI harnesses use your Library through Kitling’s MCP server while Kitling is open.")
        .child(
            v_flex()
                .id("mcp-setup")
                .gap_3()
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(self.render_client_choice(cx))
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .child(status)
                                .when_some(connect, gpui::ParentElement::child)
                                .child(
                                    icon_button(
                                        "mcp-check-again",
                                        "Check again",
                                        IconName::Redo2,
                                        cx,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                                ),
                        ),
                )
                .when(steps && connected, |this| {
                    this.child(self.render_setup_command_toggle(cx))
                })
                .when(steps_open, |this| {
                    this.child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(agents_settings::mcp_instruction(
                                client,
                                facts.and_then(|facts| facts.settings_path(client)),
                            )),
                    )
                    .child(mcp_snippet_box("mcp-snippet", "mcp-snippet-copy", client, cx))
                })
                .when(steps_open && client.uses_settings_file(), |this| {
                    this.child(
                        h_flex().child(
                            app_button("open-mcp-config", ButtonRole::Neutral)
                                .label("Open config file")
                                .on_click(move |_, window, cx| {
                                    agent_facts::open_settings_file(client, window, cx);
                                }),
                        ),
                    )
                })
                .when_some(connect_error, |this, error| {
                    this.child(status_line(
                        "mcp-connect-error",
                        error,
                        Tone::Error,
                        IconName::TriangleAlert,
                        cx,
                    ))
                })
                .when_some(cli_missing, |this, note| {
                    this.child(status_line("mcp-needs-cli", note, cli_tone, cli_icon, cx))
                }),
        )
    }
}

impl Render for AgentSetupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.window_activation.is_none() {
            // Coming back from Terminal after running the setup command re-checks it.
            self.window_activation =
                Some(cx.observe_window_activation(window, |this, window, cx| {
                    if window.is_window_active() {
                        this.stale = true;
                        cx.notify();
                    }
                }));
        }
        if std::mem::take(&mut self.stale) {
            self.check(cx);
        }
        // A build without the tool says so once, under the connection steps, so its own
        // section would only repeat it.
        let cli_included = !matches!(self.actions.cli(), Some(CliInstall::Unavailable));
        v_flex()
            .gap_6()
            .when(cli_included, |this| {
                this.child(self.render_cli_settings(cx))
            })
            .children(
                self.client
                    .map(|client| self.render_mcp_settings(client, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::account_session::AccountRuntime;

    /// Nothing is checked until the view is drawn: not when it is built (the shell builds it at
    /// launch), and not when General is chosen while Settings is not shown. The view is never
    /// drawn here, so the tools' real settings are never read.
    #[gpui::test]
    fn nothing_is_checked_before_the_view_is_drawn(cx: &mut gpui::TestAppContext) {
        let (route, view) = cx.update(|cx| {
            let runtime = AccountRuntime::shared(cx);
            let route = cx.new(|cx| SettingsRoute::new(runtime, cx));
            let view = cx.new(|cx| AgentSetupView::new(&route, cx));
            (route, view)
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert!(!view.actions.has_check_task());
            assert!(view.stale, "the first render checks");
        });

        for page in [SettingsPage::About, SettingsPage::Agents] {
            route.update(cx, |route, cx| route.set_page(page, cx));
            cx.run_until_parked();
        }
        view.read_with(cx, |view, _| {
            assert!(!view.actions.has_check_task());
            assert!(view.stale);
        });
    }

    /// Agent access offers Connect for a harness that isn't connected, as Setup does, rather
    /// than only the command to run.
    #[gpui::test]
    fn settings_offers_connect_while_not_connected(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{TempLibrary, open_library, settle_library};
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
        let (shell, cx) = open_library(cx, &library);
        shell.update_in(cx, |shell, window, cx| {
            shell.open_settings_page(SettingsPage::Agents, window, cx);
        });
        settle_library(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
        });
        settle_library(cx);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let connect = desktop_ui::rendered_node(window, "mcp-connect");
            assert_eq!(connect.label(), Some("Connect Claude Code"));
        });
    }
}
