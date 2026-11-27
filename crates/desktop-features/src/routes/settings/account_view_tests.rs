use super::*;
use desktop_app::account::fakes::account;

#[test]
fn account_needs_attention_flags_what_the_user_must_act_on() {
    let signed_in = AccountSessionState::SignedIn(account("signed-in-token", false).snapshot);
    assert!(!account_needs_attention(&signed_in, false, false));
    assert!(!account_needs_attention(
        &AccountSessionState::LocalOnlyGuest,
        false,
        false
    ));
    assert!(account_needs_attention(
        &AccountSessionState::LocalOnlyGuest,
        true,
        false
    ));
    assert!(account_needs_attention(
        &AccountSessionState::LocalOnlyGuest,
        false,
        true
    ));
}

#[test]
fn only_a_signed_in_account_has_an_identity() {
    assert_eq!(
        account_profile_identity(&AccountSessionState::LocalOnlyGuest),
        None
    );
    assert_eq!(
        account_profile_identity(&AccountSessionState::AnonymousGuest(
            account("anonymous-token", true).snapshot,
        )),
        None
    );

    assert_eq!(
        account_profile_identity(&AccountSessionState::SignedIn(
            account("signed-in-token", false).snapshot,
        )),
        Some(AccountProfileIdentity {
            title: "Person Example".to_owned(),
            subtitle: Some("person@example.com".to_owned()),
        })
    );
    assert_eq!(
        account_profile_identity(&AccountSessionState::Loading),
        None
    );
}

#[test]
fn signed_in_row_names_the_account_by_email_then_name() {
    let identity = |title: &str, subtitle: Option<&str>| {
        Some(AccountProfileIdentity {
            title: title.to_owned(),
            subtitle: subtitle.map(ToOwned::to_owned),
        })
    };
    assert_eq!(
        signed_in_detail(identity("Person Example", Some("person@example.com"))),
        "Signed in as person@example.com. Your Library stays on this Mac."
    );
    assert_eq!(
        signed_in_detail(identity("Person Example", Some(""))),
        "Signed in as Person Example. Your Library stays on this Mac."
    );
    assert_eq!(
        signed_in_detail(identity("", None)),
        "Signed in. Your Library stays on this Mac."
    );
}

#[test]
fn expired_session_copy_asks_to_sign_in_again_without_alarm() {
    let expired = guest_account_copy(true);
    assert_eq!(expired.title, "Session expired");
    assert_eq!(expired.sign_in_label, "Sign in again");
    assert_eq!(expired.sign_in_role, ButtonRole::Primary);
    assert!(!expired.detail.to_lowercase().contains("error"));
    let guest = guest_account_copy(false);
    assert_eq!(guest.title, "Kitling account");
    assert_eq!(
        guest.detail,
        "Optional. Kitling works fully without one, and your Library stays on this Mac. Later, an account will keep your Library in sync across your Macs."
    );
    assert_eq!(
        guest.sign_in_role,
        ButtonRole::Neutral,
        "signing in is optional, so it is not the page's primary action"
    );
}

#[gpui::test]
fn account_view_shows_the_expired_session_state_while_signed_out(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|_, cx| {
        let runtime = AccountRuntime::shared(cx);
        let settings = cx.new(|cx| SettingsRoute::new(runtime, cx));
        AccountView::new(settings, cx)
    });
    let runtime = view.read_with(cx, |view, _| view.account_runtime.clone());
    let sign_in_label = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, "account-sign-in")
                .label()
                .map(ToOwned::to_owned)
        })
    };
    view.read_with(cx, |view, cx| {
        assert_eq!(view.guest_copy(cx), guest_account_copy(false));
    });
    assert_eq!(
        sign_in_label(cx).as_deref(),
        Some(guest_account_copy(false).sign_in_label)
    );
    runtime.update(cx, AccountRuntime::mark_session_expired_for_test);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            runtime.read(cx).state(),
            AccountSessionState::LocalOnlyGuest
        );
        assert_eq!(view.guest_copy(cx), guest_account_copy(true));
    });
    assert_eq!(
        sign_in_label(cx).as_deref(),
        Some(guest_account_copy(true).sign_in_label),
        "the rendered page shows the expired state"
    );
}

