//! The General page's agent setup: installing the `kitling` command-line tool, and connecting
//! Claude Code or Codex to Kitling's MCP server with the exact snippet to run or paste and
//! whether each tool is connected.
//!
//! The view reads the install and the tools' settings files off the main thread, and only while
//! it is drawn: when General is shown, when the window becomes active again (after the person
//! ran the command in Terminal), after an install, and on "Check again". A window that became
//! active while another page showed is checked when General shows next.

use crate::features::agent_facts::{self, AgentFacts};
use crate::features::harness_icons::icon as harness_icon;
use crate::routes::settings::agents_settings;
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::settings::settings_view::{settings_error, settings_panel};
use crate::routes::setup::setup_agents_view::client_harness;
use crate::shell::navigation::SettingsPage;
use desktop_app::agent_setup::{self, CliInstall, McpClient, McpConnection};
use desktop_ui::primitives::button::{
    ButtonRole, CONTROL_HEIGHT, button as app_button, icon_button,
};
use desktop_ui::primitives::controls::choice;
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, status_line};
use gpui::{
    Axis, ClickEvent, Context, Entity, IntoElement, Render, SharedString, Subscription, Task,
    Window, div, prelude::*, px,
};
use gpui_base::RadioGroup;
use gpui_component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _, clipboard::Clipboard, h_flex,
    v_flex,
};

/// The closed disclosure that holds a connected harness's setup command.
pub(crate) const SHOW_SETUP_COMMAND: &str = "Show setup command";
const HIDE_SETUP_COMMAND: &str = "Hide setup command";

