//! Hosted account contracts and local session coordination for Kitling.
//!
//! Account identity is deliberately separate from the Library aggregate. The session state only
//! contains the bounded account snapshot; bearer credentials are owned by a platform credential
//! store and never become part of a Library snapshot or portable package.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod service;

use service::{SignOutError, SignOutReport};

/// The account projection returned by the hosted API.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AccountSnapshot {
    /// Stable hosted account identity.
    pub id: String,
    /// Normalized account email.
    pub email: String,
    /// Customer-facing display name.
    #[serde(rename = "displayName")]
    pub display_name: String,
    /// Optional HTTPS avatar URL.
    pub image: Option<String>,
}

/// An opaque secret whose `Debug` output never reveals the value.
///
/// There is deliberately no `Display` implementation; callers must opt in with
/// [`SecretString::expose_secret`] at the one place the raw value is needed.
#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    /// Returns the raw secret for handing to a credential store or request header.
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

    /// Returns whether the secret is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(secret: String) -> Self {
        Self(secret)
    }
}

impl From<&str> for SecretString {
    fn from(secret: &str) -> Self {
        Self(secret.to_owned())
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretString(<redacted>)")
    }
}

/// OAuth tokens from the desktop sign-in. `Debug` redacts both tokens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OAuthTokens {
    /// Opaque bearer for `userinfo`, valid for about an hour.
    pub access_token: SecretString,
    /// Spent on first use: each refresh returns a new pair, and replaying an old refresh token
    /// revokes every token issued from it.
    pub refresh_token: SecretString,
    /// When the access token expires, in seconds since the Unix epoch by this Mac's clock.
    pub expires_at: u64,
}

/// Which OAuth token a revocation names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthTokenKind {
    Access,
    Refresh,
}

/// The hosted credential kept in the platform credential store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Credential {
    /// A session token, checked with `get-session`: a guest's from anonymous
    /// sign-in, or a sign-in saved by a build from before OAuth.
    Session(SecretString),
    /// Tokens from the OAuth desktop sign-in.
    OAuth(OAuthTokens),
}

/// The stored form of [`Credential::OAuth`]. `kind` keeps it apart from a bare session token.
#[derive(Deserialize, Serialize)]
struct StoredOAuth {
    kind: String,
    access_token: String,
    refresh_token: String,
    expires_at: u64,
}

const STORED_OAUTH_KIND: &str = "oauth";

impl Credential {
    /// The value written to the credential store. A session token is stored as the bare string
    /// earlier builds wrote, so their stored values keep loading; OAuth tokens as a JSON object.
    #[must_use]
    pub fn to_stored(&self) -> String {
        match self {
            Self::Session(token) => token.expose_secret().to_owned(),
            // Serializing three strings and a number cannot fail.
            Self::OAuth(tokens) => serde_json::to_string(&StoredOAuth {
                kind: STORED_OAUTH_KIND.to_owned(),
                access_token: tokens.access_token.expose_secret().to_owned(),
                refresh_token: tokens.refresh_token.expose_secret().to_owned(),
                expires_at: tokens.expires_at,
            })
            .unwrap_or_default(),
        }
    }

    /// Reads a stored value. Session tokens never start with `{`, so anything else is a bare
    /// session token, as every build before OAuth stored.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError::Invalid`] for an empty value or a malformed object.
    pub fn from_stored(stored: &str) -> Result<Self, CredentialStoreError> {
        if stored.is_empty() {
            return Err(CredentialStoreError::Invalid);
        }
        if !stored.starts_with('{') {
            return Ok(Self::Session(stored.into()));
        }
        serde_json::from_str::<StoredOAuth>(stored)
            .ok()
            .filter(|oauth| {
                oauth.kind == STORED_OAUTH_KIND
                    && !oauth.access_token.is_empty()
                    && !oauth.refresh_token.is_empty()
            })
            .map(|oauth| {
                Self::OAuth(OAuthTokens {
                    access_token: oauth.access_token.into(),
                    refresh_token: oauth.refresh_token.into(),
                    expires_at: oauth.expires_at,
                })
            })
            .ok_or(CredentialStoreError::Invalid)
    }
}

