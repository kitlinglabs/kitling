//! Settings → Agent access's connections: installing the `kitling` command-line tool, and
//! connecting each harness on this Mac that can run MCP servers ([`McpClient`]) to Kitling's MCP
//! server, with the exact snippet to run or paste behind a disclosure.
//!
//! The view reads the install and the tools' settings files off the main thread, and only while
//! it is drawn: when the page is shown, when the window becomes active again (after the person
//! ran the command in Terminal), after an install, and on "Check again". A window that became
//! active while another page showed is checked when this one shows next.

use crate::features::agent_facts::{
    self, AgentActions, cli_install_button, cli_status_line, connect_client_button, mcp_snippet_box,
};
use crate::features::harness_icons::icon as harness_icon;
use crate::features::settings_layout::settings_panel;
use crate::routes::settings::agents_settings;
use crate::routes::settings::harnesses_view::NONE_FOUND_NOTE;
use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::settings::settings_view::settings_error;
use crate::shell::navigation::SettingsPage;
use desktop_app::agent_setup::{self, CliInstall, McpClient, McpConnection};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{
    ButtonRole, button as app_button, disclosure_button, icon_button,
};
use desktop_ui::primitives::setting_row::SettingRow;
use desktop_ui::primitives::status::{Tone, muted_line, status_line};
use gpui::{
    AnyElement, App, Context, Entity, IntoElement, Render, Subscription, Window, div, prelude::*,
};
use gpui_component::{ActiveTheme as _, IconName, h_flex, separator::Separator, v_flex};

const MANUAL_SETUP: &str = "Manual setup";

pub(crate) struct AgentSetupView {
    actions: AgentActions,
    page: SettingsPage,
    stale: bool,
    /// The harness whose manual setup is open.
    manual_setup: Option<McpClient>,
    _subscriptions: Vec<Subscription>,
    window_activation: Option<Subscription>,
}

