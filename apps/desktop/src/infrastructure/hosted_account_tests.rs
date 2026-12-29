use super::stub_service::{StubService, oauth_error, query_value, return_to_app, tokens, userinfo};
use super::*;

const TEST_WAIT: Duration = Duration::from_secs(30);

const SHORT_DEADLINE: Duration = Duration::from_millis(250);

fn not_cancelled() -> BrowserAuthCancel {
    BrowserAuthCancel::default()
}

fn pairs(url: &str) -> Vec<(String, String)> {
    Url::parse(url).map_or_default(|url| url.query_pairs().into_owned().collect())
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn wait_with_browser(
    flow: BrowserAuthFlow,
    query: &str,
) -> (Result<AuthorizationGrant, AccountClientError>, String) {
    let browser = return_to_app(flow.authorization_url(), query);
    let result = futures::executor::block_on(flow.wait_for_code(&not_cancelled()));
    let page = browser
        .join()
        .unwrap_or_else(|_| panic!("browser thread panicked"))
        .unwrap_or_default();
    (result, page)
}

#[test]
fn sign_in_sends_pkce_s256_and_one_redirect_uri_and_reads_userinfo()
-> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| {
        vec![
            (200, tokens("access-1", "refresh-1")),
            (200, userinfo(false)),
        ]
    })?;
    let client = stub.client();
    let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let url = flow.authorization_url().to_owned();
    assert!(url.starts_with(&format!("{}/api/auth/oauth2/authorize?", stub.base)));
    let redirect_uri = query_value(&url, "redirect_uri").unwrap_or_default();
    let redirect = Url::parse(&redirect_uri)?;
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_eq!(redirect.path(), "/callback");
    assert!(redirect.query().is_none());
    let state = query_value(&url, "state").unwrap_or_default();
    let challenge = query_value(&url, "code_challenge").unwrap_or_default();
    assert_eq!(
        pairs(&url),
        owned(&[
            ("response_type", "code"),
            ("client_id", "kitling-desktop"),
            ("redirect_uri", &redirect_uri),
            ("scope", "openid profile email offline_access"),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
    );

    let (grant, page) = wait_with_browser(
        flow,
        &format!("code=code-1&state=STATE&iss={}", stub.issuer()),
    );
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    assert!(page.contains("You&#39;re signed in. You can return to Kitling."));
    let account = client.complete_sign_in(&grant?)?;

    let Credential::OAuth(signed_in) = &account.credential else {
        panic!("signed in with a session token");
    };
    assert_eq!(signed_in.access_token.expose_secret(), "access-1");
    assert_eq!(signed_in.refresh_token.expose_secret(), "refresh-1");
    assert!(signed_in.expires_at >= unix_now() + 3500);
    assert!(!account.is_anonymous);
    assert_eq!(account.snapshot.email, "person@example.com");
    let seen = stub.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        (seen[0].method.as_str(), seen[0].route()),
        ("POST", "/api/auth/oauth2/token")
    );
    assert_eq!(
        seen[0].content_type.as_deref(),
        Some("application/x-www-form-urlencoded")
    );
    let form = seen[0].form();
    let verifier = form
        .iter()
        .find(|(key, _)| key == "code_verifier")
        .map_or_default(|(_, value)| value.clone());
    assert!((43..=128).contains(&verifier.len()), "{verifier}");
    assert_eq!(pkce_challenge(&verifier), challenge, "S256 of the verifier");
    assert_eq!(
        form,
        owned(&[
            ("grant_type", "authorization_code"),
            ("client_id", "kitling-desktop"),
            ("code", "code-1"),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect_uri),
        ])
    );
    assert_eq!(
        (seen[1].method.as_str(), seen[1].route()),
        ("GET", "/api/auth/oauth2/userinfo")
    );
    assert_eq!(seen[1].authorization.as_deref(), Some("Bearer access-1"));
    Ok(())
}

fn grant() -> AuthorizationGrant {
    AuthorizationGrant {
        code: "code-1".into(),
        verifier: "verifier".into(),
        redirect_uri: "http://127.0.0.1:9/callback".to_owned(),
    }
}

fn routes(stub: &StubService) -> Vec<String> {
    stub.seen()
        .iter()
        .map(|request| request.route().to_owned())
        .collect()
}

#[test]
fn a_profile_that_fails_once_does_not_undo_the_sign_in() -> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| {
        vec![
            (200, tokens("access-1", "refresh-1")),
            (503, serde_json::json!({})),
            (200, userinfo(false)),
        ]
    })?;
    let account = stub.client().complete_sign_in(&grant())?;
    assert_eq!(account.snapshot.email, "person@example.com");
    Ok(())
}

