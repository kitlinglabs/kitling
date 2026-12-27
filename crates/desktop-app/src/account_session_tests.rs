use super::*;
use crate::account::fakes::{FakeClient, FakeCredentials, account, fresh_oauth};
use std::future::{Ready, ready};
use std::sync::atomic::{AtomicBool, Ordering};

fn authenticated() -> AuthenticatedAccount {
    account("credential", false)
}

fn signed_in(
    _: BrowserAuthMode,
    _: BrowserAuthCancel,
    _: async_channel::Sender<SignInStep>,
) -> Ready<Result<AuthenticatedAccount, AccountClientError>> {
    ready(Ok(authenticated()))
}

/// Waits until it is cancelled, as the hosted sign-in does.
struct WaitingSignIn;

impl BrowserSignIn for WaitingSignIn {
    fn sign_in(
        &self,
        _: BrowserAuthMode,
        open_browser: OpenBrowser,
        cancel: BrowserAuthCancel,
        steps: async_channel::Sender<SignInStep>,
    ) -> futures::future::BoxFuture<'static, Result<AuthenticatedAccount, AccountClientError>> {
        Box::pin(async move {
            let authorization_url = "http://kitling.invalid/authorize".to_owned();
            let browser_opened = open_browser(&authorization_url).is_ok();
            let _ = steps
                .send(SignInStep::WaitingForBrowser {
                    browser_opened,
                    authorization_url,
                })
                .await;
            let (wake, woken) = async_channel::bounded::<()>(1);
            cancel.wake_on_cancel(Some(Arc::new(move || {
                let _ = wake.try_send(());
            })));
            if !cancel.is_cancelled() {
                let _ = woken.recv().await;
            }
            cancel.wake_on_cancel(None);
            Err(AccountClientError::AuthCanceled)
        })
    }
}

fn runtime(client: &Arc<FakeClient>, credentials: &Arc<FakeCredentials>) -> AccountRuntime {
    AccountRuntime::new(
        client.clone(),
        Arc::new(WaitingSignIn),
        credentials.clone(),
        Arc::new(|_: &str| Err(AccountClientError::BrowserUnavailable)),
    )
}

#[gpui::test]
fn browser_completion_survives_route_reopen_and_serializes_credentials(
    cx: &mut gpui::TestAppContext,
) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    cx.update(|cx| cx.set_global(ProcessAccount(runtime.clone())));
    // An open Settings route holds the runtime like this second handle does.
    let route = runtime.clone();
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(BrowserAuthMode::SignIn, signed_in, cx);
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
        runtime.restore(cx);
        runtime.sign_out(cx);
        assert!(runtime.session.request_active());
    });
    drop(route);
    drop(runtime);
    let reopened = cx.update(AccountRuntime::shared);
    reopened.update(cx, |runtime, cx| {
        assert_eq!(runtime.state(), AccountSessionState::Loading);
        runtime.restore(cx);
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
    });
    cx.run_until_parked();
    reopened.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
        assert!(!runtime.session.request_active());
    });
    assert_eq!(credentials.load(), Ok(Some("credential".to_owned())));
    assert_eq!(credentials.saves(), 1);
    assert_eq!(client.restores.load(Ordering::SeqCst), 0);
    reopened.update(cx, AccountRuntime::sign_out);
    reopened.update(cx, |runtime, cx| {
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
    });
    cx.run_until_parked();
    assert_eq!(credentials.load(), Ok(None));
    reopened.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
    });
}

#[gpui::test]
fn cancelled_sign_in_restores_admission_and_discards_the_late_result(
    cx: &mut gpui::TestAppContext,
) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(BrowserAuthMode::SignIn, signed_in, cx);
        assert!(runtime.session.request_active());
        assert!(runtime.cancel_browser_auth(cx));
        assert!(!runtime.session.request_active());
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(!runtime.cancel_browser_auth(cx));
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(!runtime.session.request_active());
    });
    assert_eq!(credentials.saves(), 0);

    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(BrowserAuthMode::SignIn, signed_in, cx);
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
    });
}

