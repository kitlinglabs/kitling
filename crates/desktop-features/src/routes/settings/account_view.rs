//! The Account settings page as its own GPUI view.

use crate::routes::settings::settings_route::SettingsRoute;
use crate::routes::settings::settings_view::settings_group;
use desktop_app::account::{
    AccountClientError, AccountSessionState, BrowserAuthMode, CredentialStoreError,
    service::SignOutError,
};
use desktop_app::account_session::{AccountAuthError, AccountRuntime, SignInStep};
use desktop_ui::primitives::button::{ButtonRole, button as app_button};
use desktop_ui::primitives::setting_row::SettingRow;
use gpui::{
    Context, Entity, IntoElement, Role, SharedString, Subscription, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, IconName, alert::Alert, h_flex, v_flex};

/// Copy for the signed-out account row. Signing in is optional for now, so it is a quiet
/// neutral button; only an expired session, which the user had chosen, asks for it as the
/// primary action. Either way the local Library is unaffected. The browser sign-in offers
/// account creation, so the row has no separate Create account button.
#[derive(Debug, Eq, PartialEq)]
struct GuestAccountCopy {
    title: &'static str,
    detail: &'static str,
    sign_in_label: &'static str,
    sign_in_role: ButtonRole,
}

const fn guest_account_copy(session_expired: bool) -> GuestAccountCopy {
    if session_expired {
        GuestAccountCopy {
            title: "Session expired",
            detail: "Your Library is unchanged. Sign in again to reconnect your account.",
            sign_in_label: "Sign in again",
            sign_in_role: ButtonRole::Primary,
        }
    } else {
        GuestAccountCopy {
            title: "Kitling account",
            detail: "Optional. Kitling works fully without one, and your Library stays on this Mac. Later, an account will keep your Library in sync across your Macs.",
            sign_in_label: "Sign in",
            sign_in_role: ButtonRole::Neutral,
        }
    }
}

/// Customer copy for a sign-in or session restore that did not succeed.
fn account_auth_error_message(error: &AccountAuthError) -> SharedString {
    match error {
        AccountAuthError::Hosted(error) => match error {
            AccountClientError::Transport => "The account service could not be reached.",
            AccountClientError::Unauthorized => "Your hosted session has expired.",
            AccountClientError::AuthCanceled => "Sign-in was cancelled.",
            AccountClientError::AuthTimedOut => "Sign-in timed out. Try again.",
            AccountClientError::AuthFailed => "Sign-in didn't finish. Try again.",
            AccountClientError::BrowserUnavailable => {
                "The browser could not be opened for account authentication."
            }
            AccountClientError::InvalidResponse => {
                "The account service returned an invalid response."
            }
            AccountClientError::ServiceUnavailable => {
                "The account service is temporarily unavailable."
            }
            AccountClientError::InsecureServiceUrl => {
                "The account service URL is not a secure HTTPS address."
            }
        },
        AccountAuthError::Credentials(error) => match error {
            CredentialStoreError::Canceled => "Credential-store access was cancelled.",
            CredentialStoreError::AccessDenied => {
                "Kitling was denied access to the stored account credential."
            }
            CredentialStoreError::Locked => "Unlock the credential store to continue.",
            CredentialStoreError::Unavailable => "The platform credential store is unavailable.",
            CredentialStoreError::Invalid => "The stored account credential is invalid.",
        },
        AccountAuthError::Cancelled => "Sign-in was cancelled.",
    }
    .into()
}

/// The account status while a browser sign-in is in flight, in place of "Checking account".
const SIGNING_IN: &str = "Signing in";
/// The one line shown while a browser sign-in is in flight.
const FINISH_IN_BROWSER: &str = "Finish signing in in your browser.";
/// The title shown while the launch restore waits on a Keychain dialog.
const WAITING_FOR_KEYCHAIN: &str = "Waiting for Keychain…";
const KEYCHAIN_DETAIL: &str =
    "Answer the macOS dialog, or continue without your account. Your Library is unaffected.";

#[derive(Debug, Eq, PartialEq)]
struct AccountProfileIdentity {
    title: String,
    subtitle: Option<String>,
}

fn account_profile_identity(state: &AccountSessionState) -> Option<AccountProfileIdentity> {
    match state {
        AccountSessionState::SignedIn(snapshot)
        | AccountSessionState::SigningOut(snapshot)
        | AccountSessionState::SignOutFailed {
            account: snapshot, ..
        } => Some(AccountProfileIdentity {
            title: snapshot.display_name.clone(),
            subtitle: Some(snapshot.email.clone()),
        }),
        AccountSessionState::AnonymousGuest(_)
        | AccountSessionState::LocalOnlyGuest
        | AccountSessionState::Loading => None,
    }
}