/// The tokens of a sign-in that fails are given back: nobody holds them to sign out with.
#[test]
fn a_sign_in_without_a_profile_revokes_its_new_tokens() -> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| {
        vec![
            (200, tokens("access-1", "refresh-1")),
            (503, serde_json::json!({})),
            (503, serde_json::json!({})),
            (200, serde_json::json!({})),
        ]
    })?;
    assert_eq!(
        stub.client().complete_sign_in(&grant()).err(),
        Some(AccountClientError::ServiceUnavailable)
    );
    assert_eq!(
        routes(&stub),
        [
            "/api/auth/oauth2/token",
            "/api/auth/oauth2/userinfo",
            "/api/auth/oauth2/userinfo",
            "/api/auth/oauth2/revoke",
        ]
    );
    let revoked = stub.seen()[3].form();
    assert!(
        revoked.contains(&("token".to_owned(), "refresh-1".to_owned())),
        "{revoked:?}"
    );
    Ok(())
}

#[test]
fn only_sign_up_asks_the_page_to_start_on_account_creation()
-> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let sign_up = client.begin_browser_auth(BrowserAuthMode::SignUp)?;
    let sign_in = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let prompts = |flow: &BrowserAuthFlow| {
        pairs(flow.authorization_url())
            .into_iter()
            .filter(|(key, _)| key == "prompt")
            .map(|(_, value)| value)
            .collect::<Vec<_>>()
    };
    assert_eq!(prompts(&sign_up), vec!["create".to_owned()]);
    assert!(prompts(&sign_in).is_empty());
    assert_ne!(
        query_value(sign_up.authorization_url(), "state"),
        query_value(sign_in.authorization_url(), "state")
    );
    Ok(())
}

#[test]
fn a_callback_with_another_state_is_refused_and_the_wait_goes_on()
-> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let url = flow.authorization_url().to_owned();
    let wait = thread::spawn(move || {
        futures::executor::block_on(flow.wait_for_code(&BrowserAuthCancel::default()))
    });
    let forged = return_to_app(&url, "code=evil&state=forged")
        .join()
        .map_err(|_| io::Error::other("browser panicked"))??;
    assert!(
        forged.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "{forged}"
    );
    let probe = return_to_app(&url.replace("/callback", "/favicon.ico"), "")
        .join()
        .map_err(|_| io::Error::other("browser panicked"))??;
    assert!(probe.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{probe}");
    let genuine = return_to_app(&url, "code=code-1&state=STATE")
        .join()
        .map_err(|_| io::Error::other("browser panicked"))??;
    assert!(genuine.starts_with("HTTP/1.1 200 OK\r\n"), "{genuine}");
    let grant = wait
        .join()
        .map_err(|_| io::Error::other("wait panicked"))??;
    assert_eq!(grant.code.expose_secret(), "code-1");
    Ok(())
}

#[test]
fn a_callback_naming_another_issuer_fails_without_an_exchange()
-> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| vec![(200, tokens("access-1", "refresh-1"))])?;
    let flow = stub.client().begin_browser_auth(BrowserAuthMode::SignIn)?;
    let (result, page) = wait_with_browser(
        flow,
        "code=code-1&state=STATE&iss=https%3A%2F%2Fevil.example%2Fapi%2Fauth",
    );
    assert_eq!(result.err(), Some(AccountClientError::AuthFailed));
    assert!(
        page.contains("Sign-in didn&#39;t finish. Return to Kitling."),
        "{page}"
    );
    assert!(stub.seen().is_empty(), "the mixed-up code was redeemed");
    Ok(())
}

#[test]
fn browser_errors_end_the_wait_as_cancelled_or_failed() -> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    for (query, expected) in [
        (
            "error=access_denied&error_description=User%20denied&state=STATE",
            AccountClientError::AuthCanceled,
        ),
        (
            "error=invalid_request&error_description=pkce&state=STATE",
            AccountClientError::AuthFailed,
        ),
        ("state=STATE", AccountClientError::AuthFailed),
    ] {
        let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
        let (result, page) = wait_with_browser(flow, query);
        assert_eq!(result.err(), Some(expected), "{query}");
        assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
        assert!(page.contains("Sign-in didn&#39;t finish."), "{page}");
    }
    Ok(())
}