/// Seconds since the Unix epoch by this Mac's clock.
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Who a hosted credential belongs to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostedIdentity {
    /// Bounded identity projection. A guest's email is empty: the service's is a placeholder.
    pub snapshot: AccountSnapshot,
    /// Whether the hosted identity is still an anonymous guest.
    pub is_anonymous: bool,
}

/// A successful authentication result. The credential must be handed directly to a
/// [`CredentialStore`] and must not be placed into an [`AccountSession`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedAccount {
    /// Bounded identity projection.
    pub snapshot: AccountSnapshot,
    /// The bearer credential. Its `Debug` output is redacted.
    pub credential: Credential,
    /// Whether the hosted identity is still an anonymous guest.
    pub is_anonymous: bool,
}

/// Public failures from the hosted account adapter.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum AccountClientError {
    /// The network request could not be completed.
    #[error("The account service could not be reached.")]
    Transport,
    /// The hosted session is no longer accepted.
    #[error("Your hosted session has expired.")]
    Unauthorized,
    /// The sign-in was cancelled, here or in the browser, before it finished.
    #[error("Sign-in was cancelled.")]
    AuthCanceled,
    /// The browser did not return to Kitling before the sign-in's deadline.
    #[error("Sign-in timed out. Try again.")]
    AuthTimedOut,
    /// The browser returned an error, or a code the service would not exchange.
    #[error("Sign-in didn't finish. Try again.")]
    AuthFailed,
    /// The desktop could not open the system browser or start waiting for sign-in.
    #[error("The browser could not be opened for account authentication.")]
    BrowserUnavailable,
    /// The service returned an unexpected response shape.
    #[error("The account service returned an invalid response.")]
    InvalidResponse,
    /// The service is temporarily unavailable.
    #[error("The account service is temporarily unavailable.")]
    ServiceUnavailable,
    /// The configured account service URL is not HTTPS (or loopback HTTP for development).
    #[error("The account service URL is not a secure HTTPS address.")]
    InsecureServiceUrl,
}

/// Failures from the platform credential store.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum CredentialStoreError {
    /// The user cancelled credential-store access.
    #[error("Credential-store access was cancelled.")]
    Canceled,
    /// The application is not allowed to access the credential.
    #[error("Kitling was denied access to the stored account credential.")]
    AccessDenied,
    /// The credential store is locked and requires user interaction.
    #[error("Unlock the credential store to continue.")]
    Locked,
    /// Credential-store access failed for another reason.
    #[error("The platform credential store is unavailable.")]
    Unavailable,
    /// A stored value was not valid UTF-8 or had an invalid shape.
    #[error("The stored account credential is invalid.")]
    Invalid,
}

/// Cancels a browser sign-in. An adapter waiting on something that cannot see the flag (such as
/// a thread blocked in `accept`) registers a waker with [`BrowserAuthCancel::wake_on_cancel`].
#[derive(Clone, Default)]
pub struct BrowserAuthCancel(std::sync::Arc<BrowserAuthCancelState>);

/// Wakes a wait that cannot see the cancel flag.
pub type CancelWaker = std::sync::Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
struct BrowserAuthCancelState {
    cancelled: std::sync::atomic::AtomicBool,
    /// The waker of the wait in progress, if any.
    wake: std::sync::Mutex<Option<CancelWaker>>,
}

