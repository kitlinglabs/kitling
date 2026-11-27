//! Blocking HTTP adapter for GitHub: the GitHub App device-flow sign-in, token refresh, and
//! the read-only API calls that find plugin repositories: those holding any marketplace
//! catalog or skills folder Kitling can add, on their default branch.
//!
//! Only the app's public client ID is needed: the device flow and its refreshes take no client
//! secret. The client ID and app slug come from `KITLING_GITHUB_CLIENT_ID` and
//! `KITLING_GITHUB_APP_SLUG`, read at run time first (for development) and otherwise baked in
//! at build time. Without both, the build offers nothing about GitHub.

use desktop_app::account::{SecretString, unix_now};
use desktop_app::github_connection::{
    DeviceAuthorization, GitHubClient, GitHubError, GitHubTokens, OrganizationRepository,
    PluginLayout, TokenPoll,
};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::time::Duration;
use ureq::{
    Agent, Body,
    http::Response,
    tls::{RootCerts, TlsConfig},
};

const CLIENT_ID_ENV: &str = "KITLING_GITHUB_CLIENT_ID";
const APP_SLUG_ENV: &str = "KITLING_GITHUB_APP_SLUG";
const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const API: &str = "https://api.github.com";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "Kitling Desktop";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Repositories per GraphQL page, and how many pages one organization may take: large
/// organizations are cut off rather than scanned without end.
const PAGE_SIZE: u32 = 100;
const MAX_PAGES: usize = 5;

/// Aliases of the catalog and plugin-manifest fields in the repository query: `catalog0`,
/// `catalog1`, … and `manifest0`, …, one per file the add pipeline recognises.
const CATALOG_ALIAS: &str = "catalog";
const MANIFEST_ALIAS: &str = "manifest";

/// The repository query Kitling sends, one page at a time. It asks which files make a
/// repository worth suggesting, on its default branch: every marketplace catalog
/// (`CATALOG_FILES`), every harness's plugin manifest (`HARNESS_PLUGIN_MANIFESTS`) and a
/// `skills` folder. Manifests are fetched only to leave a repository out: Kitling installs
/// plugins through a marketplace, and a plugin manifest without one can't be added.
fn repositories_query() -> String {
    use harnesses::marketplace::{catalog::CATALOG_FILES, plugin::HARNESS_PLUGIN_MANIFESTS};
    use std::fmt::Write as _;
    let mut objects = String::new();
    for (index, (folder, name)) in CATALOG_FILES.iter().enumerate() {
        let _ = writeln!(
            objects,
            r#"        {CATALOG_ALIAS}{index}: object(expression: "HEAD:{folder}/{name}") {{ __typename }}"#
        );
    }
    for (index, manifest) in HARNESS_PLUGIN_MANIFESTS.iter().enumerate() {
        let _ = writeln!(
            objects,
            r#"        {MANIFEST_ALIAS}{index}: object(expression: "HEAD:{manifest}") {{ __typename }}"#
        );
    }
    format!(
        r#"query($login: String!, $cursor: String) {{
  repositoryOwner(login: $login) {{
    repositories(first: {PAGE_SIZE}, after: $cursor, orderBy: {{field: PUSHED_AT, direction: DESC}}) {{
      nodes {{
        name
        isArchived
        pushedAt
        owner {{ login }}
{objects}        skills: object(expression: "HEAD:skills") {{ __typename }}
      }}
      pageInfo {{ hasNextPage endCursor }}
    }}
  }}
}}"#
    )
}

pub(crate) struct HttpGitHubClient {
    client_id: String,
    app_slug: String,
    agent: Agent,
}

impl HttpGitHubClient {
    /// The client for this build's GitHub App, or `None` when the build has none.
    pub(crate) fn from_environment() -> Option<Self> {
        let setting = |name: &str, built: Option<&'static str>| {
            std::env::var(name)
                .ok()
                .or_else(|| built.map(str::to_owned))
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let client_id = setting(CLIENT_ID_ENV, option_env!("KITLING_GITHUB_CLIENT_ID"))?;
        let app_slug = setting(APP_SLUG_ENV, option_env!("KITLING_GITHUB_APP_SLUG"))?;
        Some(Self::new(client_id, app_slug))
    }