#[test]
fn a_browser_that_never_returns_times_out() -> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let flow = client.begin_browser_auth_within(BrowserAuthMode::SignIn, SHORT_DEADLINE)?;
    let started = Instant::now();
    let result = futures::executor::block_on(flow.wait_for_code(&not_cancelled()));
    assert_eq!(result.err(), Some(AccountClientError::AuthTimedOut));
    assert!(started.elapsed() < TEST_WAIT);
    Ok(())
}

#[test]
fn cancelling_mid_wait_returns_promptly_and_releases_the_listener()
-> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let address = query_value(flow.authorization_url(), "redirect_uri")
        .and_then(|uri| Url::parse(&uri).ok())
        .and_then(|uri| uri.port())
        .unwrap_or_default();
    let cancel = BrowserAuthCancel::default();
    let waiting = cancel.clone();
    let wait = thread::spawn(move || futures::executor::block_on(flow.wait_for_code(&waiting)));
    // A stray request is answered and ignored, so its answer proves the wait is listening.
    let mut stray = TcpStream::connect(("127.0.0.1", address))?;
    stray.set_read_timeout(Some(TEST_WAIT))?;
    stray.write_all(b"GET /favicon.ico HTTP/1.1\r\n\r\n")?;
    let mut answer = String::new();
    stray.read_to_string(&mut answer)?;
    assert!(
        answer.starts_with("HTTP/1.1 400 Bad Request\r\n"),
        "{answer}"
    );

    let cancelled_at = Instant::now();
    cancel.cancel();
    let result = wait.join().map_err(|_| io::Error::other("wait panicked"))?;
    assert_eq!(result.err(), Some(AccountClientError::AuthCanceled));
    assert!(cancelled_at.elapsed() < Duration::from_secs(5));
    let _replacement = TcpListener::bind(("127.0.0.1", address))?;
    Ok(())
}

#[test]
fn cancel_raised_before_the_wait_starts_ends_it() -> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let cancel = BrowserAuthCancel::default();
    cancel.cancel();
    let result = futures::executor::block_on(flow.wait_for_code(&cancel));
    assert_eq!(result.err(), Some(AccountClientError::AuthCanceled));
    Ok(())
}

#[test]
fn a_fragmented_callback_is_still_read() -> io::Result<()> {
    struct Fragments(std::collections::VecDeque<&'static [u8]>);
    impl Read for Fragments {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Some(fragment) = self.0.pop_front() else {
                return Ok(0);
            };
            buffer[..fragment.len()].copy_from_slice(fragment);
            Ok(fragment.len())
        }
    }
    let mut stream = Fragments(
        [
            b"GET /callback?code=code-1".as_slice(),
            b"&state=STATE HTTP/1.1\r\n\r\n".as_slice(),
            b"never read".as_slice(),
        ]
        .into(),
    );
    let mut buffer = [0_u8; 1024];
    let mut timeouts = 0;
    let size = read_request_line(&mut stream, &mut buffer, |_| {
        timeouts += 1;
        Ok(())
    })?;
    assert_eq!(
        &buffer[..size],
        b"GET /callback?code=code-1&state=STATE HTTP/1.1\r\n\r\n"
    );
    assert_eq!(timeouts, 2, "each read sets its timeout");
    assert_eq!(
        stream.0.len(),
        1,
        "reading stopped at the end of the request line"
    );
    Ok(())
}

#[test]
fn dropping_a_flow_releases_its_listener() -> Result<(), Box<dyn std::error::Error>> {
    let client = HostedAccountClient::with_api_base(Some("http://127.0.0.1:9"));
    let flow = client.begin_browser_auth(BrowserAuthMode::SignIn)?;
    let address = flow.listener.local_addr()?;
    drop(flow);
    let _replacement = TcpListener::bind(address)?;
    Ok(())
}

#[test]
fn a_code_the_service_will_not_exchange_fails_the_sign_in() -> Result<(), Box<dyn std::error::Error>>
{
    for answer in [
        oauth_error(401, "invalid_request"),
        oauth_error(400, "invalid_grant"),
    ] {
        let stub = StubService::start(|_| vec![answer])?;
        let grant = AuthorizationGrant {
            code: "code-1".into(),
            verifier: "verifier".into(),
            redirect_uri: "http://127.0.0.1:1/callback".to_owned(),
        };
        assert_eq!(
            stub.client().complete_sign_in(&grant).err(),
            Some(AccountClientError::AuthFailed)
        );
    }
    Ok(())
}

