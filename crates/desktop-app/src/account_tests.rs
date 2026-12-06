use super::*;

fn snapshot() -> AccountSnapshot {
    fakes::snapshot()
}

fn account(is_anonymous: bool) -> AuthenticatedAccount {
    fakes::account("token", is_anonymous)
}

fn signed_in() -> AccountSession {
    let mut session = AccountSession::default();
    let load = session
        .begin_restore()
        .unwrap_or_else(|| panic!("a new session restores"));
    assert!(session.finish_load(load, account(false)));
    session
}

#[test]
fn authenticated_account_debug_redacts_every_token() {
    for credential in [
        Credential::Session("super-secret-bearer".into()),
        Credential::OAuth(fakes::oauth(
            "super-secret-bearer",
            "super-secret-refresh",
            1,
        )),
    ] {
        let account = AuthenticatedAccount {
            credential,
            ..account(false)
        };
        let rendered = format!("{account:?}");
        assert!(!rendered.contains("super-secret"), "{rendered}");
        assert!(rendered.contains("<redacted>"));
    }
}

#[test]
fn a_bare_stored_token_from_an_earlier_build_loads_as_a_session() {
    assert_eq!(
        Credential::from_stored("legacy-session-token"),
        Ok(Credential::Session("legacy-session-token".into()))
    );
    assert_eq!(
        Credential::Session("guest-token".into()).to_stored(),
        "guest-token",
        "a session token is still stored bare, as earlier builds read it"
    );
    assert_eq!(
        Credential::from_stored(""),
        Err(CredentialStoreError::Invalid)
    );
}

proptest::proptest! {
    #[test]
    fn a_credential_round_trips_through_its_stored_form(
        session in "[^{].*",
        access in ".+",
        refresh in ".+",
        expires_at: u64,
    ) {
        for credential in [
            Credential::Session(session.as_str().into()),
            Credential::OAuth(OAuthTokens {
                access_token: access.as_str().into(),
                refresh_token: refresh.as_str().into(),
                expires_at,
            }),
        ] {
            proptest::prop_assert_eq!(
                Credential::from_stored(&credential.to_stored()),
                Ok(credential)
            );
        }
    }
}

#[test]
fn a_malformed_stored_credential_is_refused() {
    for malformed in [
        "{",
        r#"{"kind":"other","access_token":"a","refresh_token":"r","expires_at":1}"#,
        r#"{"kind":"oauth","access_token":"","refresh_token":"r","expires_at":1}"#,
    ] {
        assert_eq!(
            Credential::from_stored(malformed),
            Err(CredentialStoreError::Invalid),
            "{malformed}"
        );
    }
}

#[test]
fn one_request_at_a_time_and_a_stale_answer_changes_nothing() {
    let mut session = AccountSession::default();
    let first = session
        .begin_restore()
        .unwrap_or_else(|| panic!("a new session restores"));
    assert!(session.begin_sign_in().is_none());
    assert!(session.begin_restore().is_none());
    assert!(session.finish_local_only(first, false));
    let second = session
        .begin_sign_in()
        .unwrap_or_else(|| panic!("a settled session signs in"));
    assert!(!session.finish_load(first, account(false)));
    assert_eq!(session.state(), AccountSessionState::Loading);
    assert!(session.finish_load(second, account(false)));
    assert!(matches!(session.state(), AccountSessionState::SignedIn(_)));
}

#[test]
fn restore_runs_only_before_anything_settled_the_session() {
    let mut session = signed_in();
    assert!(session.begin_restore().is_none());
    let mut session = AccountSession::default();
    let sign_in = session
        .begin_sign_in()
        .unwrap_or_else(|| panic!("a settled session signs in"));
    assert!(session.abandon_load(sign_in));
    assert!(session.begin_restore().is_some());
}

#[test]
fn signing_out_waits_for_local_credential_deletion() {
    let mut session = signed_in();
    let request = session
        .begin_sign_out()
        .unwrap_or_else(|| panic!("signed-in account can sign out"));

    assert!(matches!(
        session.state(),
        AccountSessionState::SigningOut(_)
    ));
    assert!(session.begin_sign_in().is_none());
    assert!(session.finish_sign_out(request, Ok(SignOutReport::default())));
    assert_eq!(session.state(), AccountSessionState::LocalOnlyGuest);
    assert!(!session.session_expired());
}

#[test]
fn failed_sign_out_preserves_identity_and_can_be_retried() {
    let mut session = signed_in();
    let request = session
        .begin_sign_out()
        .unwrap_or_else(|| panic!("signed-in account can sign out"));
    let error = SignOutError::new(CredentialStoreError::Locked, None, None);

    assert!(session.finish_sign_out(request, Err(error.clone())));
    assert_eq!(
        session.state(),
        AccountSessionState::SignOutFailed {
            account: snapshot(),
            error,
        }
    );
    let retry = session.begin_sign_out();
    assert!(retry.is_some());
    assert!(!session.finish_sign_out(request, Ok(SignOutReport::default())));
}

#[test]
fn anonymous_success_and_local_only_fallback_are_distinct_guest_states() {
    let mut session = AccountSession::default();
    let request = session
        .begin_restore()
        .unwrap_or_else(|| panic!("a new session restores"));
    assert!(session.finish_load(request, account(true)));
    assert!(matches!(
        session.state(),
        AccountSessionState::AnonymousGuest(_)
    ));

    let mut session = AccountSession::default();
    let request = session
        .begin_restore()
        .unwrap_or_else(|| panic!("a new session restores"));
    assert!(session.finish_local_only(request, true));
    assert_eq!(session.state(), AccountSessionState::LocalOnlyGuest);
    assert!(session.session_expired());
}

#[test]
fn an_abandoned_sign_in_restores_the_active_account() {
    let mut session = signed_in();
    let previous = session.state();
    let request = session
        .begin_sign_in()
        .unwrap_or_else(|| panic!("a settled session signs in"));

    assert!(session.abandon_load(request));
    assert_eq!(session.state(), previous);
    assert!(!session.abandon_load(request));
}