impl AgentSetupView {
    pub(crate) fn new(settings_route: &Entity<SettingsRoute>, cx: &mut Context<Self>) -> Self {
        let page = settings_route.read(cx).page();
        let mut subscriptions = vec![cx.observe(settings_route, |this, route, cx| {
            let page = route.read(cx).page();
            if page != this.page {
                this.page = page;
                if page == SettingsPage::Agents {
                    this.stale = true;
                    cx.notify();
                }
            }
        })];
        if let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |_, _, cx| cx.notify()));
        }
        Self {
            actions: AgentActions::default(),
            page,
            stale: true,
            manual_setup: None,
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

    /// The harnesses on this Mac that can connect; `None` until detection lands.
    fn installed_clients(cx: &App) -> Option<Vec<McpClient>> {
        let availability = cx
            .try_global::<ApplicationSupervisor>()?
            .harness_availability()
            .read(cx);
        availability.detection_landed().then(|| {
            McpClient::all()
                .into_iter()
                .filter(|client| {
                    availability
                        .read_model()
                        .harnesses
                        .iter()
                        .any(|state| state.detected && state.harness == client.harness())
                })
                .collect()
        })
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

    /// One harness: Connected, or Connect. What else its settings say is a line under its name.
    fn render_client_row(&self, client: McpClient, cx: &Context<Self>) -> AnyElement {
        let id = |prefix: &str| agent_facts::client_element_id(prefix, client);
        let facts = self.actions.facts();
        let connection = facts.map(|facts| facts.connection(client));
        let cli = self.actions.cli();
        let status = |connection: McpConnection| {
            let (label, tone) = agents_settings::mcp_connection_status(client, connection);
            let icon = tone.icon();
            status_line(id("mcp-connection-status"), label, tone, icon, cx).into_any_element()
        };
        let checking = connection.is_none().then(|| {
            status_line(
                id("mcp-connection-status"),
                "Checking",
                Tone::Neutral,
                IconName::LoaderCircle,
                cx,
            )
            .into_any_element()
        });
        let (short, problem) = match connection {
            None => (checking, None),
            Some(McpConnection::Connected) => (Some(status(McpConnection::Connected)), None),
            Some(McpConnection::NotConnected) => (None, None),
            Some(other) => (None, Some(status(other))),
        };
        let connect = connect_client_button(
            id("mcp-connect"),
            client,
            cli.is_some_and(agents_settings::cli_runs_kitling),
            connection,
            self.actions.connecting(),
            cx.listener(move |this, _, _, cx| this.connect(client, cx)),
        );
        let open = self.manual_setup == Some(client);
        let manual = disclosure_button(id("mcp-manual-setup"), MANUAL_SETUP, open, cx)
            .accessibility_label(format!("{MANUAL_SETUP} for {}", client.label()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.manual_setup = (!open).then_some(client);
                cx.notify();
            }));
        v_flex()
            .gap_3()
            .child(
                SettingRow::new(id("mcp-client-row"), client.label())
                    .leading(harness_icon(client.harness(), cx.theme().mode.is_dark()))
                    .when_some(problem, SettingRow::description)
                    .field(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .children(short)
                            .child(manual)
                            .children(connect),
                    ),
            )
            .when_some(self.actions.connect_error(client), |this, error| {
                this.child(status_line(
                    id("mcp-connect-error"),
                    error,
                    Tone::Error,
                    IconName::TriangleAlert,
                    cx,
                ))
            })
            .when(open, |this| {
                this.child(self.render_manual_setup(client, cx))
            })
            .into_any_element()
    }

    /// The command to run or the config to paste, for connecting `client` by hand.
    fn render_manual_setup(&self, client: McpClient, cx: &Context<Self>) -> impl IntoElement {
        let facts = self.actions.facts();
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(agents_settings::mcp_instruction(
                        client,
                        facts.and_then(|facts| facts.settings_path(client)),
                        crate::routes::resources::resource_presenters::display_home(cx).as_deref(),
                    )),
            )
            .child(mcp_snippet_box(
                "mcp-snippet",
                "mcp-snippet-copy",
                client,
                cx,
            ))
            .when(client.uses_settings_file(), |this| {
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
    }

    fn render_mcp_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let cli = self.actions.cli();
        // Installing comes first when it can; a build without the tool only says so.
        let (cli_tone, cli_icon) = if matches!(cli, Some(CliInstall::Unavailable)) {
            (Tone::Neutral, IconName::Info)
        } else {
            (Tone::Warning, IconName::TriangleAlert)
        };
        let clients = Self::installed_clients(cx);
        let mut rows = match &clients {
            None => vec![muted_line("mcp-looking", "Checking", cx).into_any_element()],
            Some(clients) if clients.is_empty() => {
                vec![muted_line("mcp-no-harness", NONE_FOUND_NOTE, cx).into_any_element()]
            }
            // A build without the tool can connect nothing: the note alone says so.
            Some(_) if !agents_settings::shows_connection_steps(cli) => Vec::new(),
            Some(clients) => clients
                .iter()
                .map(|client| self.render_client_row(*client, cx))
                .collect(),
        };
        if clients.is_some_and(|clients| !clients.is_empty()) {
            rows.extend(cli.and_then(agents_settings::cli_missing_note).map(|note| {
                status_line("mcp-needs-cli", note, cli_tone, cli_icon, cx).into_any_element()
            }));
        }
        settings_panel("MCP connection")
            .action(
                icon_button("mcp-check-again", "Check again", IconName::Redo2, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
            )
            .children(rows.into_iter().enumerate().flat_map(|(index, row)| {
                (index > 0)
                    .then(|| Separator::horizontal().into_any_element())
                    .into_iter()
                    .chain([row])
            }))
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
            .child(self.render_mcp_settings(cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::account_session::AccountRuntime;

    /// The shell builds this view at launch; the view is never drawn here, so the tools' real
    /// settings are never read.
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

    #[gpui::test]
    fn settings_offers_connect_while_not_connected(cx: &mut gpui::TestAppContext) {
        use crate::test_harness::{
            Connections, TempLibrary, install_harness_stub, open_library_at_home, settle_library,
        };
        use domain::harness::HarnessId;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("home: {error}"));
        install_harness_stub(home.path(), "claude");
        let (shell, cx) = open_library_at_home(cx, &library, home.path(), [HarnessId::ClaudeCode]);
        let host = desktop_app::host::Host {
            agent_setup: Connections::with([]),
            ..desktop_app::host::Host::inert()
        };
        cx.update(|_, cx| host.install(cx));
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
            let connect = desktop_ui::rendered_node(window, "mcp-connect-claude-code");
            assert_eq!(connect.label(), Some("Connect Claude Code"));
            assert!(
                gpui_base::test_support::find(window, &[], &"mcp-client-row-cursor".into())
                    .is_none(),
                "one not on this Mac has no row"
            );
        });
    }
}
