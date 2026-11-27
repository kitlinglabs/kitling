//! The GitHub connection row Setup's sources step and Settings → Sources share: what it says in
//! each state, its one action, and the device-flow code.

use desktop_app::github_connection::organizations_label;
use desktop_app::github_session::{GitHubFailure, GitHubSession, GitHubState};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::status::Tone;
use gpui::{
    AnyElement, App, Context, Entity, FontWeight, IntoElement, ParentElement as _, Role,
    SharedString, Styled as _, Subscription, Window, div, prelude::*,
};
use gpui_component::{ActiveTheme as _, button::Button};

/// Follows the window for the GitHub row: coming back from GitHub (choosing organizations)
/// looks again, and a connected session looks through the organizations once now.
pub(crate) fn watch_window<T: 'static>(
    session: &Entity<GitHubSession>,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Subscription {
    if matches!(session.read(cx).state(), GitHubState::Connected(_)) {
        let session = session.clone();
        cx.defer(move |cx| session.update(cx, GitHubSession::refresh));
    }
    let session = session.clone();
    cx.observe_window_activation(window, move |_, window, cx| {
        if window.is_window_active() {
            session.update(cx, GitHubSession::window_activated);
        }
    })
}

/// The row's buttons, in order: Cancel (while it applies), then its action. `ids` names the
/// two in the place they show.
pub(crate) fn action_buttons(
    line: &GitHubLine,
    session: &Entity<GitHubSession>,
    ids: [&'static str; 2],
) -> impl Iterator<Item = Button> {
    let [cancel, action] = ids;
    line.cancel
        .then(|| action_button(cancel, GitHubAction::Cancel, session))
        .into_iter()
        .chain(line.action.map(|next| action_button(action, next, session)))
}

pub(crate) const GITHUB_ICON_PATH: &str = "ui/github.svg";
pub(crate) const ORGANIZATIONS_HEADING: &str = "From your organizations";
pub(crate) const CHOOSE_ORGANIZATIONS: &str = "Choose organizations";
pub(crate) const DISCONNECT_TITLE: &str = "Disconnect GitHub?";
pub(crate) const DISCONNECT_DETAIL: &str =
    "Sources you added stay. To remove Kitling’s access completely, also revoke it on GitHub.";
pub(crate) const DISCONNECT: &str = "Disconnect";
pub(crate) const DISCONNECT_AND_REVOKE: &str = "Disconnect and open GitHub";

/// Where the row is shown: its title differs, since Setup names what it finds and Settings
/// names the service.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Place {
    Setup,
    Settings,
}

/// The row's one action (and, while the code shows, Cancel beside it).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GitHubAction {
    Connect,
    CopyAndOpen,
    Cancel,
    /// Search again when still connected, else connect again.
    TryAgain,
    ChooseOrganizations,
}

impl GitHubAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Connect => "Connect GitHub",
            Self::CopyAndOpen => "Copy and open GitHub",
            Self::Cancel => "Cancel",
            Self::TryAgain => "Try again",
            Self::ChooseOrganizations => CHOOSE_ORGANIZATIONS,
        }
    }
}

/// What the row says and offers in one state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GitHubLine {
    pub(crate) title: String,
    pub(crate) status: String,
    pub(crate) tone: Tone,
    /// Waiting on GitHub: the status shows a spinner.
    pub(crate) busy: bool,
    /// The device-flow code, shown only in Kitling.
    pub(crate) code: Option<String>,
    pub(crate) action: Option<GitHubAction>,
    pub(crate) cancel: bool,
}

impl GitHubLine {
    fn new(title: impl Into<String>, status: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            status: status.into(),
            tone: Tone::Neutral,
            busy: false,
            code: None,
            action: None,
            cancel: false,
        }
    }

    const fn action(mut self, action: GitHubAction) -> Self {
        self.action = Some(action);
        self
    }

    const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    const fn busy(mut self) -> Self {
        self.busy = true;
        self
    }
}