impl BrowserAuthCancel {
    /// Raises the flag and wakes a wait in progress.
    pub fn cancel(&self) {
        self.0
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        let waker = self.waker().clone();
        if let Some(waker) = waker {
            waker();
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records (or, with `None`, clears) the waker a later [`Self::cancel`] calls. The waiting
    /// side checks the flag after registering, so a cancel racing the registration is never
    /// missed.
    pub fn wake_on_cancel(&self, waker: Option<CancelWaker>) {
        *self.waker() = waker;
    }

    fn waker(&self) -> std::sync::MutexGuard<'_, Option<CancelWaker>> {
        self.0
            .wake
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Platform-independent bearer credential storage.
pub trait CredentialStore: Send + Sync {
    /// Loads the opaque bearer credential, if one exists.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError`] when the platform store cannot be read.
    fn load(&self) -> Result<Option<String>, CredentialStoreError>;

    /// Stores or replaces the opaque bearer credential.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError`] when the platform store cannot be written.
    fn save(&self, token: &str) -> Result<(), CredentialStoreError>;

    /// Removes the credential. The local Library remains untouched.
    ///
    /// # Errors
    ///
    /// Returns [`CredentialStoreError`] when the platform store cannot be cleared.
    fn clear(&self) -> Result<(), CredentialStoreError>;
}

/// Hosted account HTTP adapter.
pub trait AccountClient: Send + Sync {
    /// Creates an anonymous hosted guest session.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError`] when the hosted service cannot create the guest session.
    fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError>;

    /// Checks a session token with `get-session`, returning the account and any
    /// rotated session token.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError`] when the request or response is not usable.
    fn current(&self, token: &str) -> Result<AuthenticatedAccount, AccountClientError>;

    /// Ends a session.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError`] when the hosted service rejects the request.
    fn sign_out(&self, token: &str) -> Result<(), AccountClientError>;

    /// Trades a refresh token for a new pair. The refresh token is spent whatever the answer.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError::Unauthorized`] when the refresh token is no longer
    /// accepted, or another account error when the service could not be used.
    fn refresh(&self, refresh_token: &SecretString) -> Result<OAuthTokens, AccountClientError>;

    /// Reads who an OAuth access token belongs to.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError::Unauthorized`] when the access token is missing, revoked,
    /// or expired, or another account error when the service could not be used.
    fn userinfo(&self, access_token: &SecretString) -> Result<HostedIdentity, AccountClientError>;

    /// Revokes an OAuth token.
    ///
    /// # Errors
    ///
    /// Returns [`AccountClientError`] when the hosted service rejects the request.
    fn revoke(&self, token: &SecretString, kind: OAuthTokenKind) -> Result<(), AccountClientError>;
}

/// Safe UI state for the hosted account session: a view of the session's phase.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountSessionState {
    /// The local Library is available, but no hosted session is currently available.
    LocalOnlyGuest,
    /// A request is in flight for the current generation.
    Loading,
    /// The local workspace has a reusable anonymous hosted identity.
    AnonymousGuest(AccountSnapshot),
    /// The account is authenticated.
    SignedIn(AccountSnapshot),
    /// Local credential deletion is in progress. The identity is retained until it commits.
    SigningOut(AccountSnapshot),
    /// Local credential deletion failed, so the authenticated identity remains active.
    SignOutFailed {
        /// The identity whose local credential is still present.
        account: AccountSnapshot,
        /// The bounded reason local sign-out could not commit.
        error: SignOutError,
    },
}

/// Monotonic request identity used to ignore stale responses.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AccountRequestId(u64);

/// Where the session rests with no request in flight. The three local-only phases look alike
/// (`LocalOnlyGuest`) but admit different things: only `Unrestored` restores, and only `Expired`
/// asks the person to sign in again.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Settled {
    /// Nothing has been restored in this process yet.
    Unrestored,
    /// No hosted session: none stored, the service unavailable, or signed out.
    LocalOnly,
    /// The stored hosted credential was rejected. It is kept, and the person is asked to sign in.
    Expired,
    AnonymousGuest(AccountSnapshot),
    SignedIn(AccountSnapshot),
    SignOutFailed {
        account: AccountSnapshot,
        error: SignOutError,
    },
}

/// The session's phase: settled, or the one request in flight. A load carries the phase it
/// returns to when it is abandoned, so a failed or cancelled sign-in keeps the identity.
#[derive(Clone, Debug, Eq, PartialEq)]
enum AccountPhase {
    Settled(Settled),
    Loading {
        request: AccountRequestId,
        previous: Settled,
    },
    SigningOut {
        request: AccountRequestId,
        account: AccountSnapshot,
    },
}

/// Session state machine independent from GPUI and network executors.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountSession {
    phase: AccountPhase,
    next_request: u64,
}

impl Default for AccountSession {
    fn default() -> Self {
        Self {
            phase: AccountPhase::Settled(Settled::Unrestored),
            next_request: 0,
        }
    }
}

