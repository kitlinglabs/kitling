//! The hosted browser sign-in end to end through the account runtime, against the loopback
//! stand-in for the service.

use std::sync::Arc;

use gpui::{AppContext as _, Entity};

use super::HostedBrowserSignIn;
use desktop_app::account::fakes::{FakeCredentials, account};
use desktop_app::account::{
    AccountClientError, AccountSessionState, BrowserAuthMode, Credential, CredentialStore as _,
};
use desktop_app::account_session::{AccountAuthError, AccountRuntime};

/// A runtime over the loopback stand-in for the service, whose "browser" returns to the
/// app with `callback` (its `STATE` replaced by the authorize request's state).
fn hosted_runtime(
    cx: &mut gpui::TestAppContext,
    stub: &super::stub_service::StubService,
    credentials: &Arc<FakeCredentials>,
    callback: String,
) -> (Entity<AccountRuntime>, Arc<std::sync::Mutex<Vec<String>>>) {
    use super::stub_service::return_to_app;
    let hosted = Arc::new(stub.client());
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorder = Arc::clone(&opened);
    let runtime = cx.new(|_| {
        AccountRuntime::new(
            hosted.clone(),
            Arc::new(HostedBrowserSignIn(hosted.clone())),
            credentials.clone(),
            Arc::new(move |url: &str| {
                recorder
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(url.to_owned());
                drop(return_to_app(url, &callback));
                Ok(())
            }),
        )
    });
    (runtime, opened)
}

/// Runs the executor until `done` holds or a generous bound passes; the loopback wait and
/// the stub service run on their own threads.
fn run_until(
    cx: &mut gpui::TestAppContext,
    mut done: impl FnMut(&mut gpui::TestAppContext) -> bool,
) {
    cx.executor().allow_parking();
    let started = std::time::Instant::now();
    while !done(cx) && started.elapsed() < std::time::Duration::from_secs(30) {
        cx.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    cx.run_until_parked();
}

/// The production sign-in end to end against a loopback stand-in for the service: it opens
/// the authorize page, the browser returns a code to the loopback listener, the code is
/// exchanged, `userinfo` names the account, and the tokens are stored.
#[gpui::test]
fn oauth_sign_in_stores_the_tokens(cx: &mut gpui::TestAppContext) {
    use super::stub_service::{StubService, query_value, tokens, userinfo};
    let stub = StubService::start(|_| {
        vec![
            (200, tokens("access-1", "refresh-1")),
            (200, userinfo(false)),
        ]
    })
    .unwrap_or_else(|error| panic!("stub service: {error}"));
    let credentials = Arc::new(FakeCredentials::default());
    let callback = format!("code=code-1&state=STATE&iss={}", stub.issuer());
    let (runtime, opened) = hosted_runtime(cx, &stub, &credentials, callback);
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth(BrowserAuthMode::SignUp, cx);
    });
    run_until(cx, |_| credentials.saves() > 0);

    let Some(Credential::OAuth(stored)) = credentials.credential() else {
        panic!("no OAuth tokens were stored: {:?}", credentials.load());
    };
    assert_eq!(stored.access_token.expose_secret(), "access-1");
    assert_eq!(stored.refresh_token.expose_secret(), "refresh-1");
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.state(),
            AccountSessionState::SignedIn(account("access-1", false).snapshot)
        );
        assert_eq!(runtime.sign_in_step(), None);
        assert!(runtime.auth_error().is_none());
    });
    let opened = opened
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    assert_eq!(opened.len(), 1);
    assert_eq!(query_value(&opened[0], "prompt").as_deref(), Some("create"));
    let seen = stub.seen();
    assert_eq!(
        seen.last()
            .and_then(|request| request.authorization.clone()),
        Some("Bearer access-1".to_owned())
    );
}

#[gpui::test]
fn a_sign_in_cancelled_in_the_browser_stores_nothing(cx: &mut gpui::TestAppContext) {
    use super::stub_service::StubService;
    let stub =
        StubService::start(|_| Vec::new()).unwrap_or_else(|error| panic!("stub service: {error}"));
    let credentials = Arc::new(FakeCredentials::default());
    let callback = "error=access_denied&state=STATE".to_owned();
    let (runtime, _) = hosted_runtime(cx, &stub, &credentials, callback);
    runtime.update(cx, |runtime, cx| {
        runtime.begin_browser_auth(BrowserAuthMode::SignIn, cx);
    });
    run_until(cx, |cx| {
        runtime.read_with(cx, |runtime, _| runtime.sign_in_step().is_none())
    });
    runtime.read_with(cx, |runtime, _| {
        assert_eq!(
            runtime.auth_error(),
            Some(&AccountAuthError::Hosted(AccountClientError::AuthCanceled))
        );
        assert_eq!(runtime.state(), AccountSessionState::LocalOnlyGuest);
    });
    assert_eq!(credentials.saves(), 0);
    assert!(stub.seen().is_empty());
}
