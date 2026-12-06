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

const REFRESH_MARGIN_SECS: u64 = 5 * 60;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GitHubTokens {
    pub access_token: SecretString,
    pub access_expires_at: Option<u64>,
    pub(crate) refresh_token: Option<SecretString>,
    pub refresh_expires_at: Option<u64>,
}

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

    fn access_usable(&self, now: u64) -> bool {
        self.access_expires_at
            .is_none_or(|at| now.saturating_add(REFRESH_MARGIN_SECS) < at)
    }

    fn usable_refresh(&self, now: u64) -> Option<&SecretString> {
        self.refresh_token
            .as_ref()
            .filter(|_| self.refresh_expires_at.is_none_or(|at| now < at))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeviceAuthorization {
    pub device_code: SecretString,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TokenPoll {
    Pending,
    SlowDown,
    Expired,
    Denied,
    Granted(GitHubTokens),
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum GitHubError {
    #[error("GitHub isn't set up for this build of Kitling.")]
    NotConfigured,
    #[error("Couldn't reach GitHub.")]
    Offline,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrganizationRepository {
    pub owner: String,
    pub name: String,
    pub layout: PluginLayout,
    pub pushed_at: String,
    pub archived: bool,
}

impl OrganizationRepository {
    #[must_use]
    pub fn address(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.name)
    }

    #[must_use]
    pub fn identity(&self) -> String {
        format!("github.com/{}/{}", self.owner, self.name).to_ascii_lowercase()
    }
}

pub trait GitHubClient: Send + Sync {
    fn request_device_code(&self) -> Result<DeviceAuthorization, GitHubError>;
    fn poll_device_token(&self, device_code: &SecretString) -> Result<TokenPoll, GitHubError>;
    fn refresh(&self, refresh_token: &SecretString) -> Result<GitHubTokens, GitHubError>;
    fn viewer_login(&self, access: &SecretString) -> Result<String, GitHubError>;
    fn installed_organizations(&self, access: &SecretString) -> Result<Vec<String>, GitHubError>;
    fn organization_repositories(
        &self,
        access: &SecretString,
        organization: &str,
    ) -> Result<Vec<OrganizationRepository>, GitHubError>;
    fn choose_organizations_url(&self) -> String;
}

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Discovery {
    pub login: String,
    pub organizations: Vec<String>,
    pub repositories: Vec<OrganizationRepository>,
}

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
