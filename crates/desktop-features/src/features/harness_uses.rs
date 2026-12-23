//! Use in…: the toolbar button that copies what a saved prompt or context needs in each harness
//! that is on, or connects the harness first. Prompts and Contexts both show it.
//!
//! The menu names what a pick does, never the command itself, so the page stays the same size
//! with one harness or ten.

use super::agent_facts::{AgentActions, AgentFacts, connect_client};
use crate::routes::settings::agents_settings;
use desktop_app::agent_setup::{McpClient, McpConnection};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use domain::harness::HarnessId;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, SharedString, Subscription,
    Task, WeakEntity, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    notification::Notification,
};
use std::rc::Rc;

pub(crate) const USE_IN: &str = "Use in…";

/// What is being used.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UseSubject {
    /// The name Kitling serves it under as an MCP prompt.
    pub(crate) prompt: String,
    /// What to ask for in a harness that can't run MCP prompts.
    pub(crate) words: String,
}

/// Copies the subject's full text, as the page's own Copy does.
pub(crate) type CopyText = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Debug, Eq, PartialEq)]
enum HarnessUse {
    /// Runs the prompt by its command.
    Command(String),
    /// Connected, with no command for prompts: ask for it in words.
    Words(String),
    /// Its spec names no way to connect it, so it takes the full text.
    Paste,
    /// Kitling can connect it from here.
    Connect(McpClient),
    /// Connecting it takes a step in Settings › Agent access.
    SetUp,
}

impl HarnessUse {
    fn of(harness: HarnessId, facts: &AgentFacts, subject: &UseSubject) -> Self {
        let Some(client) = McpClient::for_harness(harness) else {
            return Self::Paste;
        };
        match facts.connection(client) {
            McpConnection::Connected | McpConnection::SomeProjects => client
                .prompt_command(&subject.prompt)
                .map_or_else(|| Self::Words(subject.words.clone()), Self::Command),
            McpConnection::NotConnected if agents_settings::cli_runs_kitling(&facts.cli) => {
                Self::Connect(client)
            }
            McpConnection::NotConnected
            | McpConnection::NeedsExtension
            | McpConnection::Unknown => Self::SetUp,
        }
    }

    const fn works_now(&self) -> bool {
        matches!(self, Self::Command(_) | Self::Words(_) | Self::Paste)
    }

    /// What picking it in the menu does.
    const fn action(&self) -> &'static str {
        match self {
            Self::Command(_) => "Copy command",
            Self::Words(_) => "Copy request",
            Self::Paste => "Copy full text",
            Self::Connect(_) => "Connect…",
            Self::SetUp => "Set up…",
        }
    }
}

/// Each harness in `on` with its use, the ones it works in now first.
fn uses(
    on: &[HarnessId],
    facts: &AgentFacts,
    subject: &UseSubject,
) -> Vec<(HarnessId, HarnessUse)> {
    let mut uses = on
        .iter()
        .map(|harness| (*harness, HarnessUse::of(*harness, facts, subject)))
        .collect::<Vec<_>>();
    uses.sort_by_key(|(_, how)| !how.works_now());
    uses
}

pub(crate) enum HarnessUsesEvent {
    OpenAgentAccess,
}

pub(crate) struct HarnessUses {
    actions: AgentActions,
    connecting: Option<Task<()>>,
    _availability: Option<Subscription>,
}

impl EventEmitter<HarnessUsesEvent> for HarnessUses {}

