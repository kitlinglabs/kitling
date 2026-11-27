//! The process-wide GitHub connection Setup and Settings → Sources share: whether Kitling is
//! connected, the device-flow sign-in while it runs, and what it found.
//!
//! Nothing here starts on its own. Connecting begins only when the person presses Connect
//! GitHub; the stored connection is read only when a screen that shows it opens; and what was
//! found is checked again only when such a screen opens, when the person asks, or when they
//! come back from choosing organizations on GitHub.

use crate::account::{CredentialStore, unix_now};
use crate::github_connection::{
    DeviceAuthorization, Discovery, GitHubClient, GitHubError, TokenPoll, discover,
};
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, Global, Task};
use std::sync::Arc;
use std::time::Duration;

/// GitHub's own answer to polling too fast: wait this much longer from then on.
const SLOW_DOWN: Duration = Duration::from_secs(5);

struct ProcessGitHub(Entity<GitHubSession>);
impl Global for ProcessGitHub {}

/// Opens a URL in the system browser. Tests replace it so they never launch one.
pub(crate) type OpenUrl = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Why connecting or finding failed, in words the screens show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GitHubFailure {
    /// The code was not entered in time.
    CodeExpired,
    /// The person declined on GitHub.
    Declined,
    /// The grant was revoked, or the tokens expired.
    AccessEnded,
    Offline,
    RateLimited,
    /// Keychain would not give Kitling its stored GitHub sign-in (denied, locked or
    /// cancelled).
    Keychain,
    /// GitHub answered something unusable.
    Unreadable,
}

impl GitHubFailure {
    const fn of(error: &GitHubError) -> Self {
        match error {
            GitHubError::Unauthorized => Self::AccessEnded,
            GitHubError::Offline => Self::Offline,
            GitHubError::RateLimited => Self::RateLimited,
            GitHubError::Credentials(_) => Self::Keychain,
            GitHubError::NotConfigured | GitHubError::InvalidResponse => Self::Unreadable,
        }
    }

    /// Whether the person is still connected, so Try again searches rather than signs in.
    #[must_use]
    pub const fn still_connected(self) -> bool {
        matches!(
            self,
            Self::Offline | Self::RateLimited | Self::Unreadable | Self::Keychain
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GitHubState {
    /// This build has no GitHub App: nothing about GitHub is shown.
    Unavailable,
    /// Reading Keychain.
    Loading,
    Disconnected,
    RequestingCode,
    /// The code is shown; `opened` once the person copied it and GitHub opened.
    AwaitingApproval {
        user_code: String,
        opened: bool,
    },
    /// Looking through the organizations; `login` once known from an earlier search.
    Searching {
        login: Option<String>,
    },
    Connected(Arc<Discovery>),
    Failed(GitHubFailure),
}

pub struct GitHubSession {
    client: Option<Arc<dyn GitHubClient>>,
    store: Arc<dyn CredentialStore>,
    open_url: OpenUrl,
    state: GitHubState,
    /// The device flow's code, while one runs.
    device: Option<DeviceAuthorization>,
    /// Look again once the window is active: the person went to GitHub to choose
    /// organizations.
    recheck_on_return: bool,
    /// The running sign-in or search; replacing it cancels the old one.
    task: Option<Task<()>>,
}

impl GitHubSession {
    /// The session every window shares, created (and its stored connection read) on first use.
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(session) = cx.try_global::<ProcessGitHub>() {
            return session.0.clone();
        }
        // The composition root decides what GitHub and the token store are: tests and the
        // verify sandbox get none and an in-memory store.
        let host = crate::host::Host::get(cx);
        let open_browser = host.open_browser;
        let entity = cx.new(|cx| {
            let mut session = Self::new(
                host.github_client,
                host.github_credentials,
                Arc::new(move |url: &str| open_browser(url).is_ok()),
            );
            session.load(cx);
            session
        });
        cx.set_global(ProcessGitHub(entity.clone()));
        entity
    }

    pub(crate) fn new(
        client: Option<Arc<dyn GitHubClient>>,
        store: Arc<dyn CredentialStore>,
        open_url: OpenUrl,
    ) -> Self {
        Self {
            state: if client.is_some() {
                GitHubState::Loading
            } else {
                GitHubState::Unavailable
            },
            client,
            store,
            open_url,
            device: None,
            recheck_on_return: false,
            task: None,
        }
    }

    #[must_use]
    pub const fn state(&self) -> &GitHubState {
        &self.state
    }

    fn set(&mut self, state: GitHubState, cx: &mut Context<Self>) {
        self.state = state;
        cx.notify();
    }

    /// Reads the stored connection: connected people are searched for at once.
    pub(crate) fn load(&mut self, cx: &Context<Self>) {
        if self.client.is_none() {
            return;
        }
        let store = self.store.clone();
        let read = cx.background_spawn(async move { store.load() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let stored = read.await;
            let _ = this.update(cx, |this, cx| match stored {
                Ok(Some(_)) => this.search(None, cx),
                Ok(None) => this.set(GitHubState::Disconnected, cx),
                Err(error) => {
                    tracing::warn!(error = %error, "couldn't read the GitHub sign-in from Keychain");
                    this.set(GitHubState::Failed(GitHubFailure::Keychain), cx);
                }
            });
        }));
    }

    /// Starts the device flow: asks GitHub for a code to show.
    pub fn connect(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.device = None;
        self.set(GitHubState::RequestingCode, cx);
        let request = cx.background_spawn(async move { client.request_device_code() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let code = request.await;
            let _ = this.update(cx, |this, cx| match code {
                Ok(code) => {
                    let user_code = code.user_code.clone();
                    this.device = Some(code);
                    this.set(
                        GitHubState::AwaitingApproval {
                            user_code,
                            opened: false,
                        },
                        cx,
                    );
                    this.poll(cx);
                }
                Err(error) => this.set(GitHubState::Failed(GitHubFailure::of(&error)), cx),
            });
        }));
    }

