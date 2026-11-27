//! Blocking HTTP and browser adapter for the hosted account API, including desktop sign-in.
//!
//! Passwords are never collected by the desktop app. Sign-in is OAuth 2.1 authorization code
//! with PKCE (S256) and a loopback redirect (RFC 8252): the desktop listens on `127.0.0.1`,
//! opens the service's authorize page in the system browser, receives the code on `/callback`,
//! exchanges it for an access and a refresh token, and reads the account from `userinfo`. The
//! tokens are stored only in Keychain.
//!
//! Guests (anonymous sign-in), and sign-ins saved by builds from before OAuth, hold a Better
//! Auth session token instead, checked with `get-session` and ended with `sign-out`.

use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use desktop_app::account::{
    AccountClient, AccountClientError, AccountSnapshot, AuthenticatedAccount, BrowserAuthCancel,
    BrowserAuthMode, Credential, HostedIdentity, OAuthTokenKind, OAuthTokens, SecretString,
    unix_now,
};
use desktop_app::account_session::{BrowserSignIn, OpenBrowser, SignInStep};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use ureq::{
    Agent, Body,
    http::Response,
    tls::{RootCerts, TlsConfig},
};
use url::{Host, Url};
use uuid::Uuid;

/// The production service at `kitling.app`, which is also the OAuth issuer it publishes.
const DEFAULT_ACCOUNT_API_BASE: &str = "https://kitling.app";
const ACCOUNT_API_BASE_ENV: &str = "KITLING_ACCOUNT_API_BASE";
const ANONYMOUS_SIGN_IN_PATH: &str = "/api/auth/sign-in/anonymous";
const CURRENT_SESSION_PATH: &str = "/api/auth/get-session";
const SIGN_OUT_PATH: &str = "/api/auth/sign-out";
const AUTH_TOKEN_HEADER: &str = "set-auth-token";
/// The OAuth issuer, relative to the service origin (RFC 9207 `iss`).
const ISSUER_PATH: &str = "/api/auth";
const AUTHORIZE_PATH: &str = "/api/auth/oauth2/authorize";
const TOKEN_PATH: &str = "/api/auth/oauth2/token";
const USERINFO_PATH: &str = "/api/auth/oauth2/userinfo";
const REVOKE_PATH: &str = "/api/auth/oauth2/revoke";
/// The public OAuth client the service registers for this app.
const OAUTH_CLIENT_ID: &str = "kitling-desktop";
const OAUTH_SCOPE: &str = "openid profile email offline_access";
const USER_AGENT: &str = "Kitling Desktop";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The loopback redirect path the service allows; only the port may vary.
const CALLBACK_PATH: &str = "/callback";
/// How long the browser has to return: the service's authorization code and sign-in page live
/// this long too.
const CALLBACK_WAIT: Duration = Duration::from_mins(10);
const CALLBACK_IO_WAIT: Duration = Duration::from_secs(2);
/// How long a wake-up connection to the loopback listener may take; loopback connects complete
/// at once, so this only bounds a pathological stall.
const CALLBACK_WAKE_TIMEOUT: Duration = Duration::from_millis(250);
/// How often the deadline watchdog re-wakes the listener after the deadline, should the first
/// wake-up race the waiting thread.
const CALLBACK_WAKE_RETRY: Duration = Duration::from_millis(250);
/// The page the browser shows once it has returned a code.
const SIGNED_IN_PAGE: &str = "You're signed in. You can return to Kitling.";
/// The page the browser shows once it has returned anything else for this sign-in.
const NOT_SIGNED_IN_PAGE: &str = "Sign-in didn't finish. Return to Kitling.";

#[derive(Clone)]
pub struct HostedAccountClient {
    /// Validated service origin, or the configuration error every request fails closed with.
    base_url: Result<String, AccountClientError>,
    agent: Agent,
}

#[derive(Debug, Deserialize)]
struct SessionUser {
    id: String,
    email: String,
    name: String,
    #[serde(default)]
    image: Option<String>,
    #[serde(default, rename = "isAnonymous")]
    is_anonymous: bool,
}

#[derive(Debug, Deserialize)]
struct AuthSession {
    #[serde(default)]
    token: Option<SecretString>,
}

#[derive(Debug, Deserialize)]
struct SessionResponse {
    session: AuthSession,
    user: SessionUser,
}

