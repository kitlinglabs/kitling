//! Hosted account contracts and local session coordination for Kitling.
//!
//! Account identity is deliberately separate from the Library aggregate. The session state only
//! contains the bounded account snapshot; bearer credentials are owned by a platform credential
//! store and never become part of a Library snapshot or portable package.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub mod service;

use service::{SignOutError, SignOutReport};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AccountSnapshot {
    pub id: String,
    pub email: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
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
    #[must_use]
    pub fn expose_secret(&self) -> &str {
        &self.0
    }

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OAuthTokens {
    pub access_token: SecretString,
    pub refresh_token: SecretString,
    pub expires_at: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OAuthTokenKind {
    Access,
    Refresh,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Credential {
    Session(SecretString),
    OAuth(OAuthTokens),
}

#[derive(Deserialize, Serialize)]
struct StoredOAuth {
    kind: String,
    access_token: String,
    refresh_token: String,
    expires_at: u64,
}

const STORED_OAUTH_KIND: &str = "oauth";

impl Credential {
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

#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostedIdentity {
    pub snapshot: AccountSnapshot,
    pub is_anonymous: bool,
}

/// A successful authentication result. The credential must be handed directly to a
/// [`CredentialStore`] and must not be placed into an [`AccountSession`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AuthenticatedAccount {
    pub snapshot: AccountSnapshot,
    pub credential: Credential,
    pub is_anonymous: bool,
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum AccountClientError {
    #[error("The account service could not be reached.")]
    Transport,
    #[error("Your hosted session has expired.")]
    Unauthorized,
    #[error("Sign-in was cancelled.")]
    AuthCanceled,
    #[error("Sign-in timed out. Try again.")]
    AuthTimedOut,
    #[error("Sign-in didn't finish. Try again.")]
    AuthFailed,
    #[error("The browser could not be opened for account authentication.")]
    BrowserUnavailable,
    #[error("The account service returned an invalid response.")]
    InvalidResponse,
    #[error("The account service is temporarily unavailable.")]
    ServiceUnavailable,
    #[error("The account service URL is not a secure HTTPS address.")]
    InsecureServiceUrl,
}

#[derive(Clone, Debug, Error, Eq, PartialEq)]
pub enum CredentialStoreError {
    #[error("Credential-store access was cancelled.")]
    Canceled,
    #[error("Kitling was denied access to the stored account credential.")]
    AccessDenied,
    #[error("Unlock the credential store to continue.")]
    Locked,
    #[error("The platform credential store is unavailable.")]
    Unavailable,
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
    wake: std::sync::Mutex<Option<CancelWaker>>,
}

impl BrowserAuthCancel {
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

pub trait CredentialStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, CredentialStoreError>;

    fn save(&self, token: &str) -> Result<(), CredentialStoreError>;

    fn clear(&self) -> Result<(), CredentialStoreError>;
}

pub trait AccountClient: Send + Sync {
    fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError>;

    fn current(&self, token: &str) -> Result<AuthenticatedAccount, AccountClientError>;

    fn sign_out(&self, token: &str) -> Result<(), AccountClientError>;

    fn refresh(&self, refresh_token: &SecretString) -> Result<OAuthTokens, AccountClientError>;

    fn userinfo(&self, access_token: &SecretString) -> Result<HostedIdentity, AccountClientError>;

    fn revoke(&self, token: &SecretString, kind: OAuthTokenKind) -> Result<(), AccountClientError>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AccountSessionState {
    LocalOnlyGuest,
    Loading,
    AnonymousGuest(AccountSnapshot),
    SignedIn(AccountSnapshot),
    SigningOut(AccountSnapshot),
    SignOutFailed {
        account: AccountSnapshot,
        error: SignOutError,
    },
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct AccountRequestId(u64);

#[derive(Clone, Debug, Eq, PartialEq)]
enum Settled {
    Unrestored,
    LocalOnly,
    Expired,
    AnonymousGuest(AccountSnapshot),
    SignedIn(AccountSnapshot),
    SignOutFailed {
        account: AccountSnapshot,
        error: SignOutError,
    },
}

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

    #[must_use]
    pub const fn request_active(&self) -> bool {
        !matches!(self.phase, AccountPhase::Settled(_))
    }

    #[must_use]
    pub const fn session_expired(&self) -> bool {
        matches!(self.phase, AccountPhase::Settled(Settled::Expired))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn expire_for_test(&mut self) {
        self.phase = AccountPhase::Settled(Settled::Expired);
    }

    const fn next_request(&mut self) -> AccountRequestId {
        self.next_request = self.next_request.saturating_add(1);
        AccountRequestId(self.next_request)
    }

    pub fn begin_restore(&mut self) -> Option<AccountRequestId> {
        if self.phase != AccountPhase::Settled(Settled::Unrestored) {
            return None;
        }
        Some(self.begin_load())
    }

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserAuthMode {
    SignIn,
    SignUp,
}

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

    #[must_use]
    pub fn account(token: &str, is_anonymous: bool) -> AuthenticatedAccount {
        AuthenticatedAccount {
            snapshot: snapshot(),
            credential: Credential::Session(token.into()),
            is_anonymous,
        }
    }

    #[cfg(test)]
    pub(crate) fn oauth(access: &str, refresh: &str, expires_at: u64) -> OAuthTokens {
        OAuthTokens {
            access_token: access.into(),
            refresh_token: refresh.into(),
            expires_at,
        }
    }

    #[cfg(test)]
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
        pub(crate) current: Result<AuthenticatedAccount, AccountClientError>,
        pub(crate) sign_out: Result<(), AccountClientError>,
        pub(crate) signed_out_tokens: Mutex<Vec<String>>,
        pub(crate) restores: AtomicUsize,
        pub(crate) refresh: Result<OAuthTokens, AccountClientError>,
        /// Runs inside `refresh`, after the call is recorded.
        pub(crate) during_refresh: Option<Box<dyn Fn() + Send + Sync>>,
        pub(crate) userinfo: Mutex<VecDeque<Result<HostedIdentity, AccountClientError>>>,
        pub(crate) revoke: Result<(), AccountClientError>,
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
                during_refresh: None,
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
            if let Some(during_refresh) = &self.during_refresh {
                during_refresh();
            }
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