#[gpui::test]
fn restore_runs_once_and_blocks_browser_credential_mutation(cx: &mut gpui::TestAppContext) {
    // The restore rotates the stored token, so each restore that ran saves once.
    let client = Arc::new(FakeClient {
        current: Ok(account("rotated-credential", false)),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    assert_eq!(credentials.save("credential"), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, |runtime, cx| {
        runtime.restore(cx);
        runtime.restore(cx);
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
    });
    cx.run_until_parked();
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    assert_eq!(credentials.saves(), 2);
    assert_eq!(
        credentials.load(),
        Ok(Some("rotated-credential".to_owned()))
    );
}

#[gpui::test]
fn launch_without_a_stored_credential_stays_local_and_creates_no_guest(
    cx: &mut gpui::TestAppContext,
) {
    let client = Arc::new(FakeClient {
        anonymous: Ok(account("anonymous-credential", true)),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(runtime.auth_error().is_none());
        assert!(!runtime.session_expired());
    });
    assert_eq!(client.restores.load(Ordering::SeqCst), 0);
    assert_eq!(credentials.saves(), 0);
}

#[gpui::test]
fn a_restore_the_service_could_not_answer_runs_again(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient {
        userinfo: std::sync::Mutex::new([Err(AccountClientError::Transport)].into()),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    let stored = Credential::OAuth(fresh_oauth("access", "refresh")).to_stored();
    assert_eq!(credentials.save(&stored), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
    });

    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
    });
}

/// The Keychain answers only when the test sends the answer, like an unanswered macOS dialog.
fn restore_waiting_on_keychain(
    runtime: &Entity<AccountRuntime>,
    cx: &mut gpui::TestAppContext,
) -> async_channel::Sender<Result<Option<Credential>, CredentialStoreError>> {
    let (answer, answered) = async_channel::bounded(1);
    runtime.update(cx, |runtime, cx| {
        runtime.restore_using(async move { answered.recv().await.unwrap_or(Ok(None)) }, cx);
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::Loading);
        assert!(!runtime.waiting_for_keychain(), "a quick read is quiet");
    });
    cx.executor().advance_clock(KEYCHAIN_WAIT);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert!(runtime.waiting_for_keychain());
    });
    answer
}

#[gpui::test]
fn a_slow_keychain_read_can_be_left_for_a_local_session(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    let answer = restore_waiting_on_keychain(&runtime, cx);

    runtime.update(cx, AccountRuntime::continue_without_account);
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(!runtime.waiting_for_keychain());
        assert!(runtime.auth_error().is_none());
    });
    // The Keychain answers late: the person already chose to go on without the account.
    let _ = answer.try_send(Ok(Some(authenticated().credential)));
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
    });
}

#[gpui::test]
fn a_slow_keychain_read_can_be_tried_again(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient {
        current: Ok(authenticated()),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    assert_eq!(credentials.save("credential"), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    let _answer = restore_waiting_on_keychain(&runtime, cx);

    runtime.update(cx, AccountRuntime::retry_restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
        assert!(!runtime.waiting_for_keychain());
    });
}

struct UnwritableGuestCredentials;

impl CredentialStore for UnwritableGuestCredentials {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        Ok(Some("guest-credential".to_owned()))
    }

    fn save(&self, _: &str) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Locked)
    }

    fn clear(&self) -> Result<(), CredentialStoreError> {
        Err(CredentialStoreError::Locked)
    }
}

#[gpui::test]
fn a_guest_credential_failure_never_asks_for_attention(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient {
        current: Ok(account("rotated-guest-credential", true)),
        ..FakeClient::default()
    });
    let runtime = cx.new(|_| {
        AccountRuntime::new(
            client.clone(),
            Arc::new(WaitingSignIn),
            Arc::new(UnwritableGuestCredentials),
            Arc::new(|_: &str| Err(AccountClientError::BrowserUnavailable)),
        )
    });
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert!(matches!(
            runtime.state(),
            AccountSessionState::AnonymousGuest(_)
        ));
        assert!(
            runtime.auth_error().is_none(),
            "a guest's unstored token raises no account attention"
        );
    });
}

struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[gpui::test]
fn cancelling_sign_in_raises_the_flag_and_drops_the_pending_authentication(
    cx: &mut gpui::TestAppContext,
) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    let flow_cancel = Arc::new(std::sync::Mutex::new(None::<BrowserAuthCancel>));
    let dropped = Arc::new(AtomicBool::new(false));
    let (seen_cancel, guard) = (Arc::clone(&flow_cancel), DropFlag(Arc::clone(&dropped)));
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(
            BrowserAuthMode::SignIn,
            move |_, cancel: BrowserAuthCancel, _| {
                // Stands in for `BrowserAuthFlow::wait_for_code` waiting for a browser
                // that never returns.
                if let Ok(mut seen) = seen_cancel.lock() {
                    *seen = Some(cancel);
                }
                async move {
                    let _guard = guard;
                    std::future::pending::<Result<AuthenticatedAccount, AccountClientError>>().await
                }
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert!(
        !dropped.load(Ordering::Acquire),
        "the sign-in should still be waiting"
    );
    runtime.update(cx, |runtime, cx| assert!(runtime.cancel_browser_auth(cx)));
    cx.run_until_parked();
    let cancelled = flow_cancel
        .lock()
        .ok()
        .and_then(|seen| seen.as_ref().map(BrowserAuthCancel::is_cancelled));
    assert_eq!(
        cancelled,
        Some(true),
        "the wait never saw the attempt's cancellation flag"
    );
    assert!(
        dropped.load(Ordering::Acquire),
        "cancelling the attempt left its authentication running"
    );
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(runtime.auth_error().is_none());
        assert!(!runtime.session.request_active());
    });
    assert_eq!(credentials.saves(), 0);
}

#[gpui::test]
fn a_failed_sign_in_keeps_the_identity_it_started_from(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient {
        current: Ok(account("credential", true)),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    assert_eq!(credentials.save("credential"), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    let guest = AccountSessionState::AnonymousGuest(account("credential", true).snapshot);
    runtime.read_with(cx, |runtime, _| assert_eq!(runtime.state(), guest));
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(
            BrowserAuthMode::SignIn,
            |_, _, _| {
                ready(Err::<AuthenticatedAccount, _>(
                    AccountClientError::Transport,
                ))
            },
            cx,
        );
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            guest,
            "the failed sign-in lost the identity"
        );
        assert_eq!(
            runtime.auth_error(),
            Some(&AccountAuthError::Hosted(AccountClientError::Transport))
        );
    });
    assert_eq!(credentials.load(), Ok(Some("credential".to_owned())));
}

#[gpui::test]
fn cancelled_in_browser_timed_out_and_failed_sign_ins_say_which(cx: &mut gpui::TestAppContext) {
    for error in [
        AccountClientError::AuthCanceled,
        AccountClientError::AuthTimedOut,
        AccountClientError::AuthFailed,
        AccountClientError::BrowserUnavailable,
    ] {
        let client = Arc::new(FakeClient::default());
        let credentials = Arc::new(FakeCredentials::default());
        let runtime = cx.new(|_| runtime(&client, &credentials));
        let answer = error.clone();
        runtime.update(cx, |runtime, cx| {
            runtime.begin_browser_auth_using(
                BrowserAuthMode::SignIn,
                move |_, _, _| ready(Err::<AuthenticatedAccount, _>(answer)),
                cx,
            );
        });
        cx.run_until_parked();
        runtime.update(cx, |runtime, cx| {
            assert_eq!(runtime.auth_error(), Some(&AccountAuthError::Hosted(error)));
            assert_eq!(runtime.sign_in_step(), None);
            assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
            runtime.clear_auth_error(cx);
            assert!(runtime.auth_error().is_none());
        });
        assert_eq!(credentials.saves(), 0);
    }
}

fn waiting(browser_opened: bool) -> SignInStep {
    SignInStep::WaitingForBrowser {
        browser_opened,
        authorization_url: "https://kitling.test/api/auth/oauth2/authorize?state=s".to_owned(),
    }
}

