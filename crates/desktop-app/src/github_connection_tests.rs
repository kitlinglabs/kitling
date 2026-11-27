use super::*;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An in-memory Keychain item.
#[derive(Default)]
pub struct MemoryStore {
    value: Mutex<Option<String>>,
    pub(crate) saves: Mutex<usize>,
}

impl MemoryStore {
    pub(crate) fn holding(tokens: &GitHubTokens) -> Self {
        let store = Self::default();
        *lock(&store.value) = Some(tokens.to_stored());
        store
    }

    pub(crate) fn tokens(&self) -> Option<GitHubTokens> {
        lock(&self.value)
            .as_deref()
            .and_then(|stored| GitHubTokens::from_stored(stored).ok())
    }

    pub(crate) fn is_empty(&self) -> bool {
        lock(&self.value).is_none()
    }
}

impl CredentialStore for MemoryStore {
    fn load(&self) -> Result<Option<String>, CredentialStoreError> {
        Ok(lock(&self.value).clone())
    }

    fn save(&self, token: &str) -> Result<(), CredentialStoreError> {
        *lock(&self.value) = Some(token.to_owned());
        *lock(&self.saves) += 1;
        Ok(())
    }

    fn clear(&self) -> Result<(), CredentialStoreError> {
        *lock(&self.value) = None;
        Ok(())
    }
}

/// GitHub, scripted: polls answer in order (then stay pending), and every other call answers
/// what its field holds.
pub struct FakeGitHub {
    pub(crate) device_code: Result<DeviceAuthorization, GitHubError>,
    pub(crate) polls: Mutex<VecDeque<Result<TokenPoll, GitHubError>>>,
    pub(crate) refresh: Result<GitHubTokens, GitHubError>,
    pub(crate) refreshes: Mutex<Vec<String>>,
    pub(crate) login: Result<String, GitHubError>,
    pub(crate) organizations: Result<Vec<String>, GitHubError>,
    pub(crate) repositories: Vec<OrganizationRepository>,
    /// The access token each API call was made with.
    pub(crate) used: Mutex<Vec<String>>,
}

impl Default for FakeGitHub {
    fn default() -> Self {
        Self {
            device_code: Ok(DeviceAuthorization {
                device_code: "device".into(),
                user_code: "WDJB-MJHT".to_owned(),
                verification_uri: "https://github.com/login/device".to_owned(),
                expires_in: 900,
                interval: 5,
            }),
            polls: Mutex::default(),
            refresh: Err(GitHubError::Unauthorized),
            refreshes: Mutex::default(),
            login: Ok("adamf".to_owned()),
            organizations: Ok(vec!["acme".to_owned()]),
            repositories: Vec::new(),
            used: Mutex::default(),
        }
    }
}

impl GitHubClient for FakeGitHub {
    fn request_device_code(&self) -> Result<DeviceAuthorization, GitHubError> {
        self.device_code.clone()
    }

    fn poll_device_token(&self, _: &SecretString) -> Result<TokenPoll, GitHubError> {
        lock(&self.polls)
            .pop_front()
            .unwrap_or(Ok(TokenPoll::Pending))
    }

    fn refresh(&self, refresh_token: &SecretString) -> Result<GitHubTokens, GitHubError> {
        lock(&self.refreshes).push(refresh_token.expose_secret().to_owned());
        self.refresh.clone()
    }

    fn viewer_login(&self, access: &SecretString) -> Result<String, GitHubError> {
        lock(&self.used).push(access.expose_secret().to_owned());
        self.login.clone()
    }

    fn installed_organizations(&self, _: &SecretString) -> Result<Vec<String>, GitHubError> {
        self.organizations.clone()
    }

    fn organization_repositories(
        &self,
        _: &SecretString,
        organization: &str,
    ) -> Result<Vec<OrganizationRepository>, GitHubError> {
        Ok(self
            .repositories
            .iter()
            .filter(|repository| repository.owner == organization)
            .cloned()
            .collect())
    }

    fn choose_organizations_url(&self) -> String {
        "https://github.com/apps/kitling/installations/select_target".to_owned()
    }
}

pub fn tokens(access: &str, expires_at: Option<u64>, refresh: Option<&str>) -> GitHubTokens {
    GitHubTokens {
        access_token: access.into(),
        access_expires_at: expires_at,
        refresh_token: refresh.map(Into::into),
        refresh_expires_at: refresh.map(|_| 1_000_000),
    }
}

pub fn repository(
    owner: &str,
    name: &str,
    layout: PluginLayout,
    pushed_at: &str,
) -> OrganizationRepository {
    OrganizationRepository {
        owner: owner.to_owned(),
        name: name.to_owned(),
        layout,
        pushed_at: pushed_at.to_owned(),
        archived: false,
    }
}

#[test]
fn stored_tokens_round_trip_and_never_show_in_debug() {
    let issued = GitHubTokens::issued(
        "ghu_access".into(),
        Some(28_800),
        Some("ghr_refresh".into()),
        Some(15_897_600),
        1_000,
    );
    assert_eq!(issued.access_expires_at, Some(29_800));
    assert_eq!(
        GitHubTokens::from_stored(&issued.to_stored()),
        Ok(issued.clone())
    );
    let debug = format!("{issued:?}");
    assert!(!debug.contains("ghu_access") && !debug.contains("ghr_refresh"));
    assert_eq!(
        GitHubTokens::from_stored("not json"),
        Err(CredentialStoreError::Invalid)
    );
}

