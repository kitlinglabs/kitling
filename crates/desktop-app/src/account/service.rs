//! Credential and hosted-session lifecycle policy.
//!
//! These operations are synchronous so native hosts can choose their own executor. Callers must
//! run them away from their UI thread because both ports may block.

use thiserror::Error;

use std::sync::{Mutex, PoisonError};

use crate::account::{
    AccountClient, AccountClientError, AuthenticatedAccount, Credential, CredentialStore,
    CredentialStoreError, HostedIdentity, OAuthTokenKind, OAuthTokens, unix_now,
};

const REFRESH_MARGIN_SECS: u64 = 60;

/// Serializes every write of the stored credential in this process: refresh, sign-in and
/// sign-out. A refresh token is spent on first use
/// and replaying it revokes every token issued from it, so two callers must never send the same
/// one, and a sign-out must not race a refresh that would store tokens again.
static CREDENTIAL_ROTATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SignOutReport {
    credential_load_error: Option<CredentialStoreError>,
    remote_error: Option<AccountClientError>,
}

impl SignOutReport {
    #[must_use]
    pub const fn credential_load_error(&self) -> Option<&CredentialStoreError> {
        self.credential_load_error.as_ref()
    }

    #[must_use]
    pub const fn remote_error(&self) -> Option<&AccountClientError> {
        self.remote_error.as_ref()
    }
}

/// A sign-out that could not commit because the local credential was not deleted.
#[derive(Clone, Debug, Error, Eq, PartialEq)]
#[error("{clear}")]
pub struct SignOutError {
    clear: CredentialStoreError,
    credential_load: Option<CredentialStoreError>,
}

impl SignOutError {
    #[must_use]
    pub const fn new(
        clear_error: CredentialStoreError,
        credential_load_error: Option<CredentialStoreError>,
    ) -> Self {
        Self {
            clear: clear_error,
            credential_load: credential_load_error,
        }
    }

    #[must_use]
    pub const fn clear_error(&self) -> &CredentialStoreError {
        &self.clear
    }

    #[must_use]
    pub const fn credential_load_error(&self) -> Option<&CredentialStoreError> {
        self.credential_load.as_ref()
    }
}