/// The signed-in row's description, naming who is signed in: the email, which is unique, else
/// the display name, else no one when the service sent neither.
fn signed_in_detail(identity: Option<AccountProfileIdentity>) -> String {
    let who = identity.and_then(|identity| {
        identity
            .subtitle
            .filter(|email| !email.is_empty())
            .or_else(|| Some(identity.title).filter(|name| !name.is_empty()))
    });
    who.map_or_else(
        || "Signed in. Your Library stays on this Mac.".to_owned(),
        |who| format!("Signed in as {who}. Your Library stays on this Mac."),
    )
}

/// Account page: the Kitling account and its sign-in state. It observes the account runtime and
/// Settings preferences directly, so account changes re-render only this page.
pub(crate) struct AccountView {
    settings_route: Entity<SettingsRoute>,
    account_runtime: Entity<AccountRuntime>,
    _subscriptions: Vec<Subscription>,
}

impl AccountView {
    pub(crate) fn new(settings_route: Entity<SettingsRoute>, cx: &mut Context<Self>) -> Self {
        let account_runtime = settings_route.read(cx).account_runtime();
        let subscriptions = vec![
            cx.observe(&settings_route, |_, _, cx| cx.notify()),
            cx.observe(&account_runtime, |_, _, cx| cx.notify()),
        ];
        Self {
            settings_route,
            account_runtime,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for AccountView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_account_settings(cx)
    }
}

impl AccountView {
    fn render_account_settings(&self, cx: &Context<Self>) -> impl IntoElement {
        let account_state = self.settings_route.read(cx).account_state(cx);
        let state_content = match &account_state {
            AccountSessionState::SignedIn(_) => {
                Self::render_signed_in_account(&account_state, cx).into_any_element()
            }
            AccountSessionState::SigningOut(_) => {
                Self::render_signing_out_account().into_any_element()
            }
            AccountSessionState::SignOutFailed { error, .. } => {
                Self::render_sign_out_failed(error, cx).into_any_element()
            }
            AccountSessionState::AnonymousGuest(_) | AccountSessionState::LocalOnlyGuest => {
                self.render_guest_account(cx).into_any_element()
            }
            AccountSessionState::Loading => self.render_account_loading(cx),
        };
        // One box under the page's own "Account" heading, so it needs no section heading.
        settings_group("settings-section-account")
            .accessibility_label("Account")
            .child(state_content)
    }

    fn begin_browser_auth(&self, mode: BrowserAuthMode, cx: &mut Context<Self>) {
        self.account_runtime
            .update(cx, |runtime, cx| runtime.begin_browser_auth(mode, cx));
        cx.notify();
    }

    /// Abandons the in-progress browser sign-in and returns the page to its previous state.
    fn cancel_browser_auth(&self, cx: &mut Context<Self>) {
        self.account_runtime
            .update(cx, AccountRuntime::cancel_browser_auth);
        cx.notify();
    }

    fn sign_out(&self, cx: &mut Context<Self>) {
        self.account_runtime.update(cx, AccountRuntime::sign_out);
    }

    fn dismiss_auth_error(&self, cx: &mut Context<Self>) {
        self.settings_route
            .update(cx, |settings, cx| settings.clear_auth_error(cx));
    }

    fn render_signed_in_account(state: &AccountSessionState, cx: &Context<Self>) -> SettingRow {
        SettingRow::new("account-signed-in", "Kitling account")
            .description(signed_in_detail(account_profile_identity(state)))
            .field(
                app_button("account-sign-out", ButtonRole::Neutral)
                    .label("Sign out")
                    .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
            )
    }

    /// The expired-session notice only applies while signed out; a later sign-in clears it.
    fn guest_copy(&self, cx: &gpui::App) -> GuestAccountCopy {
        let runtime = self.account_runtime.read(cx);
        guest_account_copy(
            runtime.session_expired()
                && matches!(runtime.state(), AccountSessionState::LocalOnlyGuest),
        )
    }