/// What the row shows in `state`. `None` when nothing about GitHub shows: a build without a
/// GitHub App, while Keychain is read, and in Setup once plugins were found (they show under a
/// heading instead). `shown` counts the plugin repositories Setup lists.
pub(crate) fn github_line(state: &GitHubState, place: Place, shown: usize) -> Option<GitHubLine> {
    let not_connected = match place {
        Place::Setup => "Your GitHub organizations",
        Place::Settings => "GitHub",
    };
    let signed_in = |login: &str| match place {
        Place::Setup => format!("GitHub · @{login}"),
        Place::Settings => "GitHub".to_owned(),
    };
    Some(match state {
        GitHubState::Unavailable | GitHubState::Loading => return None,
        GitHubState::Disconnected => GitHubLine::new(
            not_connected,
            "Find plugins your team publishes. Read-only.",
        )
        .action(GitHubAction::Connect),
        GitHubState::RequestingCode => {
            GitHubLine::new(not_connected, "Asking GitHub for a code").busy()
        }
        GitHubState::AwaitingApproval { user_code, opened } => {
            let mut line = GitHubLine::new(
                not_connected,
                if *opened {
                    "Waiting for you to approve on GitHub"
                } else {
                    "Enter this code on GitHub"
                },
            )
            .action(GitHubAction::CopyAndOpen);
            line.busy = *opened;
            line.code = Some(user_code.clone());
            line.cancel = true;
            line
        }
        GitHubState::Searching { login } => GitHubLine::new(
            login
                .as_deref()
                .map_or_else(|| not_connected.to_owned(), signed_in),
            "Looking in your organizations",
        )
        .busy(),
        GitHubState::Connected(found) => match place {
            Place::Settings => {
                let count = found.organizations.len();
                GitHubLine::new(
                    "GitHub",
                    format!(
                        "Connected as @{} · {count} {}",
                        found.login,
                        if count == 1 {
                            "organization"
                        } else {
                            "organizations"
                        }
                    ),
                )
                .tone(Tone::Success)
            }
            Place::Setup if found.organizations.is_empty() => GitHubLine::new(
                signed_in(&found.login),
                "Kitling can’t see any of your organizations yet.",
            )
            .action(GitHubAction::ChooseOrganizations),
            Place::Setup if shown == 0 => GitHubLine::new(
                signed_in(&found.login),
                format!(
                    "No plugins found in {}.",
                    organizations_label(&found.organizations)
                ),
            )
            .action(GitHubAction::ChooseOrganizations),
            Place::Setup => return None,
        },
        GitHubState::Failed(failure) => {
            let status = match failure {
                GitHubFailure::CodeExpired => "The code expired before it was entered.",
                GitHubFailure::Declined => "Not connected. You declined on GitHub.",
                GitHubFailure::AccessEnded => "Kitling’s access to GitHub ended.",
                GitHubFailure::Offline => "Couldn’t reach GitHub.",
                GitHubFailure::RateLimited => {
                    "GitHub is limiting requests. Try again in a few minutes."
                }
                GitHubFailure::Keychain => {
                    "Keychain didn’t give Kitling its GitHub sign-in. Allow access when asked."
                }
                GitHubFailure::Unreadable => "GitHub sent an answer Kitling couldn’t read.",
            };
            let action = match failure {
                GitHubFailure::Declined | GitHubFailure::AccessEnded => GitHubAction::Connect,
                _ => GitHubAction::TryAgain,
            };
            GitHubLine::new(not_connected, status)
                .tone(Tone::Error)
                .action(action)
        }
    })
}

/// Runs `action` on the shared session.
pub(crate) fn perform(action: GitHubAction, session: &Entity<GitHubSession>, cx: &mut App) {
    session.update(cx, |session, cx| match action {
        GitHubAction::Connect => session.connect(cx),
        GitHubAction::CopyAndOpen => session.copy_and_open(cx),
        GitHubAction::Cancel => session.cancel(cx),
        GitHubAction::ChooseOrganizations => session.choose_organizations(cx),
        GitHubAction::TryAgain => match session.state() {
            GitHubState::Failed(failure) if failure.still_connected() => session.refresh(cx),
            _ => session.connect(cx),
        },
    });
}