impl AccountSession {
    /// Returns the current safe UI state.
    #[must_use]
    pub fn state(&self) -> AccountSessionState {
        match &self.phase {
            AccountPhase::Settled(Settled::Unrestored | Settled::LocalOnly | Settled::Expired) => {
                AccountSessionState::LocalOnlyGuest
            }
            AccountPhase::Settled(Settled::AnonymousGuest(account)) => {
                AccountSessionState::AnonymousGuest(account.clone())
            }
            AccountPhase::Settled(Settled::SignedIn(account)) => {
                AccountSessionState::SignedIn(account.clone())
            }
            AccountPhase::Settled(Settled::SignOutFailed { account, error }) => {
                AccountSessionState::SignOutFailed {
                    account: account.clone(),
                    error: error.clone(),
                }
            }
            AccountPhase::Loading { .. } => AccountSessionState::Loading,
            AccountPhase::SigningOut { account, .. } => {
                AccountSessionState::SigningOut(account.clone())
            }
        }
    }

    /// Whether a request is in flight; no other account operation is admitted until it ends.
    #[must_use]
    pub const fn request_active(&self) -> bool {
        !matches!(self.phase, AccountPhase::Settled(_))
    }

    /// Whether the stored hosted credential was rejected and nothing has replaced it yet.
    #[must_use]
    pub const fn session_expired(&self) -> bool {
        matches!(self.phase, AccountPhase::Settled(Settled::Expired))
    }

    /// Settles the session as expired, as a restore whose stored credential was rejected does.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn expire_for_test(&mut self) {
        self.phase = AccountPhase::Settled(Settled::Expired);
    }

    const fn next_request(&mut self) -> AccountRequestId {
        self.next_request = self.next_request.saturating_add(1);
        AccountRequestId(self.next_request)
    }

    /// Starts restoring the stored session, once per process and only before anything else
    /// settled the session.
    pub fn begin_restore(&mut self) -> Option<AccountRequestId> {
        if self.phase != AccountPhase::Settled(Settled::Unrestored) {
            return None;
        }
        Some(self.begin_load())
    }

    /// Starts a sign-in from any settled phase, which it returns to if abandoned.
    pub fn begin_sign_in(&mut self) -> Option<AccountRequestId> {
        if self.request_active() {
            return None;
        }
        Some(self.begin_load())
    }

    fn begin_load(&mut self) -> AccountRequestId {
        let request = self.next_request();
        let AccountPhase::Settled(previous) =
            std::mem::replace(&mut self.phase, AccountPhase::Settled(Settled::Unrestored))
        else {
            unreachable!("a load is admitted only while settled");
        };
        self.phase = AccountPhase::Loading { request, previous };
        request
    }

    const fn is_loading(&self, request: AccountRequestId) -> bool {
        matches!(&self.phase, AccountPhase::Loading { request: current, .. } if current.0 == request.0)
    }

    /// Accepts a load's account only when it belongs to the current request.
    pub fn finish_load(
        &mut self,
        request: AccountRequestId,
        account: AuthenticatedAccount,
    ) -> bool {
        if !self.is_loading(request) {
            return false;
        }
        self.phase = AccountPhase::Settled(if account.is_anonymous {
            Settled::AnonymousGuest(account.snapshot)
        } else {
            Settled::SignedIn(account.snapshot)
        });
        true
    }

    /// Completes a restore with no hosted session; `expired` when the stored one was rejected.
    pub fn finish_local_only(&mut self, request: AccountRequestId, expired: bool) -> bool {
        if !self.is_loading(request) {
            return false;
        }
        self.phase = AccountPhase::Settled(if expired {
            Settled::Expired
        } else {
            Settled::LocalOnly
        });
        true
    }

    /// Ends a load that failed or was cancelled: the session returns to where it started.
    pub fn abandon_load(&mut self, request: AccountRequestId) -> bool {
        if !self.is_loading(request) {
            return false;
        }
        let AccountPhase::Loading { previous, .. } =
            std::mem::replace(&mut self.phase, AccountPhase::Settled(Settled::Unrestored))
        else {
            unreachable!("checked above");
        };
        self.phase = AccountPhase::Settled(previous);
        true
    }

    /// Starts sign-out only when an authenticated identity is available.
    ///
    /// The session remains associated with the account until local credential deletion succeeds.
    pub fn begin_sign_out(&mut self) -> Option<AccountRequestId> {
        let account = match &self.phase {
            AccountPhase::Settled(
                Settled::SignedIn(account) | Settled::SignOutFailed { account, .. },
            ) => account.clone(),
            _ => return None,
        };
        let request = self.next_request();
        self.phase = AccountPhase::SigningOut { request, account };
        Some(request)
    }

    /// Commits a completed sign-out only when it belongs to the current request.
    pub fn finish_sign_out(
        &mut self,
        request: AccountRequestId,
        result: Result<SignOutReport, SignOutError>,
    ) -> bool {
        let AccountPhase::SigningOut {
            request: current,
            account,
        } = &self.phase
        else {
            return false;
        };
        if *current != request {
            return false;
        }
        self.phase = AccountPhase::Settled(match result {
            Ok(_) => Settled::LocalOnly,
            Err(error) => Settled::SignOutFailed {
                account: account.clone(),
                error,
            },
        });
        true
    }
}

