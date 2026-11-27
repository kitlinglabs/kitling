//! Process-owned account orchestration shared by every desktop window.

use crate::account::{
    AccountClient, AccountClientError, AccountRequestId, AccountSession, AccountSessionState,
    AuthenticatedAccount, BrowserAuthCancel, BrowserAuthMode, Credential, CredentialStore,
    CredentialStoreError, HostedIdentity, OAuthTokenKind, OAuthTokens, SecretString,
    service::{RestoredSession, load_credential, restore_credential, sign_out, store_account},
};
use crate::host::Host;
use gpui::Context;
use gpui::{App, AppContext as _, Entity, Global, Task};
use std::sync::Arc;

struct ProcessAccount(Entity<AccountRuntime>);
impl Global for ProcessAccount {}

/// Opens a URL in the system browser. Tests replace it so they never launch one.
pub type OpenBrowser = Arc<dyn Fn(&str) -> Result<(), AccountClientError> + Send + Sync>;

/// Signs in through the system browser: the account service's authorize page, then back to the
/// app with a code to exchange.
pub trait BrowserSignIn: Send + Sync {
    /// Runs one sign-in. It opens the authorize page with `open_browser`, sends each step it
    /// reaches, must not block while waiting for the browser, and must end promptly once
    /// `cancel` is raised.
    fn sign_in(
        &self,
        mode: BrowserAuthMode,
        open_browser: OpenBrowser,
        cancel: BrowserAuthCancel,
        steps: async_channel::Sender<SignInStep>,
    ) -> futures::future::BoxFuture<'static, Result<AuthenticatedAccount, AccountClientError>>;
}

pub struct AccountRuntime {
    session: AccountSession,
    client: Arc<dyn AccountClient>,
    /// Runs the browser sign-in; `None` (a sandboxed process) fails every sign-in at once. In
    /// production it is the same hosted service as `client`.
    browser: Option<Arc<dyn BrowserSignIn>>,
    open_browser: OpenBrowser,
    credentials: Arc<dyn CredentialStore>,
    auth_error: Option<AccountAuthError>,
    browser_auth: Option<BrowserAuthAttempt>,
    restore_attempt: Option<RestoreAttempt>,
}

/// Where an in-flight browser sign-in is.
///
/// It starts at `OpeningBrowser`, moves to
/// `WaitingForBrowser` once the authorize page was handed to the browser, and to `Exchanging`
/// once the browser returned a code. It then ends, and the attempt is dropped, in one of:
/// signed in (the session settles on the account); cancelled here (the session returns to where
/// it started, with no error); or cancelled in the browser, timed out, or failed (the same, and
/// `auth_error` says which: `AuthCanceled`, `AuthTimedOut`, or another error).
///
/// All transitions
/// are in `impl AccountRuntime`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SignInStep {
    OpeningBrowser,
    WaitingForBrowser {
        /// Whether the system browser was started with `authorization_url`.
        browser_opened: bool,
        /// The authorize page, for opening again.
        authorization_url: String,
    },
    Exchanging,
}

/// The in-flight sign-in that `cancel_browser_auth` can abandon. It owns the task that awaits
/// the sign-in, so dropping the attempt cancels the task and a late result is never applied.
struct BrowserAuthAttempt {
    request: AccountRequestId,
    cancel: BrowserAuthCancel,
    step: SignInStep,
    _task: Task<()>,
}

/// How long a Keychain read may take before the Account page says macOS is asking.
pub const KEYCHAIN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The in-flight launch restore. It owns the task that awaits it, so dropping the attempt
/// (Continue without account, Try again) drops a late result.
struct RestoreAttempt {
    request: AccountRequestId,
    waiting_for_keychain: bool,
    _task: Task<()>,
}