pub(crate) struct AgentSetupView {
    /// `None` until the first check finishes.
    facts: Option<AgentFacts>,
    client: McpClient,
    install_error: Option<SharedString>,
    installing: bool,
    page: SettingsPage,
    /// The facts may be out of date: the next render checks them. Only a view that is drawn
    /// checks, so nothing is read at launch or while another page shows.
    stale: bool,
    /// Whether a connected harness's setup command is shown anyway.
    setup_command_open: bool,
    /// The harness being connected, while it is.
    connecting: Option<McpClient>,
    /// The harness Kitling could not connect, and why; the steps stay open beside it.
    connect_error: Option<(McpClient, SharedString)>,
    check_task: Option<Task<()>>,
    install_task: Option<Task<()>>,
    connect_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
    /// Built on first render, which is the first time the view has its window.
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
            facts: None,
            client: McpClient::ClaudeCode,
            install_error: None,
            installing: false,
            page,
            stale: true,
            setup_command_open: false,
            connecting: None,
            connect_error: None,
            check_task: None,
            connect_task: None,
            install_task: None,
            _subscriptions: subscriptions,
            window_activation: None,
        }
    }

    /// Reads the install and the tools' settings in the background, then shows them.
    fn check(&mut self, cx: &Context<Self>) {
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
        self.install_task = Some(cx.spawn(async move |this, cx| {
            let error = install.await;
            let _ = this.update(cx, |this, cx| {
                this.installing = false;
                this.install_error = error;
                this.check(cx);
                cx.notify();
            });
        }));
    }

    /// Connects `client` as Setup does, then checks again.
    fn connect(&mut self, client: McpClient, cx: &mut Context<Self>) {
        if self.connecting.is_some() {
            return;
        }
        self.connecting = Some(client);
        self.connect_error = None;
        cx.notify();
        let connect = agent_facts::connect_client(client, cx);
        self.connect_task = Some(cx.spawn(async move |this, cx| {
            let error = connect.await;
            let _ = this.update(cx, |this, cx| {
                this.connecting = None;
                this.connect_error = error.map(|error| (client, error));
                this.check(cx);
                cx.notify();
            });
        }));
    }

    fn select_client(&mut self, client: McpClient, cx: &mut Context<Self>) {
        if self.client != client {
            self.client = client;
            cx.notify();
        }
    }

    fn render_cli_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let install = self.facts.as_ref().map(|facts| facts.cli.clone());
        let status = install.as_ref().map_or_else(
            || {
                status_line(
                    "cli-install-status",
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
                status_line("cli-install-status", label, tone, icon, cx).into_any_element()
            },
        );
        let action = install
            .as_ref()
            .and_then(agents_settings::cli_install_action);
        settings_panel(
            "Command-line tool",
            Some("Agents and scripts reach your Library with the kitling command."),
        )
        .child(
            SettingRow::new("cli-install-row", agent_setup::CLI_NAME)
                .description(status)
                .field(h_flex().when(action.is_some() || self.installing, |this| {
                    this.child(
                        app_button("install-cli", ButtonRole::Neutral)
                            .label(action.unwrap_or("Install"))
                            .loading(self.installing)
                            .disabled(self.installing)
                            .tooltip(format!(
                                "Link the kitling command at {}",
                                agent_setup::CLI_LINK_PATH
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.install_cli(cx))),
                    )
                })),
        )
        .when_some(self.install_error.clone(), |this, error| {
            this.child(settings_error("cli-install-error", error))
        })
    }

    fn render_client_choice(&self, cx: &Context<Self>) -> RadioGroup {
        let is_dark = cx.theme().mode.is_dark();
        RadioGroup::new("mcp-client-group")
            .aria_label("AI harness")
            .axis(Axis::Horizontal)
            .flex()
            // Five harnesses do not fit one row at compact width.
            .flex_wrap()
            .gap_1()
            .children(McpClient::ALL.map(|client| {
                let select = cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select_client(client, cx);
                });
                choice(
                    ("mcp-client-option", client.index()),
                    client.label(),
                    client == self.client,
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
                        .child(harness_icon(client_harness(client), is_dark))
                        .child(client.label()),
                )
            }))
    }

    /// The snippet as the person will run or paste it, in the monospace face, with a copy
    /// button.
    fn render_snippet(client: McpClient, cx: &Context<Self>) -> impl IntoElement {
        let snippet = agents_settings::mcp_snippet(client);
        // A settings file's entry is pasted, not run.
        let copy_label = if client.uses_settings_file() {
            "Copy config"
        } else {
            "Copy command"
        };
        h_flex()
            .id("mcp-snippet")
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
                Clipboard::new("mcp-snippet-copy")
                    .value(snippet)
                    .tooltip(copy_label)
                    .with_size(gpui_component::Size::Small),
            )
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

    /// Where the chosen harness's connection stands, or that it is still being checked.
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

    /// As in Setup: Connect for a harness that isn't connected everywhere, ready once the
    /// command-line tool, which every connection runs through, is installed.
    fn render_connect_button(
        &self,
        connection: Option<McpConnection>,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let client = self.client;
        let cli = self.facts.as_ref().map(|facts| &facts.cli);
        connection
            .is_some_and(|connection| connection != McpConnection::Connected)
            .then(|| {
                app_button("mcp-connect", ButtonRole::Neutral)
                    .small()
                    .label("Connect")
                    .accessibility_label(format!("Connect {}", client.label()))
                    .loading(self.connecting == Some(client))
                    .disabled(
                        !cli.is_some_and(agents_settings::cli_runs_kitling)
                            || self.connecting.is_some(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.connect(client, cx)))
            })
    }

    fn render_mcp_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let client = self.client;
        let connection = self.facts.as_ref().map(|facts| facts.connection(client));
        let status = Self::render_connection_status(client, connection, cx);
        let cli = self.facts.as_ref().map(|facts| &facts.cli);
        let cli_missing = cli.and_then(agents_settings::cli_missing_note);
        let connect = self.render_connect_button(connection, cx);
        let connect_error = self
            .connect_error
            .as_ref()
            .filter(|(failed, _)| *failed == client)
            .map(|(_, error)| error.clone());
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
        settings_panel(
            "Connect AI harnesses",
            Some("Your AI harnesses use your Library through Kitling’s MCP server while Kitling is open."),
        )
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
                                self.facts
                                    .as_ref()
                                    .and_then(|facts| facts.settings_path(client)),
                            )),
                    )
                    .child(Self::render_snippet(client, cx))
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
        let cli_included = !matches!(
            self.facts.as_ref().map(|facts| &facts.cli),
            Some(CliInstall::Unavailable)
        );
        v_flex()
            .gap_6()
            .when(cli_included, |this| {
                this.child(self.render_cli_settings(cx))
            })
            .child(self.render_mcp_settings(cx))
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
            assert!(view.check_task.is_none());
            assert!(view.stale, "the first render checks");
        });

        for page in [SettingsPage::About, SettingsPage::Agents] {
            route.update(cx, |route, cx| route.set_page(page, cx));
            cx.run_until_parked();
        }
        view.read_with(cx, |view, _| {
            assert!(view.check_task.is_none());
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