#[test]
fn refresh_rotates_the_pair_and_maps_a_spent_token_to_unauthorized()
-> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| {
        vec![
            (200, tokens("access-2", "refresh-2")),
            oauth_error(400, "invalid_grant"),
            oauth_error(401, "invalid_client"),
            oauth_error(400, "invalid_request"),
            (500, serde_json::json!({ "error": "server_error" })),
            (
                200,
                serde_json::json!({ "access_token": "a", "token_type": "Bearer", "expires_in": 3600 }),
            ),
        ]
    })?;
    let client = stub.client();
    let refresh_token = SecretString::from("refresh-1");
    let before = unix_now();
    let rotated = client.refresh(&refresh_token)?;
    assert_eq!(rotated.access_token.expose_secret(), "access-2");
    assert_eq!(rotated.refresh_token.expose_secret(), "refresh-2");
    assert!((before + 3600..=unix_now() + 3600).contains(&rotated.expires_at));
    let mut errors = Vec::new();
    for _ in 0..5 {
        errors.push(client.refresh(&refresh_token).err());
    }
    assert_eq!(
        errors,
        vec![
            Some(AccountClientError::Unauthorized),
            Some(AccountClientError::Unauthorized),
            Some(AccountClientError::InvalidResponse),
            Some(AccountClientError::ServiceUnavailable),
            Some(AccountClientError::InvalidResponse),
        ]
    );
    let seen = stub.seen();
    assert_eq!(
        seen[0].form(),
        owned(&[
            ("grant_type", "refresh_token"),
            ("client_id", "kitling-desktop"),
            ("refresh_token", "refresh-1"),
        ])
    );
    Ok(())
}

#[test]
fn userinfo_reports_a_guest_without_its_placeholder_email() -> Result<(), Box<dyn std::error::Error>>
{
    let stub = StubService::start(|_| {
        vec![
            (200, userinfo(true)),
            (401, serde_json::json!({ "error": "invalid_token" })),
        ]
    })?;
    let client = stub.client();
    let guest = client.userinfo(&"access-1".into())?;
    assert!(guest.is_anonymous);
    assert_eq!(guest.snapshot.email, "");
    assert_eq!(guest.snapshot.id, "account_1");
    assert_eq!(
        client.userinfo(&"access-1".into()).err(),
        Some(AccountClientError::Unauthorized)
    );
    Ok(())
}

#[test]
fn revoke_names_the_token_kind() -> Result<(), Box<dyn std::error::Error>> {
    let stub = StubService::start(|_| vec![(200, serde_json::json!({})); 2])?;
    let client = stub.client();
    client.revoke(&"refresh-1".into(), OAuthTokenKind::Refresh)?;
    client.revoke(&"access-1".into(), OAuthTokenKind::Access)?;
    let seen = stub.seen();
    assert!(
        seen.iter()
            .all(|request| request.route() == "/api/auth/oauth2/revoke")
    );
    assert_eq!(
        seen[0].form(),
        owned(&[
            ("token", "refresh-1"),
            ("token_type_hint", "refresh_token"),
            ("client_id", "kitling-desktop"),
        ])
    );
    assert_eq!(seen[1].form()[1].1, "access_token");
    Ok(())
}

/// The service may replace a session token in its `set-auth-token` header.
#[test]
fn session_sign_ins_start_renew_and_end_at_the_service() -> Result<(), Box<dyn std::error::Error>> {
    let user = serde_json::json!({
        "id": "guest_1", "email": "guest@example.com", "name": "Guest", "isAnonymous": true
    });
    let stub = StubService::start_with_headers(|_| {
        vec![
            (
                200,
                "Set-Auth-Token: from-header\r\n",
                serde_json::json!({ "token": "from-body", "user": user }),
            ),
            (
                200,
                "",
                serde_json::json!({ "session": { "token": "renewed" }, "user": user }),
            ),
            (200, "", serde_json::json!({})),
        ]
    })?;
    let client = stub.client();
    let session = |account: &AuthenticatedAccount| match &account.credential {
        Credential::Session(token) => token.expose_secret().to_owned(),
        Credential::OAuth(_) => panic!("signed in with OAuth tokens"),
    };

    let guest = client.sign_in_anonymous()?;
    assert!(guest.is_anonymous);
    assert_eq!(session(&guest), "from-header", "the header wins");
    let current = client.current("from-header")?;
    assert!(current.is_anonymous);
    assert_eq!(session(&current), "renewed");
    client.sign_out("renewed")?;

    let seen = stub.seen();
    assert_eq!(
        seen.iter()
            .map(|request| (
                request.method.as_str(),
                request.route(),
                request.authorization.as_deref()
            ))
            .collect::<Vec<_>>(),
        [
            ("POST", "/api/auth/sign-in/anonymous", None),
            ("GET", "/api/auth/get-session", Some("Bearer from-header")),
            ("POST", "/api/auth/sign-out", Some("Bearer renewed")),
        ]
    );
    Ok(())
}