impl HarnessUses {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let availability = cx
            .try_global::<ApplicationSupervisor>()
            .map(|supervisor| supervisor.harness_availability().clone())
            .map(|availability| cx.observe(&availability, |this, _, cx| this.refresh(cx)));
        let mut this = Self {
            actions: AgentActions::default(),
            connecting: None,
            _availability: availability,
        };
        this.refresh(cx);
        this
    }

    /// Reads which harnesses are connected again.
    pub(crate) fn refresh(&mut self, cx: &Context<Self>) {
        self.actions.check(|this: &mut Self| &mut this.actions, cx);
    }

    /// The command or words for the first harness `subject` works in now.
    pub(crate) fn first_use(&self, subject: &UseSubject, cx: &App) -> Option<String> {
        uses(&harnesses_on(cx), self.actions.facts()?, subject)
            .into_iter()
            .find_map(|(_, how)| match how {
                HarnessUse::Command(text) | HarnessUse::Words(text) => Some(text),
                HarnessUse::Connect(_) | HarnessUse::SetUp | HarnessUse::Paste => None,
            })
    }

    fn connect(&mut self, client: McpClient, window: &Window, cx: &mut Context<Self>) {
        if self.connecting.is_some() {
            return;
        }
        let connect = connect_client(client, cx);
        self.connecting = Some(cx.spawn_in(window, async move |this, cx| {
            let error = connect.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.connecting = None;
                this.refresh(cx);
                window.push_notification(
                    error.map_or_else(
                        || Notification::success(format!("{} is connected", client.label())),
                        Notification::error,
                    ),
                    cx,
                );
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn harnesses_on(cx: &App) -> Vec<HarnessId> {
    cx.try_global::<ApplicationSupervisor>()
        .map_or_default(|supervisor| supervisor.active_harnesses(cx))
}

/// Does what [`HarnessUse::action`] says.
fn pick(
    view: &WeakEntity<HarnessUses>,
    harness: HarnessId,
    how: &HarnessUse,
    copy_text: &CopyText,
    window: &mut Window,
    cx: &mut App,
) {
    match how {
        HarnessUse::Command(text) | HarnessUse::Words(text) => {
            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            let name = runtime::harness_catalog::display_name(harness);
            window.push_notification(
                Notification::success(format!("Copied. Paste it into {name}.")),
                cx,
            );
        }
        // The page's Copy confirms on its own button.
        HarnessUse::Paste => copy_text(window, cx),
        HarnessUse::Connect(client) => {
            let _ = view.update(cx, |this, cx| this.connect(*client, window, cx));
        }
        HarnessUse::SetUp => {
            let _ = view.update(cx, |_, cx| cx.emit(HarnessUsesEvent::OpenAgentAccess));
        }
    }
}

/// The toolbar button for `subject`; the page showing it observes `state`. With one harness on
/// it acts at once. `None` when no harness is on, or the only one takes just the full text,
/// which the page's own Copy gives.
pub(crate) fn use_in_button(
    state: &Entity<HarnessUses>,
    subject: &UseSubject,
    copy_text: CopyText,
    cx: &App,
) -> Option<AnyElement> {
    let on = harnesses_on(cx);
    if on.is_empty() {
        return None;
    }
    let view = state.downgrade();
    let state = state.read(cx);
    let connecting = state.connecting.is_some();
    let button = app_button("use-in-harness", ButtonRole::Neutral)
        .small()
        .flex_shrink(1.)
        .min_w_0();
    // Until the connections are read, no harness's use is known.
    let Some(facts) = state.actions.facts() else {
        return Some(button.label(USE_IN).disabled(true).into_any_element());
    };
    if connecting {
        return Some(
            button
                .label("Connecting…")
                .disabled(true)
                .into_any_element(),
        );
    }
    let uses = uses(&on, facts, subject);
    if let [(harness, how)] = uses.as_slice() {
        let (harness, how) = (*harness, how.clone());
        let name = runtime::harness_catalog::display_name(harness);
        let label = match &how {
            HarnessUse::Command(_) | HarnessUse::Words(_) => format!("Copy for {name}"),
            HarnessUse::Connect(_) => format!("Connect {name}"),
            HarnessUse::SetUp => format!("Set up {name}"),
            HarnessUse::Paste => return None,
        };
        return Some(
            button
                .label(label)
                .on_click(move |_, window, cx| {
                    pick(&view, harness, &how, &copy_text, window, cx);
                })
                .into_any_element(),
        );
    }
    Some(
        button
            .label(USE_IN)
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                let mut worked = false;
                uses.iter().fold(menu, |menu, (harness, how)| {
                    let menu = if worked && !how.works_now() {
                        menu.separator()
                    } else {
                        menu
                    };
                    worked = how.works_now();
                    menu.item(use_item(
                        &view,
                        *harness,
                        how.clone(),
                        Rc::clone(&copy_text),
                    ))
                })
            })
            .into_any_element(),
    )
}

fn use_item(
    view: &WeakEntity<HarnessUses>,
    harness: HarnessId,
    how: HarnessUse,
    copy_text: CopyText,
) -> PopupMenuItem {
    let view = view.clone();
    let name: SharedString = runtime::harness_catalog::display_name(harness).into();
    let action = how.action();
    let label = format!("{name}, {action}");
    PopupMenuItem::element(move |_, cx| {
        h_flex()
            .w_full()
            .min_w(px(220.))
            .justify_between()
            .gap_4()
            .child(name.clone())
            .child(div().text_color(cx.theme().muted_foreground).child(action))
    })
    .accessibility_label(label)
    .on_click(move |_, window, cx| pick(&view, harness, &how, &copy_text, window, cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::agent_setup::{AgentSetup, CliInstall, CliInstallError, McpConnectError};
    use std::path::PathBuf;

    fn subject() -> UseSubject {
        UseSubject {
            prompt: "standup".into(),
            words: "Use my Kitling prompt ‘Standup’".into(),
        }
    }

    fn facts(cli: CliInstall, connections: &[(HarnessId, McpConnection)]) -> AgentFacts {
        AgentFacts::with_connections(cli, connections)
    }

    fn installed() -> CliInstall {
        CliInstall::Installed("/usr/local/bin/kitling".into())
    }

    #[test]
    fn each_harness_says_what_works_there_and_the_working_ones_come_first() {
        let facts = facts(
            installed(),
            &[
                (HarnessId::ClaudeCode, McpConnection::NotConnected),
                (HarnessId::Codex, McpConnection::Connected),
                (HarnessId::OpenCode, McpConnection::Connected),
            ],
        );
        let on = [
            HarnessId::ClaudeCode,
            HarnessId::DeepSeek,
            HarnessId::Codex,
            HarnessId::OpenCode,
        ];
        let connect = McpClient::for_harness(HarnessId::ClaudeCode).map(HarnessUse::Connect);
        assert_eq!(
            uses(&on, &facts, &subject())
                .into_iter()
                .map(|(harness, how)| (harness, Some(how)))
                .collect::<Vec<_>>(),
            [
                (HarnessId::DeepSeek, Some(HarnessUse::Paste)),
                (
                    HarnessId::Codex,
                    Some(HarnessUse::Words("Use my Kitling prompt ‘Standup’".into()))
                ),
                (
                    HarnessId::OpenCode,
                    Some(HarnessUse::Command("/kitling:standup".into()))
                ),
                (HarnessId::ClaudeCode, connect),
            ]
        );
    }

    #[test]
    fn a_harness_kitling_cannot_connect_from_here_is_set_up_in_settings() {
        let how = |cli, connection| {
            HarnessUse::of(
                HarnessId::ClaudeCode,
                &facts(cli, &[(HarnessId::ClaudeCode, connection)]),
                &subject(),
            )
        };
        assert_eq!(
            how(CliInstall::NotInstalled, McpConnection::NotConnected),
            HarnessUse::SetUp,
            "Connect needs the command-line tool"
        );
        assert_eq!(
            how(installed(), McpConnection::NeedsExtension),
            HarnessUse::SetUp
        );
        assert_eq!(how(installed(), McpConnection::Unknown), HarnessUse::SetUp);
    }

    /// Codex and `OpenCode` start connected; Connect registers Kitling in the rest.
    struct Connections(std::sync::Mutex<Vec<HarnessId>>);

    impl Connections {
        fn connected(&self) -> std::sync::MutexGuard<'_, Vec<HarnessId>> {
            self.0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }

    impl AgentSetup for Connections {
        fn cli_install(&self) -> CliInstall {
            installed()
        }
        fn install_cli(&self) -> Result<PathBuf, CliInstallError> {
            Err(CliInstallError::Sandboxed)
        }
        fn settings_path(&self, _: McpClient) -> Option<PathBuf> {
            None
        }
        fn connection(&self, client: McpClient) -> McpConnection {
            if self.connected().contains(&client.harness()) {
                McpConnection::Connected
            } else {
                McpConnection::NotConnected
            }
        }
        fn settings_file_to_open(&self, _: McpClient) -> std::io::Result<Option<PathBuf>> {
            Ok(None)
        }
        fn connect(&self, client: McpClient) -> Result<(), McpConnectError> {
            self.connected().push(client.harness());
            Ok(())
        }
        fn install_command_line_tools(&self) {}
        fn uninstall_plugin(&self, _: HarnessId, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn switch_plugin_skill(&self, _: HarnessId, _: &str, _: bool) -> Result<(), String> {
            Ok(())
        }
    }

    #[gpui::test]
    fn picking_a_harness_copies_what_it_needs_and_connecting_it_gives_its_command(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::test_harness::{
            TempLibrary, install_harness_stub, open_library_at_home, settle_library,
        };
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
        library
            .create_prompt("Standup", "Write my standup")
            .unwrap_or_else(|error| panic!("prompt: {error}"));
        let host = desktop_app::host::Host {
            agent_setup: std::sync::Arc::new(Connections(std::sync::Mutex::new(vec![
                HarnessId::Codex,
                HarnessId::OpenCode,
            ]))),
            ..desktop_app::host::Host::inert()
        };
        let home = tempfile::tempdir().unwrap_or_else(|error| panic!("home: {error}"));
        for command in ["claude", "codex", "opencode", "dsh"] {
            install_harness_stub(home.path(), command);
        }
        let on = [
            HarnessId::ClaudeCode,
            HarnessId::Codex,
            HarnessId::OpenCode,
            HarnessId::DeepSeek,
        ];
        let (shell, cx) = open_library_at_home(cx, &library, home.path(), on);
        cx.update(|_, cx| host.install(cx));
        shell.update_in(cx, |shell, window, cx| {
            shell.show_prompts(&crate::actions::ShowPrompts, window, cx);
        });
        settle_library(cx);
        // Codex, OpenCode and DeepSeek work now; Claude Code follows, to connect.
        let copied_by_picking = |nth: usize, cx: &mut gpui::VisualTestContext| {
            let button = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                desktop_ui::rendered_node(window, "use-in-harness").bounds()
            });
            cx.simulate_click(button.center(), gpui::Modifiers::default());
            settle_library(cx);
            for _ in 0..nth {
                cx.simulate_keystrokes("down");
            }
            cx.simulate_keystrokes("enter");
            settle_library(cx);
            cx.read_from_clipboard().and_then(|item| item.text())
        };
        assert_eq!(
            copied_by_picking(1, cx).as_deref(),
            Some("Use my Kitling prompt ‘Standup’")
        );
        assert_eq!(
            copied_by_picking(2, cx).as_deref(),
            Some("/kitling:standup")
        );
        assert_eq!(
            copied_by_picking(3, cx).as_deref(),
            Some("Write my standup")
        );
        assert_eq!(
            copied_by_picking(4, cx).as_deref(),
            Some("Write my standup"),
            "Connect copies nothing"
        );
        assert_eq!(
            copied_by_picking(1, cx).as_deref(),
            Some("/mcp__kitling__standup"),
            "once connected, Claude Code comes first"
        );
    }
}