impl AccountRuntime {
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(account) = cx.try_global::<ProcessAccount>() {
            return account.0.clone();
        }
        let host = Host::get(cx);
        let entity = cx.new(|_| match host.browser_sign_in {
            Some(browser) => Self::new(
                host.account_client,
                browser,
                host.account_credentials,
                host.open_browser,
            ),
            None => Self::offline(host.account_client, host.account_credentials),
        });
        cx.set_global(ProcessAccount(entity.clone()));
        entity
    }

    pub fn new(
        client: Arc<dyn AccountClient>,
        browser: Arc<dyn BrowserSignIn>,
        credentials: Arc<dyn CredentialStore>,
        open_browser: OpenBrowser,
    ) -> Self {
        Self::with_browser(client, Some(browser), credentials, open_browser)
    }

    /// A runtime that signs in nowhere and opens no browser (a sandboxed process, whose
    /// `client` is [`OfflineAccountClient`]): a sign-in fails as if no browser could open.
    fn offline(client: Arc<dyn AccountClient>, credentials: Arc<dyn CredentialStore>) -> Self {
        Self::with_browser(
            client,
            None,
            credentials,
            Arc::new(|_: &str| Err(AccountClientError::BrowserUnavailable)),
        )
    }

    fn with_browser(
        client: Arc<dyn AccountClient>,
        browser: Option<Arc<dyn BrowserSignIn>>,
        credentials: Arc<dyn CredentialStore>,
        open_browser: OpenBrowser,
    ) -> Self {
        Self {
            session: AccountSession::default(),
            client,
            browser,
            open_browser,
            credentials,
            auth_error: None,
            browser_auth: None,
            restore_attempt: None,
        }
    }

    #[must_use]
    pub fn state(&self) -> AccountSessionState {
        self.session.state()
    }
    #[must_use]
    pub const fn auth_error(&self) -> Option<&AccountAuthError> {
        self.auth_error.as_ref()
    }
    /// Whether startup found an expired signed-in session. The account state is then the
    /// signed-out `LocalOnlyGuest`; this flag lets Settings say why and offer sign-in.
    #[must_use]
    pub const fn session_expired(&self) -> bool {
        self.session.session_expired()
    }
    /// Where the in-flight sign-in is, if one is.
    #[must_use]
    pub fn sign_in_step(&self) -> Option<&SignInStep> {
        self.browser_auth.as_ref().map(|attempt| &attempt.step)
    }
    /// Starts a sign-in that has reached `step`, without contacting any service.
    #[cfg(any(test, feature = "test-support"))]
    pub fn show_sign_in_step_for_test(&mut self, step: SignInStep, cx: &mut Context<Self>) {
        self.begin_browser_auth_using(
            BrowserAuthMode::SignIn,
            |_, _, _| std::future::pending(),
            cx,
        );
        if let Some(attempt) = &mut self.browser_auth {
            attempt.step = step;
        }
    }
    /// Starts a launch restore that is still waiting on the Keychain past [`KEYCHAIN_WAIT`],
    /// without reading any credential.
    #[cfg(any(test, feature = "test-support"))]
    pub fn show_waiting_for_keychain_for_test(&mut self, cx: &mut Context<Self>) {
        self.restore_using(std::future::pending(), cx);
        if let Some(attempt) = &mut self.restore_attempt {
            attempt.waiting_for_keychain = true;
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn mark_session_expired_for_test(&mut self, cx: &mut Context<Self>) {
        self.session.expire_for_test();
        cx.notify();
    }
    pub fn clear_auth_error(&mut self, cx: &mut Context<Self>) {
        self.auth_error = None;
        cx.notify();
    }

    /// Restores the stored session, once per process. A launch never creates a hosted guest:
    /// with no stored credential the session stays local. A Keychain read that takes longer
    /// than [`KEYCHAIN_WAIT`] (macOS is asking the person) is reported by
    /// [`Self::waiting_for_keychain`], so the page can offer to go on without the account.
    pub fn restore(&mut self, cx: &mut Context<Self>) {
        let credentials = self.credentials.clone();
        let load = cx.background_spawn(async move { load_credential(credentials.as_ref()) });
        self.restore_using(load, cx);
    }

    fn restore_using(
        &mut self,
        load: impl Future<Output = Result<Option<Credential>, CredentialStoreError>> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = self.session.begin_restore() else {
            return;
        };
        let client = self.client.clone();
        let credentials = self.credentials.clone();
        let task = cx.spawn(async move |runtime, cx| {
            let wait = cx.background_executor().timer(KEYCHAIN_WAIT);
            let load = std::pin::pin!(load);
            let loaded = match futures::future::select(load, wait).await {
                futures::future::Either::Left((loaded, _)) => loaded,
                futures::future::Either::Right(((), load)) => {
                    let _ = runtime.update(cx, |runtime, cx| {
                        if let Some(attempt) = &mut runtime.restore_attempt {
                            attempt.waiting_for_keychain = true;
                        }
                        cx.notify();
                    });
                    load.await
                }
            };
            let result = match loaded {
                Ok(credential) => {
                    cx.background_spawn(async move {
                        restore_credential(client.as_ref(), credentials.as_ref(), credential)
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            let _ = runtime.update(cx, |runtime, cx| {
                runtime.restore_attempt = None;
                match result {
                    Ok(RestoredSession::Account(account)) => {
                        runtime.session.finish_load(request, account);
                    }
                    Ok(RestoredSession::SessionExpired) => {
                        runtime.session.finish_local_only(request, true);
                    }
                    Ok(RestoredSession::NoAccount | RestoredSession::Unavailable)
                    | Err(CredentialStoreError::Canceled) => {
                        runtime.session.finish_local_only(request, false);
                    }
                    Err(error) => {
                        runtime.auth_error = Some(AccountAuthError::Credentials(error));
                        runtime.session.finish_local_only(request, false);
                    }
                }
                cx.notify();
            });
        });
        self.restore_attempt = Some(RestoreAttempt {
            request,
            waiting_for_keychain: false,
            _task: task,
        });
        cx.notify();
    }

    /// Whether the restore has waited on the Keychain for longer than [`KEYCHAIN_WAIT`]: macOS
    /// is probably showing a dialog the person has not answered.
    #[must_use]
    pub fn waiting_for_keychain(&self) -> bool {
        self.restore_attempt
            .as_ref()
            .is_some_and(|attempt| attempt.waiting_for_keychain)
    }

    /// Continue without account: stops waiting on the restore and stays local for this run.
    /// A late Keychain answer is dropped with the restore's task.
    pub fn continue_without_account(&mut self, cx: &mut Context<Self>) {
        let Some(attempt) = self.restore_attempt.take() else {
            return;
        };
        self.session.finish_local_only(attempt.request, false);
        cx.notify();
    }

    /// Try again: drops the waiting restore and starts a new one.
    pub fn retry_restore(&mut self, cx: &mut Context<Self>) {
        let Some(attempt) = self.restore_attempt.take() else {
            return;
        };
        self.session.abandon_load(attempt.request);
        self.restore(cx);
    }

    pub fn begin_browser_auth(&mut self, mode: BrowserAuthMode, cx: &mut Context<Self>) {
        let browser = self.browser.clone();
        let open_browser = self.open_browser.clone();
        self.begin_browser_auth_using(
            mode,
            move |mode, cancel, steps| async move {
                if let Some(browser) = browser {
                    browser.sign_in(mode, open_browser, cancel, steps).await
                } else {
                    tracing::info!("verify sandbox: not signing in");
                    Err(AccountClientError::BrowserUnavailable)
                }
            },
            cx,
        );
    }

    fn begin_browser_auth_using<Authentication>(
        &mut self,
        mode: BrowserAuthMode,
        // Polled on the background executor. It sends each step it reaches, must not block
        // while waiting for the browser, and must end promptly once `cancel` is raised, as
        // `BrowserAuthFlow::wait_for_code` does.
        authenticate: impl FnOnce(
            BrowserAuthMode,
            BrowserAuthCancel,
            async_channel::Sender<SignInStep>,
        ) -> Authentication
        + Send
        + 'static,
        cx: &mut Context<Self>,
    ) where
        Authentication:
            Future<Output = Result<AuthenticatedAccount, AccountClientError>> + Send + 'static,
    {
        let Some(request) = self.session.begin_sign_in() else {
            return;
        };
        self.auth_error = None;
        let cancel = BrowserAuthCancel::default();
        let client = self.client.clone();
        let credentials = self.credentials.clone();
        let work_cancel = cancel.clone();
        let (step_sender, steps) = async_channel::bounded(1);
        let work = cx.background_spawn(async move {
            let account = authenticate(mode, work_cancel.clone(), step_sender)
                .await
                .map_err(AccountAuthError::from)?;
            // A cancelled sign-in must not persist a credential the user walked away from.
            if work_cancel.is_cancelled() {
                if let Credential::OAuth(tokens) = &account.credential {
                    // Best effort: the tokens are dropped either way.
                    let _ = client.revoke(&tokens.refresh_token, OAuthTokenKind::Refresh);
                }
                return Err(AccountAuthError::Cancelled);
            }
            store_account(account, credentials.as_ref()).map_err(AccountAuthError::from)
        });
        let task = cx.spawn(async move |runtime, cx| {
            // The sender closes when the sign-in ends, whichever way.
            while let Ok(step) = steps.recv().await {
                let _ = runtime.update(cx, |runtime, cx| {
                    runtime.advance_sign_in(step);
                    cx.notify();
                });
            }
            let result = work.await;
            let _ = runtime.update(cx, |runtime, cx| {
                // Only the current attempt's task is still alive to get here.
                runtime.browser_auth = None;
                match result {
                    Ok(account) => {
                        runtime.session.finish_load(request, account);
                    }
                    // A failed sign-in keeps the identity it started from, as Cancel does.
                    Err(error) => {
                        runtime.session.abandon_load(request);
                        runtime.auth_error = Some(error);
                    }
                }
                cx.notify();
            });
        });
        self.browser_auth = Some(BrowserAuthAttempt {
            request,
            cancel,
            step: SignInStep::OpeningBrowser,
            _task: task,
        });
        cx.notify();
    }

    /// `OpeningBrowser` → `WaitingForBrowser` → `Exchanging`; any other move is ignored.
    fn advance_sign_in(&mut self, next: SignInStep) {
        let Some(attempt) = &mut self.browser_auth else {
            return;
        };
        let admitted = matches!(
            (&attempt.step, &next),
            (
                SignInStep::OpeningBrowser,
                SignInStep::WaitingForBrowser { .. }
            ) | (SignInStep::WaitingForBrowser { .. }, SignInStep::Exchanging)
        );
        if admitted {
            attempt.step = next;
        }
    }

    /// Opens the authorize page again while waiting: the browser may not have opened, or its tab
    /// was closed. The same `state` and PKCE verifier stay valid.
    pub fn open_browser_again(&mut self, cx: &mut Context<Self>) {
        let open_browser = self.open_browser.clone();
        let Some(BrowserAuthAttempt {
            step:
                SignInStep::WaitingForBrowser {
                    browser_opened,
                    authorization_url,
                },
            ..
        }) = &mut self.browser_auth
        else {
            return;
        };
        *browser_opened = open_browser(authorization_url).is_ok();
        cx.notify();
    }

    /// Abandons an in-flight browser sign-in: the session returns to its previous state, new
    /// account operations are admitted again, and dropping the attempt's task drops the sign-in
    /// before it can store a credential. Cancelling the attempt also wakes the loopback wait in
    /// `BrowserAuthFlow::wait_for_code`, so its thread stops and releases the port promptly.
    pub fn cancel_browser_auth(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(attempt) = self.browser_auth.take() else {
            return false;
        };
        attempt.cancel.cancel();
        self.session.abandon_load(attempt.request);
        self.auth_error = None;
        cx.notify();
        true
    }

    pub fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.session.begin_sign_out() else {
            return;
        };
        self.auth_error = None;
        let client = self.client.clone();
        let credentials = self.credentials.clone();
        let work =
            cx.background_spawn(async move { sign_out(client.as_ref(), credentials.as_ref()) });
        cx.spawn(async move |runtime, cx| {
            let result = work.await;
            match &result {
                Ok(report) => {
                    if let Some(error) = report.credential_load_error() {
                        tracing::warn!(credential_error = %error, "signed out locally without loading the hosted credential");
                    }
                    if let Some(error) = report.remote_error() {
                        tracing::warn!(hosted_error = %error, "signed out locally but hosted session revocation failed");
                    }
                }
                Err(error) => {
                    tracing::warn!(clear_error = %error.clear_error(), credential_load_error = ?error.credential_load_error(), hosted_error = ?error.remote_error(), "local account sign-out did not commit");
                }
            }
            let _ = runtime.update(cx, |runtime, cx| {
                runtime.session.finish_sign_out(request, result);
                cx.notify();
            });
        }).detach();
        cx.notify();
    }
}

/// The account service of a sandboxed process: unreachable, so no request leaves the process.
pub(crate) struct OfflineAccountClient;

impl AccountClient for OfflineAccountClient {
    fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError> {
        Err(AccountClientError::Transport)
    }

    fn current(&self, _token: &str) -> Result<AuthenticatedAccount, AccountClientError> {
        Err(AccountClientError::Transport)
    }

    fn sign_out(&self, _token: &str) -> Result<(), AccountClientError> {
        Err(AccountClientError::Transport)
    }

    fn refresh(&self, _refresh_token: &SecretString) -> Result<OAuthTokens, AccountClientError> {
        Err(AccountClientError::Transport)
    }

    fn userinfo(&self, _access_token: &SecretString) -> Result<HostedIdentity, AccountClientError> {
        Err(AccountClientError::Transport)
    }

    fn revoke(
        &self,
        _token: &SecretString,
        _kind: OAuthTokenKind,
    ) -> Result<(), AccountClientError> {
        Err(AccountClientError::Transport)
    }
}

/// Why the last sign-in or session restore did not succeed. Presentation decides the copy.
///
/// Browser launch failures and hosted-service failures arrive as [`AccountClientError`] from
/// the hosted adapter; keychain failures as [`CredentialStoreError`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountAuthError {
    /// The hosted account service or the browser sign-in failed, was cancelled in the browser,
    /// or timed out.
    Hosted(AccountClientError),
    /// The platform credential store could not be read or written.
    Credentials(CredentialStoreError),
    /// The sign-in was cancelled before its credential was stored.
    Cancelled,
}

impl From<AccountClientError> for AccountAuthError {
    fn from(error: AccountClientError) -> Self {
        Self::Hosted(error)
    }
}

impl From<CredentialStoreError> for AccountAuthError {
    fn from(error: CredentialStoreError) -> Self {
        Self::Credentials(error)
    }
}

#[cfg(test)]
#[path = "account_session_tests.rs"]
mod tests;