#[test]
fn cancelled_timed_out_and_unfinished_sign_ins_each_say_what_happened() {
    let message = |error| account_auth_error_message(&AccountAuthError::Hosted(error)).to_string();
    assert_eq!(
        message(AccountClientError::AuthCanceled),
        "Sign-in was cancelled."
    );
    assert_eq!(
        message(AccountClientError::AuthTimedOut),
        "Sign-in timed out. Try again."
    );
    assert_eq!(
        message(AccountClientError::AuthFailed),
        "Sign-in didn't finish. Try again."
    );
    assert_eq!(
        message(AccountClientError::Transport),
        "The account service could not be reached."
    );
}

/// Renders the Account page with a sign-in at `step`, returning the rendered labels of the
/// status line, Cancel, and Open browser again (`None` when absent).
fn render_sign_in_step(cx: &mut gpui::TestAppContext, step: SignInStep) -> [Option<String>; 3] {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|_, cx| {
        let runtime = AccountRuntime::shared(cx);
        let settings = cx.new(|cx| SettingsRoute::new(runtime, cx));
        AccountView::new(settings, cx)
    });
    let runtime = view.read_with(cx, |view, _| view.account_runtime.clone());
    runtime.update(cx, |runtime, cx| {
        runtime.show_sign_in_step_for_test(step, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        [
            "account-browser-sign-in",
            "account-cancel-sign-in",
            "account-open-browser",
        ]
        .map(|id| {
            gpui_base::test_support::find(window, &[], &id.into())
                .and_then(|node| node.label().map(ToOwned::to_owned))
        })
    })
}

#[gpui::test]
fn waiting_for_the_browser_can_reopen_it(cx: &mut gpui::TestAppContext) {
    let [status, cancel, reopen] = render_sign_in_step(
        cx,
        SignInStep::WaitingForBrowser {
            browser_opened: true,
            authorization_url: "https://kitling.test/api/auth/oauth2/authorize".to_owned(),
        },
    );
    assert_eq!(
        status.as_deref(),
        Some("Finish signing in in your browser.")
    );
    assert_eq!(cancel.as_deref(), Some("Cancel"));
    assert_eq!(
        reopen.as_deref(),
        Some("Open browser again"),
        "a closed or broken tab must not strand the sign-in"
    );
}

#[gpui::test]
fn a_browser_that_did_not_open_can_be_opened_again(cx: &mut gpui::TestAppContext) {
    let [status, cancel, reopen] = render_sign_in_step(
        cx,
        SignInStep::WaitingForBrowser {
            browser_opened: false,
            authorization_url: "https://kitling.test/api/auth/oauth2/authorize".to_owned(),
        },
    );
    assert_eq!(
        status.as_deref(),
        Some("Finish signing in in your browser.")
    );
    assert_eq!(cancel.as_deref(), Some("Cancel"));
    assert_eq!(reopen.as_deref(), Some("Open browser again"));
}

/// A launch restore stuck on an unanswered Keychain dialog says so and offers both ways out;
/// Continue without account leaves the page on the local account.
#[gpui::test]
fn a_keychain_wait_offers_to_continue_without_account(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_component::init);
    let (view, cx) = cx.add_window_view(|_, cx| {
        let runtime = AccountRuntime::shared(cx);
        let settings = cx.new(|cx| SettingsRoute::new(runtime, cx));
        AccountView::new(settings, cx)
    });
    let runtime = view.read_with(cx, |view, _| view.account_runtime.clone());
    runtime.update(cx, AccountRuntime::show_waiting_for_keychain_for_test);
    cx.run_until_parked();
    let labels = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        [
            "account-keychain-status",
            "account-keychain-try-again",
            "account-continue-without",
        ]
        .map(|id| {
            gpui_base::test_support::find(window, &[], &id.into())
                .and_then(|node| node.label().map(ToOwned::to_owned))
        })
    });
    assert_eq!(
        labels,
        [
            Some(format!("{WAITING_FOR_KEYCHAIN} {KEYCHAIN_DETAIL}")),
            Some("Try again".to_owned()),
            Some("Continue without account".to_owned()),
        ]
    );
    runtime.update(cx, AccountRuntime::continue_without_account);
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(runtime.auth_error().is_none());
    });
}
