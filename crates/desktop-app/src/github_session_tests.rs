use super::*;
use crate::github_connection::PluginLayout;
use crate::github_connection::tests::{FakeGitHub, MemoryStore, repository, tokens};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Opened(Mutex<Vec<String>>);

fn session(github: FakeGitHub, store: &Arc<MemoryStore>, opened: &Arc<Opened>) -> GitHubSession {
    let opened = opened.clone();
    GitHubSession::new(
        Some(Arc::new(github)),
        store.clone(),
        Arc::new(move |url: &str| {
            opened
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(url.to_owned());
            true
        }),
    )
}

fn opened() -> Arc<Opened> {
    Arc::new(Opened(Mutex::default()))
}

fn granted() -> FakeGitHub {
    let github = FakeGitHub {
        repositories: vec![repository(
            "acme",
            "agent-plugins",
            PluginLayout::Marketplace,
            "2026-11-10T00:00:00Z",
        )],
        ..FakeGitHub::default()
    };
    github
        .polls
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .extend([
            Ok(TokenPoll::Pending),
            Ok(TokenPoll::Granted(tokens("ghu_new", None, Some("ghr_new")))),
        ]);
    github
}

fn wait_for_polls(cx: &gpui::TestAppContext, polls: u64) {
    for _ in 0..polls {
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn without_a_github_app_nothing_is_offered(cx: &mut gpui::TestAppContext) {
    let session = cx.new(|_| {
        GitHubSession::new(
            None,
            Arc::new(MemoryStore::default()),
            Arc::new(|_: &str| true),
        )
    });
    session.update(cx, |session, cx| {
        session.load(cx);
        session.connect(cx);
        assert_eq!(session.state(), &GitHubState::Unavailable);
    });
}

#[gpui::test]
fn the_stored_connection_decides_where_it_starts(cx: &mut gpui::TestAppContext) {
    let empty = Arc::new(MemoryStore::default());
    let disconnected = cx.new(|_| session(FakeGitHub::default(), &empty, &opened()));
    disconnected.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    disconnected.read_with(cx, |session, _| {
        assert_eq!(session.state(), &GitHubState::Disconnected);
    });

    let store = Arc::new(MemoryStore::holding(&tokens("ghu", None, None)));
    let connected = cx.new(|_| session(granted(), &store, &opened()));
    connected.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    connected.read_with(cx, |session, _| match session.state() {
        GitHubState::Connected(found) => {
            assert_eq!(found.login, "adamf");
            assert_eq!(found.repositories.len(), 1);
        }
        other => panic!("expected connected, got {other:?}"),
    });
}

#[gpui::test]
fn the_device_flow_signs_in_and_finds_plugins(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::default());
    let browser = opened();
    let session = cx.new(|_| session(granted(), &store, &browser));
    session.update(cx, GitHubSession::connect);
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        assert_eq!(
            session.state(),
            &GitHubState::AwaitingApproval {
                user_code: "WDJB-MJHT".to_owned(),
                opened: false
            }
        );
        session.copy_and_open(cx);
        assert!(matches!(
            session.state(),
            GitHubState::AwaitingApproval { opened: true, .. }
        ));
    });
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("WDJB-MJHT".to_owned())
    );
    assert_eq!(
        *browser
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        ["https://github.com/login/device"]
    );
    wait_for_polls(cx, 2);
    session.read_with(cx, |session, _| {
        assert!(matches!(session.state(), GitHubState::Connected(_)));
    });
    assert_eq!(
        store.tokens().map(|stored| stored.access_token),
        Some("ghu_new".into())
    );
}

#[gpui::test]
fn declining_or_letting_the_code_expire_says_so(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::default());
    let declined = FakeGitHub::default();
    declined
        .polls
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_back(Ok(TokenPoll::Denied));
    let session_declined = cx.new(|_| session(declined, &store, &opened()));
    session_declined.update(cx, GitHubSession::connect);
    wait_for_polls(cx, 2);
    session_declined.read_with(cx, |session, _| {
        assert_eq!(
            session.state(),
            &GitHubState::Failed(GitHubFailure::Declined)
        );
    });

    let short = FakeGitHub {
        device_code: Ok(DeviceAuthorization {
            expires_in: 10,
            ..FakeGitHub::default()
                .device_code
                .unwrap_or_else(|error| panic!("{error}"))
        }),
        ..FakeGitHub::default()
    };
    let session_expired = cx.new(|_| session(short, &store, &opened()));
    session_expired.update(cx, GitHubSession::connect);
    wait_for_polls(cx, 4);
    session_expired.read_with(cx, |session, _| {
        assert_eq!(
            session.state(),
            &GitHubState::Failed(GitHubFailure::CodeExpired)
        );
    });
    assert!(store.is_empty(), "nothing is stored without approval");
}