/// The button for `action`: Copy and open GitHub is the primary step while the code shows.
pub(crate) fn action_button(
    id: &'static str,
    action: GitHubAction,
    session: &Entity<GitHubSession>,
) -> Button {
    let role = if action == GitHubAction::CopyAndOpen {
        ButtonRole::Primary
    } else {
        ButtonRole::Neutral
    };
    let session = session.clone();
    app_button(id, role)
        .label(action.label())
        .on_click(move |_, _, cx| perform(action, &session, cx))
}

/// The device-flow code, large and in a monospaced face so it reads unambiguously.
pub(crate) fn code_chip(code: &str, cx: &App) -> AnyElement {
    let code = SharedString::from(code.to_owned());
    div()
        .id("github-device-code")
        .role(Role::Status)
        .aria_label(SharedString::from(format!(
            "Code to enter on GitHub: {code}"
        )))
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().background)
        .font_family("Menlo")
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(code)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use desktop_app::github_connection::Discovery;
    use std::sync::Arc;

    fn connected(organizations: &[&str]) -> GitHubState {
        GitHubState::Connected(Arc::new(Discovery {
            login: "adamf".to_owned(),
            organizations: organizations
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            repositories: Vec::new(),
        }))
    }

    #[test]
    fn nothing_shows_without_a_github_app_or_while_reading_keychain() {
        assert_eq!(
            github_line(&GitHubState::Unavailable, Place::Setup, 0),
            None
        );
        assert_eq!(github_line(&GitHubState::Loading, Place::Settings, 0), None);
    }

    #[test]
    fn the_code_shows_with_one_step_and_cancel() {
        let line = github_line(
            &GitHubState::AwaitingApproval {
                user_code: "WDJB-MJHT".to_owned(),
                opened: false,
            },
            Place::Setup,
            0,
        )
        .unwrap_or_else(|| panic!("a line"));
        assert_eq!(line.code.as_deref(), Some("WDJB-MJHT"));
        assert_eq!(line.action, Some(GitHubAction::CopyAndOpen));
        assert!(line.cancel && !line.busy);
    }

    /// Setup: every empty result offers Choose organizations; found plugins show under the
    /// heading instead of this row.
    #[test]
    fn setup_says_what_it_found() {
        let none =
            github_line(&connected(&[]), Place::Setup, 0).unwrap_or_else(|| panic!("a line"));
        assert_eq!(none.title, "GitHub · @adamf");
        assert_eq!(
            none.status,
            "Kitling can’t see any of your organizations yet."
        );
        assert_eq!(none.action, Some(GitHubAction::ChooseOrganizations));
        let empty = github_line(&connected(&["acme", "globex"]), Place::Setup, 0)
            .unwrap_or_else(|| panic!("a line"));
        assert_eq!(empty.status, "No plugins found in acme or globex.");
        assert_eq!(github_line(&connected(&["acme"]), Place::Setup, 2), None);
    }

    #[test]
    fn settings_names_the_connection() {
        let line = github_line(&connected(&["acme", "globex"]), Place::Settings, 0)
            .unwrap_or_else(|| panic!("a line"));
        assert_eq!(line.title, "GitHub");
        assert_eq!(line.status, "Connected as @adamf · 2 organizations");
        assert_eq!(line.tone, Tone::Success);
        assert_eq!(line.action, None, "Settings acts from the row's menu");
    }

    #[test]
    fn failures_say_why_and_offer_the_way_forward() {
        let line = |failure| {
            github_line(&GitHubState::Failed(failure), Place::Setup, 0)
                .unwrap_or_else(|| panic!("a line"))
        };
        assert_eq!(
            line(GitHubFailure::CodeExpired).action,
            Some(GitHubAction::TryAgain)
        );
        assert_eq!(
            line(GitHubFailure::Declined).action,
            Some(GitHubAction::Connect)
        );
        assert_eq!(
            line(GitHubFailure::AccessEnded).action,
            Some(GitHubAction::Connect)
        );
        assert_eq!(line(GitHubFailure::Offline).tone, Tone::Error);
    }
}