#[test]
fn a_fresh_access_token_is_used_as_it_is() {
    let github = FakeGitHub::default();
    let store = MemoryStore::holding(&tokens("fresh", Some(10_000), Some("r1")));
    let access = access_token(&github, &store, 1_000).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(access.expose_secret(), "fresh");
    assert!(lock(&github.refreshes).is_empty());
}

/// The refresh token changes on every use, so the new pair is saved before the new access
/// token is used: a crash in between must not leave only a spent refresh token behind.
#[test]
fn an_expiring_token_is_refreshed_and_the_new_pair_saved_first() {
    let github = FakeGitHub {
        refresh: Ok(tokens("second", Some(50_000), Some("r2"))),
        ..FakeGitHub::default()
    };
    let store = MemoryStore::holding(&tokens("first", Some(1_100), Some("r1")));
    let access = access_token(&github, &store, 1_000).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(access.expose_secret(), "second");
    assert_eq!(*lock(&github.refreshes), ["r1"]);
    let saved = store
        .tokens()
        .unwrap_or_else(|| panic!("the new pair is stored"));
    assert_eq!(saved.refresh_token, Some("r2".into()));
}

#[test]
fn a_refused_or_missing_refresh_signs_out() {
    let refused = FakeGitHub::default();
    let store = MemoryStore::holding(&tokens("old", Some(10), Some("r1")));
    assert_eq!(
        access_token(&refused, &store, 1_000),
        Err(GitHubError::Unauthorized)
    );
    assert!(store.is_empty(), "tokens that can't be used are removed");

    let store = MemoryStore::holding(&tokens("old", Some(10), None));
    assert_eq!(
        access_token(&refused, &store, 1_000),
        Err(GitHubError::Unauthorized)
    );
    assert!(store.is_empty());
    assert_eq!(
        access_token(&refused, &MemoryStore::default(), 1_000),
        Err(GitHubError::Unauthorized),
        "nothing stored is not connected"
    );
}

#[test]
fn going_offline_keeps_the_tokens() {
    let github = FakeGitHub {
        refresh: Err(GitHubError::Offline),
        ..FakeGitHub::default()
    };
    let store = MemoryStore::holding(&tokens("old", Some(10), Some("r1")));
    assert_eq!(
        access_token(&github, &store, 1_000),
        Err(GitHubError::Offline)
    );
    assert!(!store.is_empty());
}

#[test]
fn discovery_lists_each_organizations_plugin_repositories_best_first() {
    let github = FakeGitHub {
        organizations: Ok(vec!["acme".to_owned(), "globex".to_owned()]),
        repositories: vec![
            repository(
                "acme",
                "skills",
                PluginLayout::Skills,
                "2026-11-10T00:00:00Z",
            ),
            repository(
                "acme",
                "old-plugins",
                PluginLayout::Marketplace,
                "2026-01-01T00:00:00Z",
            ),
            repository(
                "globex",
                "tools",
                PluginLayout::Marketplace,
                "2026-11-01T00:00:00Z",
            ),
            OrganizationRepository {
                archived: true,
                ..repository(
                    "acme",
                    "gone",
                    PluginLayout::Marketplace,
                    "2026-11-17T00:00:00Z",
                )
            },
            repository(
                "acme",
                "review",
                PluginLayout::Skills,
                "2026-11-11T00:00:00Z",
            ),
            repository(
                "other",
                "never",
                PluginLayout::Marketplace,
                "2026-11-17T00:00:00Z",
            ),
        ],
        ..FakeGitHub::default()
    };
    let store = MemoryStore::holding(&tokens("token", None, None));
    let found = discover(&github, &store, 1_000).unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(found.login, "adamf");
    let names: Vec<_> = found
        .repositories
        .iter()
        .map(OrganizationRepository::identity)
        .collect();
    assert_eq!(
        names,
        [
            "github.com/globex/tools",
            "github.com/acme/old-plugins",
            "github.com/acme/review",
            "github.com/acme/skills",
        ],
        "marketplaces first, newest first; archived and uninstalled organizations left out"
    );
    assert_eq!(*lock(&github.used), ["token"]);
}

#[test]
fn a_revoked_grant_found_during_discovery_removes_the_tokens() {
    let github = FakeGitHub {
        login: Err(GitHubError::Unauthorized),
        ..FakeGitHub::default()
    };
    let store = MemoryStore::holding(&tokens("revoked", None, None));
    assert_eq!(
        discover(&github, &store, 1_000),
        Err(GitHubError::Unauthorized)
    );
    assert!(store.is_empty());
}

#[test]
fn organizations_are_named_in_plain_words() {
    let names = |list: &[&str]| -> Vec<String> { list.iter().map(|n| (*n).to_owned()).collect() };
    assert_eq!(organizations_label(&names(&[])), "");
    assert_eq!(organizations_label(&names(&["acme"])), "acme");
    assert_eq!(
        organizations_label(&names(&["acme", "globex"])),
        "acme or globex"
    );
    assert_eq!(
        organizations_label(&names(&["acme", "globex", "initech"])),
        "acme, globex or initech"
    );
}