    fn render_guest_account(&self, cx: &Context<Self>) -> impl IntoElement {
        let auth_error = self
            .settings_route
            .read(cx)
            .auth_error(cx)
            .map(|error| account_auth_error_message(&error));
        let copy = self.guest_copy(cx);
        v_flex()
            .gap_4()
            .when_some(auth_error, |this, error| {
                this.child(
                    Alert::error("account-auth-error", error)
                        .icon(IconName::TriangleAlert)
                        .banner()
                        .on_close(cx.listener(|this, _, _, cx| this.dismiss_auth_error(cx))),
                )
            })
            .child(
                SettingRow::new("account-guest", copy.title)
                    .description(
                        div()
                            .id("account-guest-status")
                            .role(Role::Status)
                            .aria_label(format!("{}. {}", copy.title, copy.detail))
                            .child(copy.detail),
                    )
                    .field(
                        app_button("account-sign-in", copy.sign_in_role)
                            .label(copy.sign_in_label)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.begin_browser_auth(BrowserAuthMode::SignIn, cx);
                            })),
                    ),
            )
    }

    fn render_signing_out_account() -> SettingRow {
        SettingRow::new("account-signing-out", "Signing out")
            .description("Removing the account credential from this Mac.")
    }

    fn render_sign_out_failed(error: &SignOutError, cx: &Context<Self>) -> SettingRow {
        SettingRow::new("account-sign-out-failed", "Sign-out incomplete")
            .description(
                div()
                    .id("account-sign-out-error")
                    .role(Role::Alert)
                    .text_color(cx.theme().danger)
                    .child(error.to_string()),
            )
            .field(
                app_button("account-retry-sign-out", ButtonRole::Neutral)
                    .label("Sign out again")
                    .on_click(cx.listener(|this, _, _, cx| this.sign_out(cx))),
            )
    }

    /// Opens the sign-in page again, for when the browser did not open the first time.
    fn open_browser_again(&self, cx: &mut Context<Self>) {
        self.account_runtime
            .update(cx, AccountRuntime::open_browser_again);
    }

    /// A launch restore waiting on the Keychain longer than a moment: macOS is asking, possibly
    /// behind another window. The person can answer it, or go on without the account.
    fn render_waiting_for_keychain(cx: &Context<Self>) -> gpui::AnyElement {
        SettingRow::new("account-waiting-for-keychain", WAITING_FOR_KEYCHAIN)
            .description(
                div()
                    .id("account-keychain-status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(format!("{WAITING_FOR_KEYCHAIN} {KEYCHAIN_DETAIL}"))
                    .child(KEYCHAIN_DETAIL),
            )
            .field(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        app_button("account-keychain-try-again", ButtonRole::Neutral)
                            .label("Try again")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.account_runtime
                                    .update(cx, AccountRuntime::retry_restore);
                            })),
                    )
                    .child(
                        app_button("account-continue-without", ButtonRole::Primary)
                            .label("Continue without account")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.account_runtime
                                    .update(cx, AccountRuntime::continue_without_account);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// Checking a restored session is quiet copy; a browser sign-in says to finish in the
    /// browser and can be cancelled or reopened, since the tab may have been closed or landed in
    /// another profile. Reopening is the primary action only when the browser did not open.
    fn render_account_loading(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let Some(step) = self.account_runtime.read(cx).sign_in_step().cloned() else {
            if self.account_runtime.read(cx).waiting_for_keychain() {
                return Self::render_waiting_for_keychain(cx);
            }
            return SettingRow::new("account-checking", "Checking your account").into_any_element();
        };
        let (offer_reopen, reopen_role) = match step {
            SignInStep::WaitingForBrowser {
                browser_opened: false,
                ..
            } => (true, ButtonRole::Primary),
            SignInStep::WaitingForBrowser { .. } => (true, ButtonRole::Neutral),
            _ => (false, ButtonRole::Neutral),
        };
        SettingRow::new("account-signing-in", SIGNING_IN)
            .description(
                div()
                    .id("account-browser-sign-in")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(FINISH_IN_BROWSER)
                    .child(FINISH_IN_BROWSER),
            )
            .field(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(offer_reopen, |this| {
                        this.child(
                            app_button("account-open-browser", reopen_role)
                                .label("Open browser again")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.open_browser_again(cx)),
                                ),
                        )
                    })
                    .child(
                        app_button("account-cancel-sign-in", ButtonRole::Neutral)
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_browser_auth(cx))),
                    ),
            )
            .into_any_element()
    }
}

/// Whether the sidebar's Settings item carries a dot, so these surface before Settings is
/// opened: an expired session, a sign-out that did not commit, or an account request that
/// failed (its notice not yet dismissed).
pub(crate) const fn account_needs_attention(
    state: &AccountSessionState,
    session_expired: bool,
    request_failed: bool,
) -> bool {
    session_expired || request_failed || matches!(state, AccountSessionState::SignOutFailed { .. })
}

#[cfg(test)]
#[path = "account_view_tests.rs"]
mod tests;