#[derive(Debug, Deserialize)]
struct AnonymousAuthResponse {
    #[serde(default)]
    token: Option<SecretString>,
    #[serde(default)]
    session: Option<AuthSession>,
    user: SessionUser,
}

/// The token endpoint's success answer. `id_token` is ignored: `userinfo` is the source of
/// truth for who signed in.
#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: SecretString,
    #[serde(default)]
    refresh_token: Option<SecretString>,
    expires_in: u64,
    token_type: String,
}

#[derive(Debug, Deserialize)]
struct UserInfoResponse {
    sub: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    picture: Option<String>,
    #[serde(default)]
    is_anonymous: bool,
}

/// An OAuth error answer: `{ "error": "...", "error_description": "..." }`.
#[derive(Debug, Deserialize)]
struct OAuthErrorResponse {
    error: String,
}

/// Result of serving one loopback connection.
#[derive(Debug, Eq, PartialEq)]
enum CallbackOutcome {
    /// This sign-in's callback carried an authorization code.
    Code(String),
    /// This sign-in's callback ended it without a code.
    Ended(AccountClientError),
    /// An unrelated or forged request was rejected; keep waiting.
    Ignored,
}

/// What a callback must carry to belong to this sign-in.
struct ExpectedCallback {
    state: String,
    issuer: String,
}

/// Unblocks a thread waiting in `accept` on `address`. The connection carries no request; the
/// waiting thread re-checks cancellation and its deadline before serving anything.
fn wake_listener(address: SocketAddr) {
    let _ = TcpStream::connect_timeout(&address, CALLBACK_WAKE_TIMEOUT);
}

/// A sign-in waiting for the browser to return to its loopback listener. Dropping it releases
/// the listener.
pub struct BrowserAuthFlow {
    authorization_url: String,
    redirect_uri: String,
    expected: ExpectedCallback,
    verifier: SecretString,
    listener: TcpListener,
    deadline: Instant,
}

/// An authorization code the browser returned, with what its one exchange must repeat.
pub struct AuthorizationGrant {
    code: SecretString,
    verifier: SecretString,
    redirect_uri: String,
}

impl BrowserAuthFlow {
    /// The authorize page to open in the system browser.
    #[must_use]
    pub fn authorization_url(&self) -> &str {
        &self.authorization_url
    }

    /// Waits for the browser to return to the loopback listener until the deadline passes or
    /// `cancel` is raised.
    ///
    /// The wait blocks in `accept` on a dedicated thread, so it never holds an executor worker
    /// for the up to ten minutes a browser sign-in may take; this future only awaits its
    /// result. Unrelated local connections and callbacks with another `state` are answered with
    /// `400 Bad Request` and do not end the wait.
    ///
    /// # Errors
    ///
    /// [`AccountClientError::AuthCanceled`] when cancelled here or in the browser,
    /// [`AccountClientError::AuthTimedOut`] when the deadline passes,
    /// [`AccountClientError::AuthFailed`] when the browser returns an error or another issuer's
    /// response, or [`AccountClientError::BrowserUnavailable`] when the wait cannot start.
    pub async fn wait_for_code(
        self,
        cancel: &BrowserAuthCancel,
    ) -> Result<AuthorizationGrant, AccountClientError> {
        let Self {
            redirect_uri,
            expected,
            verifier,
            listener,
            deadline,
            ..
        } = self;
        let code = spawn_callback_wait(listener, deadline, expected, cancel.clone())?
            .recv()
            .await
            .unwrap_or(Err(AccountClientError::AuthCanceled))?;
        Ok(AuthorizationGrant {
            code: code.into(),
            verifier,
            redirect_uri,
        })
    }
}

impl HostedAccountClient {
    /// Builds a hosted account client from the environment.
    ///
    /// `KITLING_ACCOUNT_API_BASE` is useful for local Worker development; production defaults to
    /// the public `Kitling` website. The override must be HTTPS, or plain HTTP to a loopback host.
    /// An invalid override does not fall back to production: every request fails closed with
    /// [`AccountClientError::InsecureServiceUrl`].
    #[must_use]
    pub fn from_environment() -> Self {
        Self::with_api_base(std::env::var(ACCOUNT_API_BASE_ENV).ok().as_deref())
    }