#[gpui::test]
fn trying_a_failed_sign_in_again_asks_for_a_new_code(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::default());
    let offline = FakeGitHub {
        device_code: Err(GitHubError::Offline),
        ..FakeGitHub::default()
    };
    let session = cx.new(|_| session(offline, &store, &opened()));
    session.update(cx, GitHubSession::connect);
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        assert_eq!(
            session.state(),
            &GitHubState::Failed(GitHubFailure::Offline)
        );
        session.try_again(cx);
        assert_eq!(session.state(), &GitHubState::RequestingCode);
    });
}

#[gpui::test]
fn a_network_drop_while_approving_keeps_the_code(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::default());
    let github = granted();
    github
        .polls
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_front(Err(GitHubError::Offline));
    let session = cx.new(|_| session(github, &store, &opened()));
    session.update(cx, GitHubSession::connect);
    cx.run_until_parked();
    wait_for_polls(cx, 1);
    session.read_with(cx, |session, _| {
        assert!(matches!(
            session.state(),
            GitHubState::AwaitingApproval { .. }
        ));
    });
    wait_for_polls(cx, 2);
    session.read_with(cx, |session, _| {
        assert!(matches!(session.state(), GitHubState::Connected(_)));
    });
}

#[gpui::test]
fn cancel_stops_the_sign_in(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::default());
    let session = cx.new(|_| session(granted(), &store, &opened()));
    session.update(cx, GitHubSession::connect);
    cx.run_until_parked();
    session.update(cx, GitHubSession::cancel);
    wait_for_polls(cx, 3);
    session.read_with(cx, |session, _| {
        assert_eq!(session.state(), &GitHubState::Disconnected);
    });
    assert!(store.is_empty(), "a cancelled sign-in never stores tokens");
}

#[gpui::test]
fn coming_back_from_choosing_organizations_looks_again(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::holding(&tokens("ghu", None, None)));
    let browser = opened();
    let session = cx.new(|_| session(granted(), &store, &browser));
    session.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    let searches = Arc::new(AtomicUsize::new(0));
    let counter = searches.clone();
    let _watch = cx.update(|cx| {
        cx.observe(&session, move |session, cx| {
            if matches!(session.read(cx).state(), GitHubState::Searching { .. }) {
                counter.fetch_add(1, Ordering::SeqCst);
            }
        })
    });
    session.update(cx, |session, cx| {
        session.window_activated(cx);
        session.choose_organizations(cx);
        session.window_activated(cx);
        session.window_activated(cx);
    });
    cx.run_until_parked();
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    assert_eq!(
        browser
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["https://github.com/apps/kitling/installations/select_target"]
    );
}

#[gpui::test]
fn disconnect_removes_the_tokens(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::holding(&tokens("ghu", None, None)));
    let session = cx.new(|_| session(granted(), &store, &opened()));
    session.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    session.update(cx, |session, cx| session.disconnect(cx));
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(session.state(), &GitHubState::Disconnected);
    });
    assert!(store.is_empty());
}

#[gpui::test]
fn a_revoked_grant_reads_as_access_ended(cx: &mut gpui::TestAppContext) {
    let store = Arc::new(MemoryStore::holding(&tokens("ghu", None, None)));
    let revoked = FakeGitHub {
        login: Err(GitHubError::Unauthorized),
        ..FakeGitHub::default()
    };
    let session = cx.new(|_| session(revoked, &store, &opened()));
    session.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    session.read_with(cx, |session, _| {
        assert_eq!(
            session.state(),
            &GitHubState::Failed(GitHubFailure::AccessEnded)
        );
    });
    assert!(store.is_empty());
}

#[gpui::test]
fn a_keychain_refusal_is_named_as_such_rather_than_blamed_on_github(cx: &mut gpui::TestAppContext) {
    struct Refusing;
    impl CredentialStore for Refusing {
        fn load(&self) -> Result<Option<String>, crate::account::CredentialStoreError> {
            Err(crate::account::CredentialStoreError::AccessDenied)
        }
        fn save(&self, _: &str) -> Result<(), crate::account::CredentialStoreError> {
            Err(crate::account::CredentialStoreError::AccessDenied)
        }
        fn clear(&self) -> Result<(), crate::account::CredentialStoreError> {
            Ok(())
        }
    }
    let session = cx.new(|_| {
        GitHubSession::new(
            Some(Arc::new(FakeGitHub::default())),
            Arc::new(Refusing),
            Arc::new(|_: &str| true),
        )
    });
    session.update(cx, |session, cx| session.load(cx));
    cx.run_until_parked();
    session.update(cx, |session, cx| {
        assert_eq!(
            session.state(),
            &GitHubState::Failed(GitHubFailure::Keychain)
        );
        session.try_again(cx);
        assert!(
            matches!(session.state(), GitHubState::Searching { .. }),
            "Try again looks again rather than starting a new sign-in"
        );
    });
}