/// Whether the browser's sign-in page starts on signing in or on creating an account.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserAuthMode {
    /// Authenticate an existing account.
    SignIn,
    /// Create an account through the hosted browser UI.
    SignUp,
}

/// In-memory account ports shared by the account, session, and Settings tests.
#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    #[cfg(test)]
    use super::{
        AccountClient, AccountClientError, HostedIdentity, OAuthTokenKind, OAuthTokens,
        SecretString,
    };
    use super::{
        AccountSnapshot, AuthenticatedAccount, Credential, CredentialStore, CredentialStoreError,
    };
    use std::sync::{Mutex, MutexGuard, PoisonError};
    #[cfg(test)]
    use std::{
        collections::VecDeque,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn snapshot() -> AccountSnapshot {
        AccountSnapshot {
            id: "account_1".to_owned(),
            email: "person@example.com".to_owned(),
            display_name: "Person Example".to_owned(),
            image: None,
        }
    }

    /// An account holding a session token.
    #[must_use]
    pub fn account(token: &str, is_anonymous: bool) -> AuthenticatedAccount {
        AuthenticatedAccount {
            snapshot: snapshot(),
            credential: Credential::Session(token.into()),
            is_anonymous,
        }
    }

    #[cfg(test)]
    /// OAuth tokens whose access token expires `expires_at` seconds after the Unix epoch.
    pub(crate) fn oauth(access: &str, refresh: &str, expires_at: u64) -> OAuthTokens {
        OAuthTokens {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at,
        }
    }

    #[cfg(test)]
    /// An access token good for another hour.
    pub(crate) fn fresh_oauth(access: &str, refresh: &str) -> OAuthTokens {
        oauth(access, refresh, super::unix_now() + 3600)
    }

    #[cfg(test)]
    pub(crate) fn identity(is_anonymous: bool) -> HostedIdentity {
        HostedIdentity {
            snapshot: snapshot(),
            is_anonymous,
        }
    }

    pub struct FakeCredentials {
        pub(crate) token: Mutex<Result<Option<String>, CredentialStoreError>>,
        pub(crate) saved_tokens: Mutex<Vec<String>>,
        pub(crate) clear_result: Mutex<Result<(), CredentialStoreError>>,
        pub(crate) clear_count: Mutex<usize>,
    }

    impl Default for FakeCredentials {
        fn default() -> Self {
            Self {
                token: Mutex::new(Ok(None)),
                saved_tokens: Mutex::new(Vec::new()),
                clear_result: Mutex::new(Ok(())),
                clear_count: Mutex::new(0),
            }
        }
    }

    impl FakeCredentials {
        pub fn saves(&self) -> usize {
            lock(&self.saved_tokens).len()
        }

        /// The stored credential, decoded.
        pub fn credential(&self) -> Option<Credential> {
            lock(&self.token)
                .clone()
                .ok()
                .flatten()
                .and_then(|stored| Credential::from_stored(&stored).ok())
        }
    }

    impl CredentialStore for FakeCredentials {
        fn load(&self) -> Result<Option<String>, CredentialStoreError> {
            lock(&self.token).clone()
        }

        fn save(&self, token: &str) -> Result<(), CredentialStoreError> {
            *lock(&self.token) = Ok(Some(token.to_owned()));
            lock(&self.saved_tokens).push(token.to_owned());
            Ok(())
        }

        fn clear(&self) -> Result<(), CredentialStoreError> {
            *lock(&self.clear_count) += 1;
            let result = lock(&self.clear_result).clone();
            if result.is_ok() {
                *lock(&self.token) = Ok(None);
            }
            result
        }
    }

    #[cfg(test)]
    pub(crate) struct FakeClient {
        pub(crate) anonymous: Result<AuthenticatedAccount, AccountClientError>,
        /// Answers stored-session checks.
        pub(crate) current: Result<AuthenticatedAccount, AccountClientError>,
        pub(crate) sign_out: Result<(), AccountClientError>,
        pub(crate) signed_out_tokens: Mutex<Vec<String>>,
        /// Anonymous sign-ins and stored-session checks served.
        pub(crate) restores: AtomicUsize,
        /// Answers every refresh.
        pub(crate) refresh: Result<OAuthTokens, AccountClientError>,
        /// How long each refresh takes, so concurrent callers overlap.
        pub(crate) refresh_delay: Duration,
        /// Answers `userinfo` calls in order; once empty, every call succeeds as a person.
        pub(crate) userinfo: Mutex<VecDeque<Result<HostedIdentity, AccountClientError>>>,
        pub(crate) revoke: Result<(), AccountClientError>,
        /// Every OAuth call, in order: `refresh <token>`, `userinfo <token>`,
        /// `revoke <kind> <token>`.
        pub(crate) oauth_calls: Mutex<Vec<String>>,
    }

    #[cfg(test)]
    impl Default for FakeClient {
        fn default() -> Self {
            Self {
                anonymous: Ok(account("credential", true)),
                current: Ok(account("credential", false)),
                sign_out: Ok(()),
                signed_out_tokens: Mutex::new(Vec::new()),
                restores: AtomicUsize::new(0),
                refresh: Ok(fresh_oauth("access-2", "refresh-2")),
                refresh_delay: Duration::ZERO,
                userinfo: Mutex::new(VecDeque::new()),
                revoke: Ok(()),
                oauth_calls: Mutex::new(Vec::new()),
            }
        }
    }

    #[cfg(test)]
    impl FakeClient {
        pub(crate) fn oauth_calls(&self) -> Vec<String> {
            lock(&self.oauth_calls).clone()
        }
    }

    #[cfg(test)]
    impl AccountClient for FakeClient {
        fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError> {
            self.restores.fetch_add(1, Ordering::SeqCst);
            self.anonymous.clone()
        }

        fn current(&self, _: &str) -> Result<AuthenticatedAccount, AccountClientError> {
            self.restores.fetch_add(1, Ordering::SeqCst);
            self.current.clone()
        }

        fn sign_out(&self, token: &str) -> Result<(), AccountClientError> {
            lock(&self.signed_out_tokens).push(token.to_owned());
            self.sign_out.clone()
        }

        fn refresh(&self, refresh_token: &SecretString) -> Result<OAuthTokens, AccountClientError> {
            lock(&self.oauth_calls).push(format!("refresh {}", refresh_token.expose_secret()));
            std::thread::sleep(self.refresh_delay);
            self.refresh.clone()
        }

        fn userinfo(
            &self,
            access_token: &SecretString,
        ) -> Result<HostedIdentity, AccountClientError> {
            lock(&self.oauth_calls).push(format!("userinfo {}", access_token.expose_secret()));
            lock(&self.userinfo)
                .pop_front()
                .unwrap_or_else(|| Ok(identity(false)))
        }

        fn revoke(
            &self,
            token: &SecretString,
            kind: OAuthTokenKind,
        ) -> Result<(), AccountClientError> {
            let kind = match kind {
                OAuthTokenKind::Access => "access",
                OAuthTokenKind::Refresh => "refresh",
            };
            lock(&self.oauth_calls).push(format!("revoke {kind} {}", token.expose_secret()));
            self.revoke.clone()
        }
    }
}

#[cfg(test)]
#[path = "account_tests.rs"]
mod tests;