    pub(crate) fn with_api_base(configured: Option<&str>) -> Self {
        Self {
            base_url: validated_api_base(configured.unwrap_or(DEFAULT_ACCOUNT_API_BASE)),
            agent: Agent::config_builder()
                .timeout_connect(Some(CONNECT_TIMEOUT))
                .timeout_global(Some(REQUEST_TIMEOUT))
                .user_agent(USER_AGENT)
                .http_status_as_error(false)
                .tls_config(
                    TlsConfig::builder()
                        .root_certs(RootCerts::PlatformVerifier)
                        .build(),
                )
                .build()
                .into(),
        }
    }

    fn endpoint(&self, path: &str) -> Result<String, AccountClientError> {
        self.base_url
            .as_ref()
            .map(|base| format!("{base}{path}"))
            .map_err(Clone::clone)
    }

    /// Starts a sign-in: binds the loopback listener and builds the authorize page's URL.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError::BrowserUnavailable`] when the loopback listener cannot be
    /// bound, or the configuration error when the service URL is not usable.
    pub fn begin_browser_auth(
        &self,
        mode: BrowserAuthMode,
    ) -> Result<BrowserAuthFlow, AccountClientError> {
        self.begin_browser_auth_within(mode, CALLBACK_WAIT)
    }

    /// [`Self::begin_browser_auth`] with a deadline `wait` from now.
    pub(crate) fn begin_browser_auth_within(
        &self,
        mode: BrowserAuthMode,
        wait: Duration,
    ) -> Result<BrowserAuthFlow, AccountClientError> {
        let mut authorization_url = Url::parse(&self.endpoint(AUTHORIZE_PATH)?)
            .map_err(|_| AccountClientError::InvalidResponse)?;
        let issuer = self.endpoint(ISSUER_PATH)?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|_| AccountClientError::BrowserUnavailable)?;
        let port = listener
            .local_addr()
            .map_err(|_| AccountClientError::BrowserUnavailable)?
            .port();
        let state = random_token();
        // 64 characters, within PKCE's 43 to 128.
        let verifier = format!("{}{}", random_token(), random_token());
        // The service allows `127.0.0.1` (never `localhost`) and `/callback` on any port.
        let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
        {
            let mut query = authorization_url.query_pairs_mut();
            query
                .append_pair("response_type", "code")
                .append_pair("client_id", OAUTH_CLIENT_ID)
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("scope", OAUTH_SCOPE)
                .append_pair("state", &state)
                .append_pair("code_challenge", &pkce_challenge(&verifier))
                .append_pair("code_challenge_method", "S256");
            // Never `prompt=login`: the sign-in page cannot clear it, so it returns to itself.
            if mode == BrowserAuthMode::SignUp {
                query.append_pair("prompt", "create");
            }
        }
        Ok(BrowserAuthFlow {
            authorization_url: authorization_url.into(),
            redirect_uri,
            expected: ExpectedCallback { state, issuer },
            verifier: verifier.into(),
            listener,
            deadline: Instant::now() + wait,
        })
    }

    /// Exchanges the browser's code for tokens, then reads who signed in.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError::AuthFailed`] when the service will not exchange the code,
    /// or another account error when the service could not be used.
    pub fn complete_sign_in(
        &self,
        grant: &AuthorizationGrant,
    ) -> Result<AuthenticatedAccount, AccountClientError> {
        let tokens = self.request_tokens(
            &[
                ("grant_type", "authorization_code"),
                ("client_id", OAUTH_CLIENT_ID),
                ("code", grant.code.expose_secret()),
                ("code_verifier", grant.verifier.expose_secret()),
                ("redirect_uri", &grant.redirect_uri),
            ],
            // A wrong verifier (401) or a spent code (400) both mean this sign-in is over.
            |_, _| AccountClientError::AuthFailed,
        )?;
        let identity = self.userinfo(&tokens.access_token)?;
        Ok(AuthenticatedAccount {
            snapshot: identity.snapshot,
            credential: Credential::OAuth(tokens),
            is_anonymous: identity.is_anonymous,
        })
    }

    /// Posts `form` to the token endpoint. A `400` or `401` answer becomes
    /// `rejected(status, error)`.
    fn request_tokens(
        &self,
        form: &[(&str, &str)],
        rejected: impl FnOnce(u16, &str) -> AccountClientError,
    ) -> Result<OAuthTokens, AccountClientError> {
        let mut response = self
            .agent
            .post(self.endpoint(TOKEN_PATH)?)
            .send_form(form.iter().copied())
            .map_err(|_| AccountClientError::Transport)?;
        let status = response.status().as_u16();
        if matches!(status, 400 | 401) {
            let error = read_json::<OAuthErrorResponse>(&mut response)
                .map(|body| body.error)
                .unwrap_or_default();
            return Err(rejected(status, &error));
        }
        let issued_at = unix_now();
        let mut response = Self::check_response(Ok(response))?;
        let body: TokenResponse = read_json(&mut response)?;
        let refresh_token = body
            .refresh_token
            .filter(|token| !token.is_empty())
            .ok_or(AccountClientError::InvalidResponse)?;
        if body.access_token.is_empty() || !body.token_type.eq_ignore_ascii_case("bearer") {
            return Err(AccountClientError::InvalidResponse);
        }
        Ok(OAuthTokens {
            access_token: body.access_token,
            refresh_token,
            // From this Mac's clock rather than the service's `expires_at`, so clock skew
            // cannot make a fresh token look expired or an expired one fresh.
            expires_at: issued_at.saturating_add(body.expires_in),
        })
    }

    fn check_response(
        response: Result<Response<Body>, ureq::Error>,
    ) -> Result<Response<Body>, AccountClientError> {
        let response = response.map_err(|_| AccountClientError::Transport)?;
        let status = response.status();
        if status.is_success() {
            Ok(response)
        } else if status.as_u16() == 401 {
            Err(AccountClientError::Unauthorized)
        } else if status.as_u16() == 429 || status.is_server_error() {
            Err(AccountClientError::ServiceUnavailable)
        } else {
            Err(AccountClientError::InvalidResponse)
        }
    }

    fn account_from_user(user: SessionUser) -> AccountSnapshot {
        AccountSnapshot {
            id: user.id,
            email: user.email,
            display_name: user.name,
            image: user.image,
        }
    }
}

