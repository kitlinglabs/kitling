//! Plugins from the GitHub organizations a person belongs to: what Kitling asks GitHub, what it
//! keeps, and how it ranks what it finds.
//!
//! Kitling connects as a GitHub App with read-only Contents and Metadata, so it sees only the
//! repositories an organization's admins allowed. The person signs in with GitHub's device flow:
//! no client secret ships in the app and the app has no private key, so the strongest credential
//! the app could hold does not exist. The user token expires (8 hours, with a 6-month refresh
//! token that changes on every use), lives only in Keychain, and is never sent to Kitling's
//! service. It is used only to find repositories; adding one still uses the person's own Git
//! sign-in, exactly like a typed address.

use crate::account::{CredentialStore, CredentialStoreError, SecretString};
use serde::{Deserialize, Serialize};
use std::cmp::Reverse;
use thiserror::Error;

/// A token this close to expiring is refreshed before it is used.
const REFRESH_MARGIN_SECS: u64 = 5 * 60;

/// The user token GitHub issued to Kitling. `Debug` redacts both tokens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubTokens {
    pub access_token: SecretString,
    /// Unix seconds; `None` when the app's tokens do not expire.
    pub access_expires_at: Option<u64>,
    /// Spent on first use: each refresh returns a new pair.
    pub(crate) refresh_token: Option<SecretString>,
    pub refresh_expires_at: Option<u64>,
}

/// The Keychain form of [`GitHubTokens`].
#[derive(Deserialize, Serialize)]
struct StoredTokens {
    access_token: String,
    #[serde(default)]
    access_expires_at: Option<u64>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    refresh_expires_at: Option<u64>,
}

impl GitHubTokens {
    /// Tokens from a token answer that arrived at `now`, with lifetimes in seconds.
    #[must_use]
    pub fn issued(
        access_token: SecretString,
        expires_in: Option<u64>,
        refresh_token: Option<SecretString>,
        refresh_expires_in: Option<u64>,
        now: u64,
    ) -> Self {
        Self {
            access_token,
            access_expires_at: expires_in.map(|seconds| now.saturating_add(seconds)),
            refresh_token,
            refresh_expires_at: refresh_expires_in.map(|seconds| now.saturating_add(seconds)),
        }
    }

    pub(crate) fn to_stored(&self) -> String {
        serde_json::to_string(&StoredTokens {
            access_token: self.access_token.expose_secret().to_owned(),
            access_expires_at: self.access_expires_at,
            refresh_token: self
                .refresh_token
                .as_ref()
                .map(|token| token.expose_secret().to_owned()),
            refresh_expires_at: self.refresh_expires_at,
        })
        .unwrap_or_default()
    }

    pub(crate) fn from_stored(stored: &str) -> Result<Self, CredentialStoreError> {
        let stored: StoredTokens =
            serde_json::from_str(stored).map_err(|_| CredentialStoreError::Invalid)?;
        if stored.access_token.is_empty() {
            return Err(CredentialStoreError::Invalid);
        }
        Ok(Self {
            access_token: stored.access_token.into(),
            access_expires_at: stored.access_expires_at,
            refresh_token: stored
                .refresh_token
                .filter(|token| !token.is_empty())
                .map(Into::into),
            refresh_expires_at: stored.refresh_expires_at,
        })
    }

    /// Whether the access token still has a few minutes left at `now`.
    fn access_usable(&self, now: u64) -> bool {
        self.access_expires_at
            .is_none_or(|at| now.saturating_add(REFRESH_MARGIN_SECS) < at)
    }

    /// The refresh token, while it has not expired.
    fn usable_refresh(&self, now: u64) -> Option<&SecretString> {
        self.refresh_token
            .as_ref()
            .filter(|_| self.refresh_expires_at.is_none_or(|at| now < at))
    }
}

/// The start of a device-flow sign-in: what to show, and what to poll with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceAuthorization {
    pub device_code: SecretString,
    /// The code the person types on GitHub, shown only in Kitling.
    pub user_code: String,
    pub verification_uri: String,
    /// Seconds until the code expires.
    pub expires_in: u64,
    /// Seconds to wait between polls.
    pub interval: u64,
}

/// One poll of the device flow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TokenPoll {
    /// The person has not entered the code yet.
    Pending,
    /// Polling too fast: wait five seconds longer from now on.
    SlowDown,
    Expired,
    Denied,
    Granted(GitHubTokens),
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum GitHubError {
    /// This build has no GitHub App, or GitHub refused it.
    #[error("GitHub isn't set up for this build of Kitling.")]
    NotConfigured,
    #[error("Couldn't reach GitHub.")]
    Offline,
    /// The token was revoked or expired, and could not be refreshed.
    #[error("Kitling's access to GitHub ended.")]
    Unauthorized,
    #[error("GitHub is limiting requests. Try again in a few minutes.")]
    RateLimited,
    #[error("GitHub sent an answer Kitling couldn't read.")]
    InvalidResponse,
    #[error(transparent)]
    Credentials(#[from] CredentialStoreError),
}

/// What a repository holds, in the order Kitling suggests them.
///
/// A marketplace (any harness's
/// catalog) lists many plugins, and a skills folder is loose skills. A lone plugin (any
/// harness's plugin manifest) isn't suggested, since Kitling installs plugins only through a
/// marketplace.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PluginLayout {
    Marketplace,
    Skills,
}

/// A repository in an organization that holds plugins or skills.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrganizationRepository {
    pub owner: String,
    pub name: String,
    pub layout: PluginLayout,
    /// RFC 3339, so it sorts as text.
    pub pushed_at: String,
    pub archived: bool,
}