    /// Copies the code and opens GitHub's page for it, in one step.
    pub fn copy_and_open(&mut self, cx: &mut Context<Self>) {
        let Some(device) = &self.device else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(device.user_code.clone()));
        let opened = (self.open_url)(&device.verification_uri);
        if let GitHubState::AwaitingApproval { opened: shown, .. } = &mut self.state {
            *shown = opened;
            cx.notify();
        }
    }

    /// Polls until the person approves, declines, or the code expires.
    fn poll(&mut self, cx: &Context<Self>) {
        let (Some(client), Some(device)) = (self.client.clone(), self.device.clone()) else {
            return;
        };
        let store = self.store.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            let mut interval = Duration::from_secs(device.interval.max(1));
            let mut waited = Duration::ZERO;
            let lifetime = Duration::from_secs(device.expires_in);
            let outcome = loop {
                cx.background_executor().timer(interval).await;
                waited += interval;
                let client = client.clone();
                let code = device.device_code.clone();
                let answer = cx
                    .background_spawn(async move { client.poll_device_token(&code) })
                    .await;
                match answer {
                    Ok(TokenPoll::Pending) if waited < lifetime => {}
                    Ok(TokenPoll::SlowDown) if waited < lifetime => interval += SLOW_DOWN,
                    Ok(TokenPoll::Pending | TokenPoll::SlowDown | TokenPoll::Expired) => {
                        break Err(GitHubFailure::CodeExpired);
                    }
                    Ok(TokenPoll::Denied) => break Err(GitHubFailure::Declined),
                    Ok(TokenPoll::Granted(tokens)) => {
                        let store = store.clone();
                        let saved = cx
                            .background_spawn(async move { store.save(&tokens.to_stored()) })
                            .await;
                        break saved.map_err(|error| {
                            tracing::warn!(error = %error, "couldn't save the GitHub sign-in to Keychain");
                            GitHubFailure::Keychain
                        });
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "GitHub sign-in failed");
                        break Err(GitHubFailure::of(&error));
                    }
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.device = None;
                match outcome {
                    Ok(()) => this.search(None, cx),
                    Err(failure) => this.set(GitHubState::Failed(failure), cx),
                }
            });
        }));
    }

    /// Stops a sign-in that is waiting for the code.
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.task = None;
        self.device = None;
        self.set(GitHubState::Disconnected, cx);
    }

    /// Looks through the organizations again, when connected.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let login = match &self.state {
            GitHubState::Connected(found) => Some(found.login.clone()),
            GitHubState::Failed(failure) if failure.still_connected() => None,
            _ => return,
        };
        self.search(login, cx);
    }

    fn search(&mut self, login: Option<String>, cx: &mut Context<Self>) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.set(GitHubState::Searching { login }, cx);
        let store = self.store.clone();
        let search = cx
            .background_spawn(async move { discover(client.as_ref(), store.as_ref(), unix_now()) });
        self.task = Some(cx.spawn(async move |this, cx| {
            let found = search.await;
            let _ = this.update(cx, |this, cx| {
                let state = match found {
                    Ok(found) => GitHubState::Connected(Arc::new(found)),
                    // The tokens are gone: not connected any more, and the row says why.
                    Err(error) => {
                        tracing::warn!(error = %error, "couldn't look through the GitHub organizations");
                        GitHubState::Failed(GitHubFailure::of(&error))
                    }
                };
                this.set(state, cx);
            });
        }));
    }

    /// Opens GitHub's page for choosing which organizations Kitling can see, and looks again
    /// once the person comes back.
    pub fn choose_organizations(&mut self, cx: &mut Context<Self>) {
        let Some(client) = &self.client else {
            return;
        };
        if (self.open_url)(&client.choose_organizations_url()) {
            self.recheck_on_return = true;
        }
        cx.notify();
    }

    /// The window became active: look again if the person was choosing organizations.
    pub fn window_activated(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.recheck_on_return) {
            self.refresh(cx);
        }
    }

    /// Removes the tokens from Keychain. The grant itself is revoked on GitHub, since that
    /// needs the client secret Kitling does not have.
    pub fn disconnect(&mut self, cx: &Context<Self>) {
        self.task = None;
        self.device = None;
        let store = self.store.clone();
        let clear = cx.background_spawn(async move { store.clear() });
        self.task = Some(cx.spawn(async move |this, cx| {
            let cleared = clear.await;
            let _ = this.update(cx, |this, cx| {
                let state = if cleared.is_ok() {
                    GitHubState::Disconnected
                } else {
                    GitHubState::Failed(GitHubFailure::Keychain)
                };
                this.set(state, cx);
            });
        }));
    }

    /// GitHub's page where the person revokes Kitling's access.
    pub fn open_authorized_apps(&self) {
        let _ = (self.open_url)(AUTHORIZED_APPS_URL);
    }
}

/// Where a person revokes a GitHub App's access to their account.
pub(crate) const AUTHORIZED_APPS_URL: &str = "https://github.com/settings/apps/authorizations";

#[cfg(test)]
#[path = "github_session_tests.rs"]
mod tests;