/// The hosted service's browser sign-in: the [`BrowserSignIn`] adapter.
pub struct HostedBrowserSignIn(pub Arc<HostedAccountClient>);

impl BrowserSignIn for HostedBrowserSignIn {
    fn sign_in(
        &self,
        mode: BrowserAuthMode,
        open_browser: OpenBrowser,
        cancel: BrowserAuthCancel,
        steps: async_channel::Sender<SignInStep>,
    ) -> futures::future::BoxFuture<'static, Result<AuthenticatedAccount, AccountClientError>> {
        Box::pin(authenticate_in_browser(
            Arc::clone(&self.0),
            open_browser,
            mode,
            cancel,
            steps,
        ))
    }
}

/// Opens the authorize page, waits (on a dedicated thread) for the browser to return to the
/// loopback listener, then exchanges the code and reads who signed in.
async fn authenticate_in_browser(
    browser: Arc<HostedAccountClient>,
    open_browser: OpenBrowser,
    mode: BrowserAuthMode,
    cancel: BrowserAuthCancel,
    steps: async_channel::Sender<SignInStep>,
) -> Result<AuthenticatedAccount, AccountClientError> {
    let flow = browser.begin_browser_auth(mode)?;
    let authorization_url = flow.authorization_url().to_owned();
    // A browser that does not open is not fatal: the page can be opened again from Settings.
    let browser_opened = open_browser(&authorization_url).is_ok();
    let _ = steps
        .send(SignInStep::WaitingForBrowser {
            browser_opened,
            authorization_url,
        })
        .await;
    let grant = flow.wait_for_code(&cancel).await?;
    let _ = steps.send(SignInStep::Exchanging).await;
    drop(steps);
    browser.complete_sign_in(&grant)
}

impl AccountClient for HostedAccountClient {
    fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError> {
        let mut response = Self::check_response(
            self.agent
                .post(self.endpoint(ANONYMOUS_SIGN_IN_PATH)?)
                .send_json(serde_json::json!({})),
        )?;
        let response_token = header_token(&response);
        let body: AnonymousAuthResponse = read_json(&mut response)?;
        let token = response_token
            .or(body.token)
            .or_else(|| body.session.and_then(|session| session.token))
            .filter(|token| !token.is_empty())
            .ok_or(AccountClientError::InvalidResponse)?;
        Ok(AuthenticatedAccount {
            snapshot: Self::account_from_user(body.user),
            credential: Credential::Session(token),
            is_anonymous: true,
        })
    }