#[gpui::test]
fn the_attempt_moves_forward_only_and_ends_with_the_sign_in(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let runtime = cx.new(|_| runtime(&client, &credentials));
    let (release, released) = async_channel::bounded::<()>(1);
    runtime.update(cx, |runtime, cx| {
        assert_eq!(runtime.sign_in_step(), None);
        runtime.begin_browser_auth_using(
            BrowserAuthMode::SignIn,
            move |_, _, steps| async move {
                let _ = steps.send(SignInStep::Exchanging).await;
                let _ = steps.send(waiting(true)).await;
                let _ = released.recv().await;
                let _ = steps.send(SignInStep::Exchanging).await;
                let _ = steps.send(SignInStep::OpeningBrowser).await;
                let _ = released.recv().await;
                Ok(authenticated())
            },
            cx,
        );
        assert_eq!(runtime.sign_in_step(), Some(&SignInStep::OpeningBrowser));
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.sign_in_step(),
            Some(&waiting(true)),
            "Exchanging before the browser returned was skipped"
        );
    });
    let _ = release.try_send(());
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.sign_in_step(), Some(&SignInStep::Exchanging));
    });
    let _ = release.try_send(());
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.sign_in_step(), None);
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
    });
}

#[gpui::test]
fn the_browser_can_be_opened_again_after_it_failed_to_open(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient::default());
    let credentials = Arc::new(FakeCredentials::default());
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&opened);
    let runtime = cx.new(|_| {
        AccountRuntime::new(
            client.clone(),
            Arc::new(WaitingSignIn),
            credentials.clone(),
            Arc::new(move |url: &str| {
                recorder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(url.to_owned());
                Ok(())
            }),
        )
    });
    runtime.update(cx, |runtime, cx| {
        runtime.show_sign_in_step_for_test(waiting(false), cx);
        runtime.open_browser_again(cx);
        assert_eq!(runtime.sign_in_step(), Some(&waiting(true)));
    });
    let SignInStep::WaitingForBrowser {
        authorization_url, ..
    } = waiting(true)
    else {
        unreachable!("waiting() is WaitingForBrowser");
    };
    assert_eq!(
        *opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        vec![authorization_url]
    );
}

#[gpui::test]
fn expired_stored_session_restores_signed_out_and_keeps_the_credential(
    cx: &mut gpui::TestAppContext,
) {
    let client = Arc::new(FakeClient {
        current: Err(AccountClientError::Unauthorized),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    assert_eq!(credentials.save("expired-credential"), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(runtime.session_expired());
        assert!(runtime.auth_error().is_none());
    });
    assert_eq!(
        credentials.load(),
        Ok(Some("expired-credential".to_owned())),
        "no anonymous guest replaced the rejected identity"
    );
    assert_eq!(credentials.saves(), 1);

    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth_using(BrowserAuthMode::SignIn, signed_in, cx);
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(authenticated().snapshot)
        );
        assert!(!runtime.session_expired());
    });
}

#[gpui::test]
fn an_oauth_refresh_that_is_refused_restores_as_expired(cx: &mut gpui::TestAppContext) {
    let client = Arc::new(FakeClient {
        refresh: Err(AccountClientError::Unauthorized),
        ..FakeClient::default()
    });
    let credentials = Arc::new(FakeCredentials::default());
    let stored = Credential::OAuth(crate::account::fakes::oauth("access-1", "refresh-1", 0));
    assert_eq!(credentials.save(&stored.to_stored()), Ok(()));
    let runtime = cx.new(|_| runtime(&client, &credentials));
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
        assert!(runtime.session_expired());
    });
    assert_eq!(credentials.credential(), Some(stored));
}

#[gpui::test]
fn a_sandboxed_process_signs_in_nowhere_and_opens_no_browser(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| crate::host::Host::inert().install(cx));
    let runtime = cx.update(AccountRuntime::shared);
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
    });
    cx.run_until_parked();
    runtime.read_with(cx, |runtime, _| {
        // Ended at once: no authorize page was opened and nothing waits for one.
        assert_eq!(runtime.sign_in_step(), None);
        assert_eq!(
            runtime.auth_error(),
            Some(&AccountAuthError::Hosted(
                AccountClientError::BrowserUnavailable
            ))
        );
    });

    // A restore would create a hosted guest session; offline, nothing is created or stored.
    runtime.update(cx, AccountRuntime::restore);
    cx.run_until_parked();
    let stored = cx.update(|cx| crate::host::Host::get(cx).account_credentials.load());
    assert_eq!(stored, Ok(None));
}