    fn new(client_id: String, app_slug: String) -> Self {
        Self {
            client_id,
            app_slug,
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

    /// A form post to GitHub's OAuth endpoints, which answer JSON when asked.
    fn oauth_post(&self, url: &str, form: &[(&str, &str)]) -> Result<Response<Body>, GitHubError> {
        let response = self
            .agent
            .post(url)
            .header("Accept", "application/json")
            .send_form(form.iter().copied())
            .map_err(|_| GitHubError::Offline)?;
        match response.status().as_u16() {
            200..=299 => Ok(response),
            404 | 401 => Err(GitHubError::NotConfigured),
            429 => Err(GitHubError::RateLimited),
            status => {
                tracing::warn!(status, "GitHub sign-in answered with an unexpected status");
                Err(GitHubError::InvalidResponse)
            }
        }
    }

    fn api_get(&self, path: &str, access: &SecretString) -> Result<Response<Body>, GitHubError> {
        let response = self
            .agent
            .get(format!("{API}{path}"))
            .header(
                "Authorization",
                format!("Bearer {}", access.expose_secret()),
            )
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .call()
            .map_err(|_| GitHubError::Offline)?;
        checked(response)
    }

    fn graphql(
        &self,
        access: &SecretString,
        variables: &serde_json::Value,
    ) -> Result<Response<Body>, GitHubError> {
        let response = self
            .agent
            .post(format!("{API}/graphql"))
            .header(
                "Authorization",
                format!("Bearer {}", access.expose_secret()),
            )
            .send_json(serde_json::json!({ "query": repositories_query(), "variables": variables }))
            .map_err(|_| GitHubError::Offline)?;
        checked(response)
    }
}

/// An API answer's status: 401 is a token GitHub no longer accepts; 403 and 429 with no
/// requests left is the rate limit.
fn checked(response: Response<Body>) -> Result<Response<Body>, GitHubError> {
    let status = response.status().as_u16();
    let exhausted = response
        .headers()
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        == Some("0");
    let request = response
        .headers()
        .get("x-github-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    match status {
        200..=299 => Ok(response),
        401 => Err(GitHubError::Unauthorized),
        429 => Err(GitHubError::RateLimited),
        403 if exhausted => Err(GitHubError::RateLimited),
        _ => {
            tracing::warn!(status, request = %request, "GitHub API answered with an unexpected status");
            Err(GitHubError::InvalidResponse)
        }
    }
}

fn read_json<T: serde::de::DeserializeOwned>(
    mut response: Response<Body>,
) -> Result<T, GitHubError> {
    response.body_mut().read_json().map_err(|error| {
        // The parse error names the field and position, never the body or a token.
        tracing::warn!(error = %error, "GitHub sent an answer Kitling couldn't read");
        GitHubError::InvalidResponse
    })
}

#[derive(Deserialize)]
struct DeviceCodeAnswer {
    device_code: SecretString,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}

/// GitHub's token endpoint answers 200 with either tokens or an `error`.
#[derive(Deserialize)]
struct TokenAnswer {
    #[serde(default)]
    access_token: Option<SecretString>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    refresh_token: Option<SecretString>,
    #[serde(default)]
    refresh_token_expires_in: Option<u64>,
    #[serde(default)]
    error: Option<String>,
}

impl TokenAnswer {
    fn tokens(self) -> Option<GitHubTokens> {
        let access = self.access_token.filter(|token| !token.is_empty())?;
        Some(GitHubTokens::issued(
            access,
            self.expires_in,
            self.refresh_token.filter(|token| !token.is_empty()),
            self.refresh_token_expires_in,
            unix_now(),
        ))
    }
}

/// What one device-flow poll means.
fn poll_outcome(answer: TokenAnswer) -> Result<TokenPoll, GitHubError> {
    match answer.error.as_deref() {
        None => answer
            .tokens()
            .map(TokenPoll::Granted)
            .ok_or(GitHubError::InvalidResponse),
        Some("authorization_pending") => Ok(TokenPoll::Pending),
        Some("slow_down") => Ok(TokenPoll::SlowDown),
        Some("expired_token" | "token_expired") => Ok(TokenPoll::Expired),
        Some("access_denied") => Ok(TokenPoll::Denied),
        Some(
            "device_flow_disabled" | "incorrect_client_credentials" | "unsupported_grant_type",
        ) => Err(GitHubError::NotConfigured),
        Some(other) => {
            tracing::warn!(
                error = other,
                "GitHub sign-in answered with an unexpected error"
            );
            Err(GitHubError::InvalidResponse)
        }
    }
}

#[derive(Deserialize)]
struct Viewer {
    login: String,
}

#[derive(Deserialize)]
struct Installations {
    installations: Vec<Installation>,
}

#[derive(Deserialize)]
struct Installation {
    account: InstallationAccount,
}

#[derive(Deserialize)]
struct InstallationAccount {
    login: String,
}

/// The accounts whose repositories Kitling may look through, from `/user/installations`.
fn installed_accounts(answer: Installations) -> Vec<String> {
    answer
        .installations
        .into_iter()
        .map(|installation| installation.account.login)
        .collect()
}

#[derive(Deserialize)]
struct GraphAnswer {
    #[serde(default)]
    data: Option<GraphData>,
    /// Partial failures, such as a repository the token can't read: logged, not fatal.
    #[serde(default)]
    errors: Vec<GraphError>,
}

#[derive(Deserialize)]
struct GraphError {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphData {
    #[serde(default)]
    repository_owner: Option<GraphOwner>,
}

#[derive(Deserialize)]
struct GraphOwner {
    repositories: GraphRepositories,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphRepositories {
    nodes: Vec<Option<GraphRepository>>,
    page_info: GraphPageInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphPageInfo {
    has_next_page: bool,
    #[serde(default)]
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphRepository {
    name: String,
    is_archived: bool,
    #[serde(default)]
    pushed_at: Option<String>,
    owner: GraphLogin,
    #[serde(default)]
    skills: Option<serde_json::Value>,
    /// The aliased catalog and manifest fields, by alias; null when the file is absent.
    #[serde(flatten)]
    objects: BTreeMap<String, Option<serde_json::Value>>,
}

#[derive(Deserialize)]
struct GraphLogin {
    login: String,
}

impl GraphRepository {
    /// Whether any of the files behind the aliases starting with `alias` exists.
    fn holds(&self, alias: &str) -> bool {
        self.objects
            .iter()
            .any(|(key, object)| key.starts_with(alias) && object.is_some())
    }

    /// The repository, when it holds any harness's marketplace catalog, or a skills folder
    /// without any harness's plugin manifest. A plugin manifest without a marketplace can't be
    /// added, so it isn't suggested.
    fn into_found(self) -> Option<OrganizationRepository> {
        let layout = if self.holds(CATALOG_ALIAS) {
            PluginLayout::Marketplace
        } else if self.holds(MANIFEST_ALIAS) {
            return None;
        } else if self.skills.is_some() {
            PluginLayout::Skills
        } else {
            return None;
        };
        Some(OrganizationRepository {
            owner: self.owner.login,
            name: self.name,
            layout,
            pushed_at: self.pushed_at.unwrap_or_default(),
            archived: self.is_archived,
        })
    }
}

impl GitHubClient for HttpGitHubClient {
    fn request_device_code(&self) -> Result<DeviceAuthorization, GitHubError> {
        let answer: DeviceCodeAnswer =
            read_json(self.oauth_post(DEVICE_CODE_URL, &[("client_id", &self.client_id)])?)?;
        Ok(DeviceAuthorization {
            device_code: answer.device_code,
            user_code: answer.user_code,
            verification_uri: answer.verification_uri,
            expires_in: answer.expires_in,
            interval: answer.interval,
        })
    }

    fn poll_device_token(&self, device_code: &SecretString) -> Result<TokenPoll, GitHubError> {
        poll_outcome(read_json(self.oauth_post(
            TOKEN_URL,
            &[
                ("client_id", &self.client_id),
                ("device_code", device_code.expose_secret()),
                ("grant_type", DEVICE_GRANT),
            ],
        )?)?)
    }

    fn refresh(&self, refresh_token: &SecretString) -> Result<GitHubTokens, GitHubError> {
        let answer: TokenAnswer = read_json(self.oauth_post(
            TOKEN_URL,
            &[
                ("client_id", &self.client_id),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token.expose_secret()),
            ],
        )?)?;
        if answer.error.is_some() {
            return Err(GitHubError::Unauthorized);
        }
        answer.tokens().ok_or(GitHubError::InvalidResponse)
    }

    fn viewer_login(&self, access: &SecretString) -> Result<String, GitHubError> {
        read_json::<Viewer>(self.api_get("/user", access)?).map(|viewer| viewer.login)
    }

    fn installed_organizations(&self, access: &SecretString) -> Result<Vec<String>, GitHubError> {
        let answer: Installations =
            read_json(self.api_get(&format!("/user/installations?per_page={PAGE_SIZE}"), access)?)?;
        Ok(installed_accounts(answer))
    }

    fn organization_repositories(
        &self,
        access: &SecretString,
        organization: &str,
    ) -> Result<Vec<OrganizationRepository>, GitHubError> {
        let mut found = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let answer: GraphAnswer = read_json(self.graphql(
                access,
                &serde_json::json!({ "login": organization, "cursor": cursor }),
            )?)?;
            for error in &answer.errors {
                tracing::warn!(organization, message = %error.message, "GitHub's repository list reported a problem");
            }
            let Some(repositories) = answer
                .data
                .and_then(|data| data.repository_owner)
                .map(|owner| owner.repositories)
            else {
                break;
            };
            found.extend(
                repositories
                    .nodes
                    .into_iter()
                    .flatten()
                    .filter_map(GraphRepository::into_found),
            );
            match (
                repositories.page_info.has_next_page,
                repositories.page_info.end_cursor,
            ) {
                (true, Some(next)) => cursor = Some(next),
                _ => break,
            }
        }
        Ok(found)
    }

    fn choose_organizations_url(&self) -> String {
        format!(
            "https://github.com/apps/{}/installations/select_target",
            self.app_slug
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(json: &str) -> TokenAnswer {
        serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn device_flow_answers_mean_what_github_documents() {
        assert_eq!(
            poll_outcome(answer(r#"{"error":"authorization_pending"}"#)),
            Ok(TokenPoll::Pending)
        );
        assert_eq!(
            poll_outcome(answer(r#"{"error":"slow_down","interval":10}"#)),
            Ok(TokenPoll::SlowDown)
        );
        assert_eq!(
            poll_outcome(answer(r#"{"error":"expired_token"}"#)),
            Ok(TokenPoll::Expired)
        );
        assert_eq!(
            poll_outcome(answer(r#"{"error":"access_denied"}"#)),
            Ok(TokenPoll::Denied)
        );
        assert_eq!(
            poll_outcome(answer(r#"{"error":"device_flow_disabled"}"#)),
            Err(GitHubError::NotConfigured)
        );
        let Ok(TokenPoll::Granted(tokens)) = poll_outcome(answer(
            r#"{"access_token":"ghu_a","expires_in":28800,"refresh_token":"ghr_b","refresh_token_expires_in":15897600,"token_type":"bearer"}"#,
        )) else {
            panic!("a token answer grants");
        };
        assert_eq!(tokens.access_token, "ghu_a".into());
        assert!(tokens.access_expires_at.is_some() && tokens.refresh_expires_at.is_some());
        assert_eq!(
            poll_outcome(answer(r#"{"token_type":"bearer"}"#)),
            Err(GitHubError::InvalidResponse)
        );
    }

    #[test]
    fn a_repository_is_suggested_only_for_what_it_holds() {
        // Each flag is whether the file behind that alias exists: Claude Code's catalog, the
        // `.agents` catalog, Claude Code's manifest, Codex's manifest, then the skills folder.
        let present = |yes: bool| yes.then(|| serde_json::json!({ "__typename": "Blob" }));
        let repository = |catalogs: [bool; 2], manifests: [bool; 2], skills: bool| {
            let catalogs = catalogs
                .into_iter()
                .enumerate()
                .map(|(index, yes)| (format!("{CATALOG_ALIAS}{index}"), present(yes)));
            let manifests = manifests
                .into_iter()
                .enumerate()
                .map(|(index, yes)| (format!("{MANIFEST_ALIAS}{index}"), present(yes)));
            GraphRepository {
                name: "tools".to_owned(),
                is_archived: false,
                pushed_at: Some("2026-11-01T00:00:00Z".to_owned()),
                owner: GraphLogin {
                    login: "acme".to_owned(),
                },
                skills: present(skills),
                objects: catalogs.chain(manifests).collect(),
            }
        };
        let node = |marketplace: bool, plugin: bool, skills: bool| {
            repository([marketplace, false], [plugin, false], skills)
        };
        assert_eq!(
            node(true, true, true)
                .into_found()
                .map(|found| found.layout),
            Some(PluginLayout::Marketplace)
        );
        // Reproduces the report: a lone plugin (plugin.json, no marketplace.json) was
        // suggested, but Kitling installs plugins only through a marketplace, so its row
        // failed with "A plugin without a marketplace" and Try again could never succeed.
        assert!(
            node(false, true, false).into_found().is_none(),
            "a lone plugin can't be added, so it isn't suggested"
        );
        assert!(
            node(false, true, true).into_found().is_none(),
            "a plugin manifest makes the repository a plugin, even with a skills folder"
        );
        assert_eq!(
            node(false, false, true)
                .into_found()
                .map(|found| found.layout),
            Some(PluginLayout::Skills)
        );
        assert!(node(false, false, false).into_found().is_none());
        // Moracle: `.codex-plugin/plugin.json` and `skills/` is a plugin, not loose skills.
        assert!(
            repository([false, false], [false, true], true)
                .into_found()
                .is_none(),
            "any harness's plugin manifest makes the repository a plugin"
        );
        assert_eq!(
            repository([false, true], [false, false], false)
                .into_found()
                .map(|found| found.layout),
            Some(PluginLayout::Marketplace),
            "an `.agents/plugins/marketplace.json` catalog is a marketplace"
        );
    }

    /// Reproduces the report: `adamthewilliam/Moracle` has `.codex-plugin/plugin.json` and a
    /// `skills/` folder. Discovery only looked for Claude Code's files, so it suggested Moracle
    /// as skills, while adding it failed: the runtime treats every harness's plugin manifest as
    /// a plugin, and reads every harness's catalog. Discovery must ask about exactly those files.
    #[test]
    fn discovery_asks_about_every_file_the_add_pipeline_recognises() {
        use harnesses::marketplace::{catalog::CATALOG_FILES, plugin::HARNESS_PLUGIN_MANIFESTS};
        let query = repositories_query();
        for (folder, name) in CATALOG_FILES {
            let path = format!("HEAD:{folder}/{name}");
            assert!(
                query.contains(&path),
                "the query asks about the catalog {path}"
            );
        }
        for manifest in HARNESS_PLUGIN_MANIFESTS {
            let path = format!("HEAD:{manifest}");
            assert!(
                query.contains(&path),
                "the query asks about the manifest {path}"
            );
        }
    }

    #[test]
    fn graphql_pages_parse_including_missing_objects() {
        let page: GraphAnswer = serde_json::from_str(
            r#"{"data":{"repositoryOwner":{"repositories":{"nodes":[
                {"name":"agent-plugins","isArchived":false,"pushedAt":"2026-11-10T00:00:00Z","owner":{"login":"acme"},
                 "catalog0":null,"catalog1":{"__typename":"Blob"},"manifest0":null,"manifest1":null,"skills":null},
                {"name":"moracle","isArchived":false,"pushedAt":"2026-11-12T00:00:00Z","owner":{"login":"acme"},
                 "catalog0":null,"catalog1":null,"manifest0":null,"manifest1":{"__typename":"Blob"},"skills":{"__typename":"Tree"}},
                {"name":"website","isArchived":false,"pushedAt":"2026-11-11T00:00:00Z","owner":{"login":"acme"},
                 "catalog0":null,"catalog1":null,"manifest0":null,"manifest1":null,"skills":null}
            ],"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let repositories = page
            .data
            .and_then(|data| data.repository_owner)
            .map_or_else(|| panic!("a page"), |owner| owner.repositories);
        let found: Vec<_> = repositories
            .nodes
            .into_iter()
            .flatten()
            .filter_map(GraphRepository::into_found)
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].identity(), "github.com/acme/agent-plugins");
    }

    /// Reproduces the report: the app installed on the person's own account (not an
    /// organization) was ignored, so Setup said Kitling couldn't see anything.
    #[test]
    fn an_install_on_the_persons_own_account_counts() {
        let answer: Installations = serde_json::from_str(
            r#"{"total_count":2,"installations":[
                {"id":183410934,"account":{"login":"adamthewilliam","type":"User"}},
                {"id":2,"account":{"login":"acme","type":"Organization"}}
            ]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(installed_accounts(answer), ["adamthewilliam", "acme"]);
    }

    #[test]
    fn choosing_organizations_opens_the_apps_install_page() {
        let client = HttpGitHubClient::new("Iv1.abc".to_owned(), "kitling".to_owned());
        assert_eq!(
            client.choose_organizations_url(),
            "https://github.com/apps/kitling/installations/select_target"
        );
    }
}