    fn current(&self, token: &str) -> Result<AuthenticatedAccount, AccountClientError> {
        let mut response = Self::check_response(
            self.agent
                .get(self.endpoint(CURRENT_SESSION_PATH)?)
                .header("Authorization", bearer(token))
                .call(),
        )?;
        let refreshed_token = header_token(&response);
        let body = read_json::<Option<SessionResponse>>(&mut response)?
            .ok_or(AccountClientError::Unauthorized)?;
        let is_anonymous = body.user.is_anonymous;
        Ok(AuthenticatedAccount {
            snapshot: Self::account_from_user(body.user),
            credential: Credential::Session(
                refreshed_token
                    .or(body.session.token)
                    .filter(|token| !token.is_empty())
                    .unwrap_or_else(|| SecretString::from(token)),
            ),
            is_anonymous,
        })
    }

    fn sign_out(&self, token: &str) -> Result<(), AccountClientError> {
        Self::check_response(
            self.agent
                .post(self.endpoint(SIGN_OUT_PATH)?)
                .header("Authorization", bearer(token))
                .send_empty(),
        )?;
        Ok(())
    }

    fn refresh(&self, refresh_token: &SecretString) -> Result<OAuthTokens, AccountClientError> {
        self.request_tokens(
            &[
                ("grant_type", "refresh_token"),
                ("client_id", OAUTH_CLIENT_ID),
                ("refresh_token", refresh_token.expose_secret()),
            ],
            |status, error| {
                if status == 401 || error == "invalid_grant" {
                    AccountClientError::Unauthorized
                } else {
                    AccountClientError::InvalidResponse
                }
            },
        )
    }

    fn userinfo(&self, access_token: &SecretString) -> Result<HostedIdentity, AccountClientError> {
        let mut response = Self::check_response(
            self.agent
                .get(self.endpoint(USERINFO_PATH)?)
                .header("Authorization", bearer(access_token.expose_secret()))
                .call(),
        )?;
        let body: UserInfoResponse = read_json(&mut response)?;
        if body.sub.is_empty() {
            return Err(AccountClientError::InvalidResponse);
        }
        Ok(HostedIdentity {
            snapshot: AccountSnapshot {
                id: body.sub,
                // A guest's email is a placeholder the service made up; never show it.
                email: if body.is_anonymous {
                    String::new()
                } else {
                    body.email
                },
                display_name: body.name,
                image: body.picture,
            },
            is_anonymous: body.is_anonymous,
        })
    }

    fn revoke(&self, token: &SecretString, kind: OAuthTokenKind) -> Result<(), AccountClientError> {
        let hint = match kind {
            OAuthTokenKind::Access => "access_token",
            OAuthTokenKind::Refresh => "refresh_token",
        };
        Self::check_response(self.agent.post(self.endpoint(REVOKE_PATH)?).send_form([
            ("token", token.expose_secret()),
            ("token_type_hint", hint),
            ("client_id", OAUTH_CLIENT_ID),
        ]))?;
        Ok(())
    }
}