/// Waits for a rotation still running, whose tokens would otherwise be stored over these.
pub fn store_account<C: CredentialStore + ?Sized>(
    account: AuthenticatedAccount,
    credential_store: &C,
) -> Result<AuthenticatedAccount, CredentialStoreError> {
    let _rotation = CREDENTIAL_ROTATION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    credential_store.save(&account.credential.to_stored())?;
    Ok(account)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RestoredSession {
    Account(AuthenticatedAccount),
    /// The rejected credential is retained, so the host can ask the person to sign in again.
    SessionExpired,
    /// A launch never creates a hosted guest, so the person stays local until a feature needs
    /// an account.
    NoAccount,
    Unavailable,
}

pub fn restore_session<C, S>(
    client: &C,
    credential_store: &S,
) -> Result<RestoredSession, CredentialStoreError>
where
    C: AccountClient + ?Sized,
    S: CredentialStore + ?Sized,
{
    let credential = load_credential(credential_store)?;
    restore_credential(client, credential_store, credential)
}

/// No anonymous guest is ever created, and OAuth tokens refresh at most once.
///
/// A rejected credential is kept, so a signed-in person is never silently downgraded. A rotated
/// token that cannot be stored is an error for a signed-in account; a guest, with nothing to act
/// on, keeps its session for this run.
pub fn restore_credential<C, S>(
    client: &C,
    credential_store: &S,
    credential: Option<Credential>,
) -> Result<RestoredSession, CredentialStoreError>
where
    C: AccountClient + ?Sized,
    S: CredentialStore + ?Sized,
{
    let Some(credential) = credential else {
        return Ok(RestoredSession::NoAccount);
    };
    match credential {
        Credential::Session(token) => match client.current(token.expose_secret()) {
            Ok(account) => {
                let loaded = Credential::Session(token);
                if account.credential != loaded {
                    let _rotation = CREDENTIAL_ROTATION
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    // Signed out or replaced while this restore ran; leave the store alone.
                    if load_credential(credential_store)? != Some(loaded) {
                        return Ok(RestoredSession::Unavailable);
                    }
                    if let Err(error) = credential_store.save(&account.credential.to_stored()) {
                        if !account.is_anonymous {
                            return Err(error);
                        }
                        tracing::warn!(%error, "could not store the guest session's rotated token");
                    }
                }
                Ok(RestoredSession::Account(account))
            }
            Err(AccountClientError::Unauthorized) => Ok(RestoredSession::SessionExpired),
            Err(_) => Ok(RestoredSession::Unavailable),
        },
        Credential::OAuth(tokens) => restore_oauth(client, credential_store, tokens),
    }
}

/// Reads and decodes the stored credential. On macOS this is a Keychain read, which can wait
/// on a system dialog for as long as the person leaves it open.
pub fn load_credential<S: CredentialStore + ?Sized>(
    credential_store: &S,
) -> Result<Option<Credential>, CredentialStoreError> {
    credential_store
        .load()?
        .map(|stored| Credential::from_stored(&stored))
        .transpose()
}

enum Refreshed {
    Tokens(OAuthTokens),
    Ended(RestoredSession),
}

fn restore_oauth<C, S>(
    client: &C,
    credential_store: &S,
    tokens: OAuthTokens,
) -> Result<RestoredSession, CredentialStoreError>
where
    C: AccountClient + ?Sized,
    S: CredentialStore + ?Sized,
{
    let expiring = tokens.expires_at <= unix_now().saturating_add(REFRESH_MARGIN_SECS);
    let tokens = if expiring {
        match refresh(client, credential_store, &tokens)? {
            Refreshed::Tokens(tokens) => tokens,
            Refreshed::Ended(restored) => return Ok(restored),
        }
    } else {
        tokens
    };
    match client.userinfo(&tokens.access_token) {
        // Revoked or expired early: refresh once, unless this restore already did.
        Err(AccountClientError::Unauthorized) if !expiring => {
            match refresh(client, credential_store, &tokens)? {
                Refreshed::Tokens(tokens) => Ok(oauth_restored(
                    client.userinfo(&tokens.access_token),
                    tokens,
                )),
                Refreshed::Ended(restored) => Ok(restored),
            }
        }
        identity => Ok(oauth_restored(identity, tokens)),
    }
}

fn oauth_restored(
    identity: Result<HostedIdentity, AccountClientError>,
    tokens: OAuthTokens,
) -> RestoredSession {
    match identity {
        Ok(identity) => RestoredSession::Account(AuthenticatedAccount {
            snapshot: identity.snapshot,
            credential: Credential::OAuth(tokens),
            is_anonymous: identity.is_anonymous,
        }),
        Err(AccountClientError::Unauthorized) => RestoredSession::SessionExpired,
        Err(_) => RestoredSession::Unavailable,
    }
}

/// Spends `tokens.refresh_token` for a new pair and stores the pair before anything uses it.
///
/// Holds [`CREDENTIAL_ROTATION`] and re-reads the store first: when another caller already
/// rotated the pair, its stored result is used instead of sending the spent refresh token again.
fn refresh<C, S>(
    client: &C,
    credential_store: &S,
    tokens: &OAuthTokens,
) -> Result<Refreshed, CredentialStoreError>
where
    C: AccountClient + ?Sized,
    S: CredentialStore + ?Sized,
{
    let _rotation = CREDENTIAL_ROTATION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    match load_credential(credential_store)? {
        Some(Credential::OAuth(stored)) if stored.refresh_token == tokens.refresh_token => {}
        Some(Credential::OAuth(rotated)) => return Ok(Refreshed::Tokens(rotated)),
        // Signed out or replaced while this restore ran; leave the store alone.
        _ => return Ok(Refreshed::Ended(RestoredSession::Unavailable)),
    }
    match client.refresh(&tokens.refresh_token) {
        Ok(rotated) => {
            credential_store.save(&Credential::OAuth(rotated.clone()).to_stored())?;
            Ok(Refreshed::Tokens(rotated))
        }
        Err(AccountClientError::Unauthorized) => {
            Ok(Refreshed::Ended(RestoredSession::SessionExpired))
        }
        Err(_) => Ok(Refreshed::Ended(RestoredSession::Unavailable)),
    }
}

/// Deletes the local credential, the commit point, before asking the service to revoke it.
///
/// Quitting while the service is slow to answer then never leaves the person signed in.
/// Revocation is best effort, so its failure is returned in the successful report and must not
/// put the session back into a signed-in state.
pub fn sign_out<C, S>(client: &C, credential_store: &S) -> Result<SignOutReport, SignOutError>
where
    C: AccountClient + ?Sized,
    S: CredentialStore + ?Sized,
{
    let rotation = CREDENTIAL_ROTATION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (credential, credential_load_error) = match load_credential(credential_store) {
        Ok(credential) => (credential, None),
        Err(error) => (None, Some(error)),
    };
    if let Err(clear_error) = credential_store.clear() {
        return Err(SignOutError::new(clear_error, credential_load_error));
    }
    drop(rotation);
    let remote_error = credential.and_then(|credential| revoke_remotely(client, &credential).err());
    Ok(SignOutReport {
        credential_load_error,
        remote_error,
    })
}

fn revoke_remotely<C: AccountClient + ?Sized>(
    client: &C,
    credential: &Credential,
) -> Result<(), AccountClientError> {
    match credential {
        Credential::Session(token) => client.sign_out(token.expose_secret()),
        // The access token first, so it stops working before its hour is up; then the refresh
        // token, which ends the grant. The other order fails: the server revokes a refresh
        // token's access tokens with it, then answers 400 for the access token.
        Credential::OAuth(tokens) => {
            let access = client.revoke(&tokens.access_token, OAuthTokenKind::Access);
            let refresh = client.revoke(&tokens.refresh_token, OAuthTokenKind::Refresh);
            access.and(refresh)
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, reason = "test fixtures")]
mod tests {
    use super::*;
    use crate::account::fakes::{
        FakeClient, FakeCredentials, account, fresh_oauth, identity, oauth,
    };
    use crate::account::{HostedIdentity, OAuthTokenKind, SecretString};
    use std::sync::Arc;

    #[test]
    fn startup_without_a_credential_stays_local_and_creates_no_guest() {
        let client = FakeClient {
            anonymous: Ok(account("anonymous-token", true)),
            ..FakeClient::default()
        };
        let store = FakeCredentials::default();

        assert_eq!(
            restore_session(&client, &store),
            Ok(RestoredSession::NoAccount)
        );
        assert_eq!(
            client.restores.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "no hosted guest is created at launch"
        );
        assert_eq!(*store.token.lock().expect("token lock"), Ok(None));
        assert_eq!(store.saves(), 0);
    }

    #[test]
    fn rotated_bearer_token_is_saved_during_startup_restore() {
        let client = FakeClient {
            current: Ok(account("rotated-token", false)),
            ..FakeClient::default()
        };
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("old-token".to_owned()));

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, &store) else {
            panic!("account should be present");
        };

        assert_eq!(
            restored.credential,
            Credential::Session("rotated-token".into())
        );
        assert_eq!(
            *store.saved_tokens.lock().expect("saved token lock"),
            vec!["rotated-token".to_owned()]
        );
    }

    #[test]
    fn expired_credential_is_reported_without_silently_creating_a_guest() {
        let client = FakeClient {
            anonymous: Ok(account("anonymous-token", true)),
            current: Err(AccountClientError::Unauthorized),
            ..FakeClient::default()
        };
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("signed-in-token".to_owned()));

        assert_eq!(
            restore_session(&client, &store),
            Ok(RestoredSession::SessionExpired)
        );
        assert_eq!(
            *store.token.lock().expect("token lock"),
            Ok(Some("signed-in-token".to_owned()))
        );
        assert_eq!(*store.clear_count.lock().expect("clear count lock"), 0);
        assert!(
            store
                .saved_tokens
                .lock()
                .expect("saved token lock")
                .is_empty()
        );
    }

    #[test]
    fn credential_load_failure_does_not_create_a_disposable_guest() {
        let client = FakeClient {
            anonymous: Ok(account("anonymous-token", true)),
            ..FakeClient::default()
        };
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Err(CredentialStoreError::Locked);

        assert_eq!(
            restore_session(&client, &store),
            Err(CredentialStoreError::Locked)
        );
        assert!(
            store
                .saved_tokens
                .lock()
                .expect("saved token lock")
                .is_empty()
        );
    }

    #[test]
    fn local_clear_commits_even_when_remote_revocation_fails() {
        let client = FakeClient {
            sign_out: Err(AccountClientError::Transport),
            ..FakeClient::default()
        };
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("stored-token".to_owned()));

        let report = sign_out(&client, &store).expect("local clear should commit");

        assert_eq!(report.remote_error(), Some(&AccountClientError::Transport));
        assert_eq!(*store.token.lock().expect("token lock"), Ok(None));
    }

    #[test]
    fn local_clear_failure_prevents_sign_out_commit() {
        let client = FakeClient::default();
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("stored-token".to_owned()));
        *store.clear_result.lock().expect("clear result lock") =
            Err(CredentialStoreError::AccessDenied);

        let error = sign_out(&client, &store).expect_err("local clear must be the commit point");

        assert_eq!(error.clear_error(), &CredentialStoreError::AccessDenied);
        assert_eq!(
            *store.token.lock().expect("token lock"),
            Ok(Some("stored-token".to_owned()))
        );
    }

    #[test]
    fn load_failure_is_reported_and_does_not_skip_local_clear() {
        let client = FakeClient::default();
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Err(CredentialStoreError::Locked);

        let report = sign_out(&client, &store).expect("clear should still commit");

        assert_eq!(
            report.credential_load_error(),
            Some(&CredentialStoreError::Locked)
        );
        assert_eq!(*store.clear_count.lock().expect("clear count lock"), 1);
        assert!(
            client
                .signed_out_tokens
                .lock()
                .expect("signed out tokens lock")
                .is_empty()
        );
    }

    #[test]
    fn a_legacy_session_token_is_still_checked_with_get_session() {
        let client = FakeClient::default();
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("credential".to_owned()));

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, &store) else {
            panic!("the legacy session should restore");
        };

        assert!(!restored.is_anonymous);
        assert_eq!(client.restores.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(client.oauth_calls().is_empty());
        assert_eq!(store.saves(), 0, "an unrotated session is not rewritten");
    }

    fn store_with(credential: &Credential) -> FakeCredentials {
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some(credential.to_stored()));
        store
    }

    #[test]
    fn a_fresh_access_token_restores_with_userinfo_alone() {
        let client = FakeClient::default();
        let tokens = fresh_oauth("access-1", "refresh-1");
        let store = store_with(&Credential::OAuth(tokens.clone()));

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, &store) else {
            panic!("the OAuth account should restore");
        };

        assert_eq!(restored.credential, Credential::OAuth(tokens));
        assert_eq!(client.oauth_calls(), vec!["userinfo access-1"]);
        assert_eq!(store.saves(), 0);
    }

    #[test]
    fn userinfo_says_whether_the_oauth_account_is_a_guest() {
        let client = FakeClient {
            userinfo: std::sync::Mutex::new([Ok(identity(true))].into()),
            ..FakeClient::default()
        };
        let store = store_with(&Credential::OAuth(fresh_oauth("access-1", "refresh-1")));

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, &store) else {
            panic!("the OAuth guest should restore");
        };
        assert!(restored.is_anonymous);
    }

    struct StoreWatchingClient {
        inner: FakeClient,
        store: Arc<FakeCredentials>,
        stored_at_userinfo: std::sync::Mutex<Vec<Option<Credential>>>,
        stored_at_revoke: std::sync::Mutex<Vec<Option<Credential>>>,
    }

    impl StoreWatchingClient {
        fn new(inner: FakeClient, store: &Arc<FakeCredentials>) -> Self {
            Self {
                inner,
                store: Arc::clone(store),
                stored_at_userinfo: std::sync::Mutex::default(),
                stored_at_revoke: std::sync::Mutex::default(),
            }
        }
    }

    impl AccountClient for StoreWatchingClient {
        fn sign_in_anonymous(&self) -> Result<AuthenticatedAccount, AccountClientError> {
            self.inner.sign_in_anonymous()
        }
        fn current(&self, token: &str) -> Result<AuthenticatedAccount, AccountClientError> {
            self.inner.current(token)
        }
        fn sign_out(&self, token: &str) -> Result<(), AccountClientError> {
            self.inner.sign_out(token)
        }
        fn refresh(&self, token: &SecretString) -> Result<OAuthTokens, AccountClientError> {
            self.inner.refresh(token)
        }
        fn userinfo(&self, token: &SecretString) -> Result<HostedIdentity, AccountClientError> {
            self.stored_at_userinfo
                .lock()
                .expect("stored lock")
                .push(self.store.credential());
            self.inner.userinfo(token)
        }
        fn revoke(
            &self,
            token: &SecretString,
            kind: OAuthTokenKind,
        ) -> Result<(), AccountClientError> {
            self.stored_at_revoke
                .lock()
                .expect("stored lock")
                .push(self.store.credential());
            self.inner.revoke(token, kind)
        }
    }

    #[test]
    fn an_expiring_access_token_is_refreshed_once_and_the_new_pair_stored_before_use() {
        let rotated = fresh_oauth("access-2", "refresh-2");
        let store = Arc::new(store_with(&Credential::OAuth(oauth(
            "access-1",
            "refresh-1",
            unix_now() + 10,
        ))));
        let client = StoreWatchingClient::new(
            FakeClient {
                refresh: Ok(rotated.clone()),
                ..FakeClient::default()
            },
            &store,
        );

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, store.as_ref())
        else {
            panic!("the refreshed account should restore");
        };

        assert_eq!(restored.credential, Credential::OAuth(rotated.clone()));
        assert_eq!(
            client.inner.oauth_calls(),
            vec!["refresh refresh-1", "userinfo access-2"]
        );
        assert_eq!(
            *client.stored_at_userinfo.lock().expect("stored lock"),
            vec![Some(Credential::OAuth(rotated))],
            "the rotated pair was not stored before it was used"
        );
    }

    #[test]
    fn a_rejected_access_token_is_refreshed_once_then_checked_again() {
        // Built once: `fresh_oauth` reads the clock, so a second copy can expire a second later.
        let rotated = fresh_oauth("access-2", "refresh-2");
        let client = FakeClient {
            refresh: Ok(rotated.clone()),
            userinfo: std::sync::Mutex::new(
                [Err(AccountClientError::Unauthorized), Ok(identity(false))].into(),
            ),
            ..FakeClient::default()
        };
        let store = store_with(&Credential::OAuth(fresh_oauth("access-1", "refresh-1")));

        let Ok(RestoredSession::Account(restored)) = restore_session(&client, &store) else {
            panic!("the refreshed account should restore");
        };

        assert_eq!(restored.credential, Credential::OAuth(rotated.clone()));
        assert_eq!(
            client.oauth_calls(),
            vec![
                "userinfo access-1",
                "refresh refresh-1",
                "userinfo access-2"
            ]
        );
        assert_eq!(store.credential(), Some(Credential::OAuth(rotated)));
    }

    #[test]
    fn a_refresh_token_that_is_no_longer_accepted_expires_the_session_and_keeps_it() {
        let client = FakeClient {
            refresh: Err(AccountClientError::Unauthorized),
            ..FakeClient::default()
        };
        let stored = Credential::OAuth(oauth("access-1", "refresh-1", 0));
        let store = store_with(&stored);

        assert_eq!(
            restore_session(&client, &store),
            Ok(RestoredSession::SessionExpired)
        );
        assert_eq!(client.oauth_calls(), vec!["refresh refresh-1"]);
        assert_eq!(store.credential(), Some(stored));
    }

    #[test]
    fn a_second_rejection_after_refreshing_expires_the_session() {
        let client = FakeClient {
            userinfo: std::sync::Mutex::new(
                [
                    Err(AccountClientError::Unauthorized),
                    Err(AccountClientError::Unauthorized),
                ]
                .into(),
            ),
            ..FakeClient::default()
        };
        let store = store_with(&Credential::OAuth(fresh_oauth("access-1", "refresh-1")));

        assert_eq!(
            restore_session(&client, &store),
            Ok(RestoredSession::SessionExpired)
        );
        assert_eq!(client.oauth_calls().len(), 3, "refreshed only once");
    }

    #[test]
    fn an_unreachable_service_during_refresh_keeps_the_session_for_later() {
        let client = FakeClient {
            refresh: Err(AccountClientError::Transport),
            ..FakeClient::default()
        };
        let stored = Credential::OAuth(oauth("access-1", "refresh-1", 0));
        let store = store_with(&stored);

        assert_eq!(
            restore_session(&client, &store),
            Ok(RestoredSession::Unavailable)
        );
        assert_eq!(store.credential(), Some(stored));
    }

    #[test]
    fn concurrent_restores_never_send_the_same_refresh_token_twice() {
        let client = Arc::new(FakeClient {
            during_refresh: Some(Box::new(|| {
                assert!(
                    matches!(
                        CREDENTIAL_ROTATION.try_lock(),
                        Err(std::sync::TryLockError::WouldBlock)
                    ),
                    "a refresh ran outside the credential rotation lock"
                );
            })),
            ..FakeClient::default()
        });
        let stale = Credential::OAuth(oauth("access-1", "refresh-1", 0));
        let store = Arc::new(store_with(&stale));
        // Both restores hold the same loaded credential before either refreshes, so the second
        // to take the lock must re-read the store instead of spending `refresh-1` again.
        let ready = Arc::new(std::sync::Barrier::new(2));
        let restores: Vec<_> = (0..2)
            .map(|_| {
                let (client, store, ready) =
                    (Arc::clone(&client), Arc::clone(&store), Arc::clone(&ready));
                let stale = stale.clone();
                std::thread::spawn(move || {
                    ready.wait();
                    restore_credential(client.as_ref(), store.as_ref(), Some(stale))
                })
            })
            .collect();
        for restore in restores {
            let result = restore.join().expect("restore thread");
            assert!(
                matches!(result, Ok(RestoredSession::Account(_))),
                "{result:?}"
            );
        }

        let refreshes: Vec<_> = client
            .oauth_calls()
            .into_iter()
            .filter(|call| call.starts_with("refresh"))
            .collect();
        assert_eq!(refreshes, vec!["refresh refresh-1"]);
    }

    #[test]
    fn a_sign_in_during_an_abandoned_refresh_is_the_one_kept() {
        let store = Arc::new(store_with(&Credential::OAuth(oauth(
            "access-1",
            "refresh-1",
            0,
        ))));
        let signing_in = Arc::new(std::sync::Mutex::new(None));
        let client = FakeClient {
            during_refresh: Some(Box::new({
                let (store, signing_in) = (Arc::clone(&store), Arc::clone(&signing_in));
                move || {
                    let store = Arc::clone(&store);
                    let (started, wait) = std::sync::mpsc::channel();
                    *signing_in.lock().expect("lock") = Some(std::thread::spawn(move || {
                        let _ = started.send(());
                        store_account(account("new-sign-in", false), store.as_ref())
                    }));
                    let _ = wait.recv();
                }
            })),
            ..FakeClient::default()
        };

        let _abandoned = restore_session(&client, store.as_ref());
        let sign_in = signing_in.lock().expect("lock").take().expect("signed in");
        assert!(sign_in.join().expect("sign-in thread").is_ok());
        assert_eq!(
            store.credential(),
            Some(Credential::Session("new-sign-in".into()))
        );
    }

    #[test]
    fn a_rotated_session_token_never_replaces_a_newer_sign_in() {
        let client = FakeClient {
            current: Ok(account("rotated-token", false)),
            ..FakeClient::default()
        };
        let newer = Credential::Session("new-sign-in".into());
        let store = store_with(&newer);

        assert_eq!(
            restore_credential(&client, &store, Some(Credential::Session("old".into()))),
            Ok(RestoredSession::Unavailable)
        );
        assert_eq!(store.credential(), Some(newer));
    }

    #[test]
    fn signing_out_forgets_the_credential_before_asking_the_service() {
        let store = Arc::new(store_with(&Credential::OAuth(fresh_oauth(
            "access-1",
            "refresh-1",
        ))));
        let client = StoreWatchingClient::new(FakeClient::default(), &store);

        sign_out(&client, store.as_ref()).expect("sign-out should commit");

        assert_eq!(
            *client.stored_at_revoke.lock().expect("stored lock"),
            [None, None]
        );
    }

    #[test]
    fn oauth_sign_out_clears_and_revokes_both_tokens() {
        let client = FakeClient::default();
        let store = store_with(&Credential::OAuth(fresh_oauth("access-1", "refresh-1")));

        let report = sign_out(&client, &store).expect("sign-out should commit");

        assert_eq!(report.remote_error(), None);
        assert_eq!(
            client.oauth_calls(),
            // Access first: the real server revokes a refresh token's access tokens with it and
            // then answers 400 for the access token, which would report a false failure.
            vec!["revoke access access-1", "revoke refresh refresh-1"]
        );
        assert_eq!(*store.token.lock().expect("token lock"), Ok(None));
        assert!(client.signed_out_tokens.lock().expect("lock").is_empty());
    }

    #[test]
    fn oauth_sign_out_clears_locally_even_when_revocation_fails() {
        let client = FakeClient {
            revoke: Err(AccountClientError::Transport),
            ..FakeClient::default()
        };
        let store = store_with(&Credential::OAuth(fresh_oauth("access-1", "refresh-1")));

        let report = sign_out(&client, &store).expect("local clear should commit");

        assert_eq!(report.remote_error(), Some(&AccountClientError::Transport));
        assert_eq!(*store.token.lock().expect("token lock"), Ok(None));
        assert_eq!(client.oauth_calls().len(), 2);
    }

    #[test]
    fn a_legacy_session_signs_out_with_the_session_sign_out() {
        let client = FakeClient::default();
        let store = FakeCredentials::default();
        *store.token.lock().expect("token lock") = Ok(Some("legacy-token".to_owned()));

        sign_out(&client, &store).expect("sign-out should commit");

        assert_eq!(
            *client.signed_out_tokens.lock().expect("lock"),
            vec!["legacy-token".to_owned()]
        );
        assert!(client.oauth_calls().is_empty());
    }
}