impl OrganizationRepository {
    #[must_use]
    pub fn address(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.name)
    }

    /// The identity Kitling compares sources by, in lower case.
    #[must_use]
    pub fn identity(&self) -> String {
        format!("github.com/{}/{}", self.owner, self.name).to_ascii_lowercase()
    }
}

/// What GitHub answers for a person. Every call is blocking; callers run them off the
/// foreground.
pub trait GitHubClient: Send + Sync {
    /// Starts the device flow.
    ///
    /// # Errors
    ///
    /// Returns the [`GitHubError`] GitHub or the network reported.
    fn request_device_code(&self) -> Result<DeviceAuthorization, GitHubError>;
    /// Asks whether the person finished the device flow for `device_code`.
    ///
    /// # Errors
    ///
    /// Returns the [`GitHubError`] GitHub or the network reported.
    fn poll_device_token(&self, device_code: &SecretString) -> Result<TokenPoll, GitHubError>;
    /// Exchanges a refresh token for a new pair. [`GitHubError::Unauthorized`] when GitHub
    /// refuses it.
    ///
    /// # Errors
    ///
    /// Returns [`GitHubError::Unauthorized`] for a refused refresh token, or another [`GitHubError`]
    /// the network reported.
    fn refresh(&self, refresh_token: &SecretString) -> Result<GitHubTokens, GitHubError>;
    /// The login of the person `access` belongs to.
    ///
    /// # Errors
    ///
    /// Returns the [`GitHubError`] GitHub or the network reported.
    fn viewer_login(&self, access: &SecretString) -> Result<String, GitHubError>;
    /// The accounts that installed the app where this person can see it: organizations and
    /// the person's own account.
    ///
    /// # Errors
    ///
    /// Returns the [`GitHubError`] GitHub or the network reported.
    fn installed_organizations(&self, access: &SecretString) -> Result<Vec<String>, GitHubError>;
    /// The organization's repositories that hold plugins or skills.
    ///
    /// # Errors
    ///
    /// Returns the [`GitHubError`] GitHub or the network reported.
    fn organization_repositories(
        &self,
        access: &SecretString,
        organization: &str,
    ) -> Result<Vec<OrganizationRepository>, GitHubError>;
    /// GitHub's page where the person chooses which organizations Kitling can see.
    fn choose_organizations_url(&self) -> String;
}

/// A usable access token: the stored one, or a refreshed one saved before it is used, since
/// the old refresh token stops working the moment GitHub answers. Tokens that can no longer be
/// used are removed, and the answer is [`GitHubError::Unauthorized`].
pub(crate) fn access_token(
    client: &dyn GitHubClient,
    store: &dyn CredentialStore,
    now: u64,
) -> Result<SecretString, GitHubError> {
    let Some(stored) = store.load()? else {
        return Err(GitHubError::Unauthorized);
    };
    let Ok(tokens) = GitHubTokens::from_stored(&stored) else {
        store.clear()?;
        return Err(GitHubError::Unauthorized);
    };
    if tokens.access_usable(now) {
        return Ok(tokens.access_token);
    }
    let Some(refresh) = tokens.usable_refresh(now) else {
        store.clear()?;
        return Err(GitHubError::Unauthorized);
    };
    match client.refresh(refresh) {
        Ok(fresh) => {
            store.save(&fresh.to_stored())?;
            Ok(fresh.access_token)
        }
        Err(GitHubError::Unauthorized) => {
            store.clear()?;
            Err(GitHubError::Unauthorized)
        }
        Err(error) => Err(error),
    }
}

/// What Kitling found: who is signed in, the accounts that allowed Kitling (organizations and
/// the person's own), and their plugin repositories, best first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Discovery {
    pub login: String,
    pub organizations: Vec<String>,
    pub repositories: Vec<OrganizationRepository>,
}

/// Asks GitHub who is signed in and what their organizations hold. A refused token is removed.
pub(crate) fn discover(
    client: &dyn GitHubClient,
    store: &dyn CredentialStore,
    now: u64,
) -> Result<Discovery, GitHubError> {
    let access = access_token(client, store, now)?;
    let found = (|| {
        let login = client.viewer_login(&access)?;
        let organizations = client.installed_organizations(&access)?;
        let mut repositories = Vec::new();
        for organization in &organizations {
            repositories.extend(client.organization_repositories(&access, organization)?);
        }
        Ok(Discovery {
            login,
            organizations,
            repositories: ranked(repositories),
        })
    })();
    if found == Err(GitHubError::Unauthorized) {
        store.clear()?;
    }
    found
}

/// Live repositories, marketplaces first, then the most recently pushed.
pub(crate) fn ranked(mut repositories: Vec<OrganizationRepository>) -> Vec<OrganizationRepository> {
    repositories.retain(|repository| !repository.archived);
    repositories.sort_by(|left, right| {
        left.layout
            .cmp(&right.layout)
            .then_with(|| Reverse(&left.pushed_at).cmp(&Reverse(&right.pushed_at)))
            .then_with(|| left.identity().cmp(&right.identity()))
    });
    repositories.dedup_by_key(|repository| repository.identity());
    repositories
}

/// "acme", "acme or globex", "acme, globex or initech": the organizations a status names.
#[must_use]
pub fn organizations_label(organizations: &[String]) -> String {
    match organizations {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

#[cfg(test)]
#[path = "github_connection_tests.rs"]
pub(crate) mod tests;