/// Accepts an HTTPS service origin, or plain HTTP only for loopback development hosts.
fn validated_api_base(raw: &str) -> Result<String, AccountClientError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = Url::parse(trimmed).map_err(|_| AccountClientError::InsecureServiceUrl)?;
    let loopback = match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    };
    let scheme_allowed = match url.scheme() {
        "https" => url.host().is_some(),
        "http" => loopback,
        _ => false,
    };
    let has_extras = !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some();
    if scheme_allowed && !has_extras {
        Ok(trimmed.to_owned())
    } else {
        Err(AccountClientError::InsecureServiceUrl)
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

fn header_token(response: &Response<Body>) -> Option<SecretString> {
    response
        .headers()
        .get(AUTH_TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(SecretString::from)
}

fn read_json<T: serde::de::DeserializeOwned>(
    response: &mut Response<Body>,
) -> Result<T, AccountClientError> {
    response
        .body_mut()
        .read_json()
        .map_err(|_| AccountClientError::InvalidResponse)
}

fn random_token() -> String {
    Uuid::new_v4().simple().to_string()
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// Starts the loopback wait on a dedicated thread; the returned channel yields its result.
///
/// The waiting thread blocks in `accept`. Two things wake it: [`BrowserAuthCancel::cancel`],
/// and a watchdog thread that connects once the deadline passes (it exits as soon as the wait
/// ends, whichever way). Every wake-up connection is recognized by re-checking cancellation and
/// the deadline before a request is served. The listener is closed before the result is sent.
fn spawn_callback_wait(
    listener: TcpListener,
    deadline: Instant,
    expected: ExpectedCallback,
    cancel: BrowserAuthCancel,
) -> Result<async_channel::Receiver<Result<String, AccountClientError>>, AccountClientError> {
    let address = listener
        .local_addr()
        .map_err(|_| AccountClientError::BrowserUnavailable)?;
    let (finished, wait_finished) = mpsc::channel::<()>();
    thread::Builder::new()
        .name("kitling-auth-deadline".to_owned())
        .spawn(move || {
            let mut wait = deadline.saturating_duration_since(Instant::now());
            // Disconnects when the waiting thread ends (or never starts).
            while wait_finished.recv_timeout(wait) == Err(mpsc::RecvTimeoutError::Timeout) {
                wake_listener(address);
                wait = CALLBACK_WAKE_RETRY;
            }
        })
        .map_err(|_| AccountClientError::BrowserUnavailable)?;
    let (result_sender, result) = async_channel::bounded(1);
    thread::Builder::new()
        .name("kitling-auth-callback".to_owned())
        .spawn(move || {
            cancel.wake_on_cancel(Some(std::sync::Arc::new(move || wake_listener(address))));
            let received = receive_callback(&listener, deadline, &expected, &cancel);
            cancel.wake_on_cancel(None);
            drop(listener);
            drop(finished);
            let _ = result_sender.send_blocking(received);
        })
        .map_err(|_| AccountClientError::BrowserUnavailable)?;
    Ok(result)
}

/// Serves loopback connections, blocking in `accept`, until this sign-in's callback arrives, the
/// deadline passes, or the caller cancels. Returns the authorization code. Only returns on a
/// deadline or cancellation once something connects; see [`spawn_callback_wait`].
fn receive_callback(
    listener: &TcpListener,
    deadline: Instant,
    expected: &ExpectedCallback,
    cancel: &BrowserAuthCancel,
) -> Result<String, AccountClientError> {
    loop {
        if cancel.is_cancelled() {
            return Err(AccountClientError::AuthCanceled);
        }
        callback_time_remaining(deadline)?;
        match listener.accept() {
            Ok((mut stream, _)) => {
                // Cancellation and the deadline watchdog wake this thread by connecting.
                if cancel.is_cancelled() {
                    return Err(AccountClientError::AuthCanceled);
                }
                callback_time_remaining(deadline)?;
                let io_deadline = deadline.min(Instant::now() + CALLBACK_IO_WAIT);
                match serve_callback(&mut stream, io_deadline, expected) {
                    Ok(CallbackOutcome::Code(code)) => return Ok(code),
                    Ok(CallbackOutcome::Ended(error)) => return Err(error),
                    // A stray probe, forged state, or broken connection must not end the flow.
                    Ok(CallbackOutcome::Ignored) | Err(_) => {}
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Err(AccountClientError::AuthFailed),
        }
    }
}

fn callback_time_remaining(deadline: Instant) -> Result<Duration, AccountClientError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or(AccountClientError::AuthTimedOut)
}

fn io_time_remaining(deadline: Instant) -> io::Result<Duration> {
    callback_time_remaining(deadline).map_err(|_| io::Error::from(io::ErrorKind::TimedOut))
}

fn serve_callback(
    stream: &mut TcpStream,
    deadline: Instant,
    expected: &ExpectedCallback,
) -> io::Result<CallbackOutcome> {
    stream.set_nonblocking(false)?;
    let mut buffer = [0_u8; 8 * 1024];
    let mut size = 0;
    loop {
        stream.set_read_timeout(Some(io_time_remaining(deadline)?))?;
        match stream.read(&mut buffer[size..]) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(read) => size += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
        if buffer[..size].windows(2).any(|bytes| bytes == b"\r\n") {
            break;
        }
        if size == buffer.len() {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
    }
    let request_text = String::from_utf8_lossy(&buffer[..size]);
    let callback_url = request_text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|target| Url::parse(&format!("http://127.0.0.1{target}")).ok());
    let Some(callback_url) = callback_url.filter(|url| url.path() == CALLBACK_PATH) else {
        write_response(stream, deadline, "400 Bad Request", "Unexpected request.")?;
        return Ok(CallbackOutcome::Ignored);
    };
    let query: HashMap<_, _> = callback_url.query_pairs().into_owned().collect();
    if query.get("state") != Some(&expected.state) {
        write_response(stream, deadline, "400 Bad Request", "Unexpected request.")?;
        return Ok(CallbackOutcome::Ignored);
    }
    let outcome = callback_outcome(&query, &expected.issuer);
    let page = if matches!(outcome, CallbackOutcome::Code(_)) {
        SIGNED_IN_PAGE
    } else {
        NOT_SIGNED_IN_PAGE
    };
    // The browser page is best effort; a verified callback is honoured even if the page cannot
    // be written.
    write_page(stream, deadline, page).ok();
    Ok(outcome)
}

/// What a callback carrying this sign-in's `state` means.
fn callback_outcome(query: &HashMap<String, String>, issuer: &str) -> CallbackOutcome {
    // RFC 9207: an answer naming another issuer is a mix-up; never redeem its code.
    if query.get("iss").is_some_and(|iss| iss != issuer) {
        return CallbackOutcome::Ended(AccountClientError::AuthFailed);
    }
    match query.get("error").map(String::as_str) {
        Some("access_denied") => CallbackOutcome::Ended(AccountClientError::AuthCanceled),
        Some(_) => CallbackOutcome::Ended(AccountClientError::AuthFailed),
        None => query.get("code").filter(|code| !code.is_empty()).map_or(
            CallbackOutcome::Ended(AccountClientError::AuthFailed),
            |code| CallbackOutcome::Code(code.clone()),
        ),
    }
}

fn write_response(
    stream: &mut TcpStream,
    deadline: Instant,
    status: &str,
    body: &str,
) -> io::Result<()> {
    write_http(stream, deadline, status, "text/plain; charset=utf-8", body)
}

/// Answers the browser with a one-sentence page that loads nothing else.
fn write_page(stream: &mut TcpStream, deadline: Instant, message: &str) -> io::Result<()> {
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Kitling</title></head><body><p>{}</p></body></html>",
        escape_html(message)
    );
    write_http(
        stream,
        deadline,
        "200 OK",
        "text/html; charset=utf-8",
        &page,
    )
}

fn write_http(
    stream: &mut TcpStream,
    deadline: Instant,
    status: &str,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nContent-Security-Policy: default-src 'none'\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    stream.set_write_timeout(Some(io_time_remaining(deadline)?))?;
    stream.write_all(response.as_bytes())
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// A loopback stand-in for the account service and the browser, for tests here and in the
/// account runtime.
#[cfg(test)]
pub(crate) mod stub_service {
    use super::HostedAccountClient;
    use std::{
        io::{self, Read, Write},
        net::{TcpListener, TcpStream},
        sync::{Arc, Mutex, PoisonError},
        thread,
        time::Duration,
    };
    use url::Url;

    const READ_WAIT: Duration = Duration::from_secs(30);

    /// One request the stub received.
    #[derive(Clone, Debug)]
    pub(crate) struct SeenRequest {
        pub(crate) method: String,
        pub(crate) path: String,
        pub(crate) authorization: Option<String>,
        pub(crate) content_type: Option<String>,
        pub(crate) body: String,
    }

    impl SeenRequest {
        /// The path without its query.
        pub(crate) fn route(&self) -> &str {
            self.path.split('?').next().unwrap_or_default()
        }

        /// The `application/x-www-form-urlencoded` body as pairs, in order.
        pub(crate) fn form(&self) -> Vec<(String, String)> {
            url::form_urlencoded::parse(self.body.as_bytes())
                .into_owned()
                .collect()
        }
    }

    /// Each connection gets the next canned `(status, body)` answer, in order; every request
    /// is recorded.
    pub(crate) struct StubService {
        pub(crate) base: String,
        seen: Arc<Mutex<Vec<SeenRequest>>>,
    }

    impl StubService {
        /// Starts the stub; `answers` is given its base URL so answers can name it.
        pub(crate) fn start(
            answers: impl FnOnce(&str) -> Vec<(u16, serde_json::Value)>,
        ) -> io::Result<Self> {
            let listener = TcpListener::bind(("127.0.0.1", 0))?;
            let base = format!("http://{}", listener.local_addr()?);
            let answers = answers(&base);
            let seen = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&seen);
            thread::spawn(move || {
                for (status, body) in answers {
                    let Ok((mut stream, _)) = listener.accept() else {
                        return;
                    };
                    let Ok(request) = read_request(&mut stream) else {
                        return;
                    };
                    recorded
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(request);
                    let body = body.to_string();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            Ok(Self { base, seen })
        }

        pub(crate) fn client(&self) -> HostedAccountClient {
            HostedAccountClient::with_api_base(Some(&self.base))
        }

        /// The issuer a callback names for this service.
        pub(crate) fn issuer(&self) -> String {
            format!("{}/api/auth", self.base)
        }

        pub(crate) fn seen(&self) -> Vec<SeenRequest> {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        }
    }

    /// A successful token answer.
    pub(crate) fn tokens(access: &str, refresh: &str) -> serde_json::Value {
        serde_json::json!({
            "access_token": access,
            "refresh_token": refresh,
            "id_token": "header.payload.signature",
            "expires_in": 3600,
            "expires_at": 1_700_003_600,
            "scope": "openid profile email offline_access",
            "token_type": "Bearer"
        })
    }

    /// A `userinfo` answer for the person, or for a guest.
    pub(crate) fn userinfo(is_anonymous: bool) -> serde_json::Value {
        serde_json::json!({
            "sub": "account_1",
            "name": "Person Example",
            "given_name": "Person",
            "family_name": "Example",
            "email": "person@example.com",
            "email_verified": true,
            "is_anonymous": is_anonymous
        })
    }

    pub(crate) fn oauth_error(status: u16, code: &str) -> (u16, serde_json::Value) {
        (
            status,
            serde_json::json!({ "error": code, "error_description": code }),
        )
    }

    /// The query value `name` in `url`.
    pub(crate) fn query_value(url: &str, name: &str) -> Option<String> {
        Url::parse(url).ok().and_then(|url| {
            url.query_pairs()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.into_owned())
        })
    }

    /// Plays the browser returning to the loopback listener named by `authorization_url`'s
    /// `redirect_uri`, with `query` as the callback's query (`STATE` is replaced by the
    /// authorize request's state). Runs on its own thread; joins to the raw HTTP answer.
    pub(crate) fn return_to_app(
        authorization_url: &str,
        query: &str,
    ) -> thread::JoinHandle<io::Result<String>> {
        let redirect = query_value(authorization_url, "redirect_uri").unwrap_or_default();
        let state = query_value(authorization_url, "state").unwrap_or_default();
        let query = query.replace("STATE", &state);
        thread::spawn(move || {
            let redirect = Url::parse(&redirect).map_err(io::Error::other)?;
            let address = (
                redirect.host_str().unwrap_or_default(),
                redirect.port().unwrap_or_default(),
            );
            let mut browser = TcpStream::connect(address)?;
            browser.set_read_timeout(Some(READ_WAIT))?;
            write!(
                browser,
                "GET {}?{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                redirect.path()
            )?;
            let mut answer = String::new();
            browser.read_to_string(&mut answer)?;
            Ok(answer)
        })
    }

    fn read_request(stream: &mut TcpStream) -> io::Result<SeenRequest> {
        stream.set_read_timeout(Some(READ_WAIT))?;
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 4096];
        let header_end = loop {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(end) = buffer.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end + 4;
            }
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
        let header = |name: &str| {
            head.lines().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name)
                    .then(|| value.trim().to_owned())
            })
        };
        let length = header("content-length")
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);
        while buffer.len() < header_end + length {
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
        let mut request_line = head.lines().next().unwrap_or_default().split_whitespace();
        let method = request_line.next().unwrap_or_default().to_owned();
        let path = request_line.next().unwrap_or_default().to_owned();
        Ok(SeenRequest {
            method,
            path,
            authorization: header("authorization"),
            content_type: header("content-type"),
            body: String::from_utf8_lossy(&buffer[header_end..]).into_owned(),
        })
    }
}

#[cfg(test)]
#[path = "hosted_account_tests.rs"]
mod tests;

#[cfg(test)]
#[allow(clippy::needless_pass_by_ref_mut)] // `#[gpui::test]` passes `&mut TestAppContext`.
#[path = "hosted_sign_in_tests.rs"]
mod sign_in_tests;