#[test]
fn api_base_requires_https_except_loopback() {
    for accepted in [
        "https://kitling.com",
        "https://kitling.com/",
        "http://127.0.0.1:8787",
        "http://localhost:8787/",
        "http://[::1]:8787",
    ] {
        assert!(validated_api_base(accepted).is_ok(), "{accepted}");
    }
    assert_eq!(
        validated_api_base("https://kitling.com/").as_deref(),
        Ok("https://kitling.com")
    );
    for rejected in [
        "http://kitling.com",
        "http://localhost.evil.example",
        "http://192.168.1.10",
        "ftp://kitling.com",
        "https://user:pass@kitling.com",
        "kitling.com",
        "",
    ] {
        assert_eq!(
            validated_api_base(rejected),
            Err(AccountClientError::InsecureServiceUrl),
            "{rejected}"
        );
    }
}

#[test]
fn insecure_api_base_fails_closed_without_contacting_production() {
    let client = HostedAccountClient::with_api_base(Some("http://kitling.com"));
    assert_eq!(
        client.sign_in_anonymous().err(),
        Some(AccountClientError::InsecureServiceUrl)
    );
    assert_eq!(
        client.current("token").err(),
        Some(AccountClientError::InsecureServiceUrl)
    );
    assert_eq!(
        client.refresh(&"refresh".into()).err(),
        Some(AccountClientError::InsecureServiceUrl)
    );
    assert!(matches!(
        client.begin_browser_auth(BrowserAuthMode::SignIn),
        Err(AccountClientError::InsecureServiceUrl)
    ));
}

#[test]
fn secret_bearing_responses_redact_debug() {
    let response: TokenResponse = serde_json::from_value(tokens("access-secret", "refresh-secret"))
        .unwrap_or_else(|error| panic!("token response should deserialize: {error}"));
    let rendered = format!("{response:?}");
    assert!(!rendered.contains("access-secret") && !rendered.contains("refresh-secret"));
}

#[test]
fn session_response_shapes_remain_compatible() {
    let anonymous: AnonymousAuthResponse = serde_json::from_value(serde_json::json!({
        "token": "anonymous-token",
        "user": {
            "id": "guest_1",
            "email": "guest@example.com",
            "name": "Guest",
            "isAnonymous": true
        }
    }))
    .unwrap_or_else(|error| panic!("anonymous response should deserialize: {error}"));
    assert_eq!(
        anonymous.token.as_ref().map(SecretString::expose_secret),
        Some("anonymous-token")
    );
    assert!(anonymous.user.is_anonymous);

    let session: SessionResponse = serde_json::from_value(serde_json::json!({
        "session": { "token": "rotated-token" },
        "user": {
            "id": "account_1",
            "email": "person@example.com",
            "name": "Person Example",
            "image": null,
            "isAnonymous": false
        }
    }))
    .unwrap_or_else(|error| panic!("session response should deserialize: {error}"));
    assert_eq!(
        session
            .session
            .token
            .as_ref()
            .map(SecretString::expose_secret),
        Some("rotated-token")
    );
    assert!(!session.user.is_anonymous);
}

#[test]
fn pkce_challenge_is_url_safe_and_stable() {
    let verifier = "a-test-verifier-with-enough-length-for-pkce";
    assert_eq!(
        pkce_challenge(verifier),
        "CHx3X4JXY6Gjpa85G_WQmUfxe53GCJyrrEt1bSUMV5Y"
    );
    assert!(
        random_token()
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    );
}

#[test]
fn the_loopback_page_escapes_its_text() {
    assert_eq!(
        escape_html("<b>\"You're\" & more</b>"),
        "&lt;b&gt;&quot;You&#39;re&quot; &amp; more&lt;/b&gt;"
    );
}

#[test]
fn sign_in_defaults_to_the_production_issuer() -> Result<(), AccountClientError> {
    let flow =
        HostedAccountClient::with_api_base(None).begin_browser_auth(BrowserAuthMode::SignIn)?;
    assert!(
        flow.authorization_url()
            .starts_with("https://kitling.app/api/auth/oauth2/authorize?"),
        "{}",
        flow.authorization_url()
    );
    Ok(())
}
