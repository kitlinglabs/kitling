//! Kitling's GitHub Release update source: the production release port.
//!
//! It reads the repository's latest release and picks the DMG by its exact name suffix.
//! gpui-updater's `GitHubSource` matches assets by substring and takes the first match, which
//! the DMG's own `.minisig` sidecar also satisfies, so it could hand the updater a signature
//! file as the installer.

use std::time::Duration;

use gpui_updater::{Asset, Error, Release, UpdateSource, parse_tag};
use serde::Deserialize;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

pub(crate) const RELEASE_OWNER: &str = "kitlinglabs";
pub(crate) const RELEASE_REPOSITORY: &str = "kitling";

/// How the release workflow names the DMG: `Kitling-<version>-macos-ARM64.dmg`.
const DMG_SUFFIX: &str = "-macos-ARM64.dmg";
/// The DMG's detached minisign signature is published as `<dmg name>.minisig`.
const SIGNATURE_SUFFIX: &str = ".minisig";
/// `shasum -a 256` output covering the DMG.
const CHECKSUMS_ASSET: &str = "SHA256SUMS";
const API_VERSION: &str = "2022-11-28";
const USER_AGENT: &str = "Kitling Desktop";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) fn github_releases() -> Box<dyn UpdateSource> {
    Box::new(GitHubReleases {
        agent: Agent::config_builder()
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(REQUEST_TIMEOUT))
            .user_agent(USER_AGENT)
            .tls_config(
                TlsConfig::builder()
                    .root_certs(RootCerts::PlatformVerifier)
                    .build(),
            )
            .build()
            .into(),
    })
}

struct GitHubReleases {
    agent: Agent,
}

impl GitHubReleases {
    fn get(&self, url: &str) -> gpui_updater::Result<ureq::http::Response<ureq::Body>> {
        self.agent
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", API_VERSION)
            .call()
            .map_err(|error| Error::Http(format!("{url}: {error}")))
    }
}

impl UpdateSource for GitHubReleases {
    fn fetch_latest(&self) -> gpui_updater::Result<Release> {
        let url = format!(
            "https://api.github.com/repos/{RELEASE_OWNER}/{RELEASE_REPOSITORY}/releases/latest"
        );
        let release: GitHubRelease = self
            .get(&url)?
            .body_mut()
            .read_json()
            .map_err(|error| Error::Parse(format!("{url}: {error}")))?;
        let checksums = release
            .asset_named(CHECKSUMS_ASSET)
            .map(|sums| {
                self.get(&sums.browser_download_url)?
                    .body_mut()
                    .read_to_string()
                    .map_err(|error| Error::Http(format!("{CHECKSUMS_ASSET}: {error}")))
            })
            .transpose()?;
        release_for_this_mac(&release, checksums.as_deref())
    }
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

impl GitHubRelease {
    fn asset_named(&self, name: &str) -> Option<&GitHubAsset> {
        self.assets.iter().find(|asset| asset.name == name)
    }
}

/// The release as the updater sees it: the DMG (never one of its sidecars), its signature, and
/// its SHA-256 from `checksums` when the release publishes them.
fn release_for_this_mac(
    release: &GitHubRelease,
    checksums: Option<&str>,
) -> gpui_updater::Result<Release> {
    let version = parse_tag(&release.tag_name)?;
    let dmg = release
        .assets
        .iter()
        .find(|asset| asset.name.ends_with(DMG_SUFFIX))
        .ok_or(Error::NoMatchingAsset {
            target_os: std::env::consts::OS,
            target_arch: std::env::consts::ARCH,
        })?;
    let signature_url = release
        .asset_named(&format!("{}{SIGNATURE_SUFFIX}", dmg.name))
        .map(|signature| signature.browser_download_url.clone());
    let sha256 = checksums.and_then(|sums| sha256_for(sums, &dmg.name));
    Ok(Release {
        version,
        notes: release
            .body
            .clone()
            .filter(|body| !body.trim().is_empty())
            .or_else(|| release.name.clone()),
        asset: Asset {
            name: dmg.name.clone(),
            url: dmg.browser_download_url.clone(),
            size: dmg.size,
        },
        signature: None,
        signature_url,
        sha256,
    })
}

/// The lowercase SHA-256 `shasum -a 256` recorded for `file` (`<hex>  <name>` lines).
fn sha256_for(checksums: &str, file: &str) -> Option<String> {
    checksums.lines().find_map(|line| {
        let (hash, name) = line.trim().split_once(char::is_whitespace)?;
        let name = name.trim_start();
        (name.strip_prefix('*').unwrap_or(name) == file).then(|| hash.to_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::{
        GitHubAsset, GitHubRelease, RELEASE_OWNER, RELEASE_REPOSITORY, release_for_this_mac,
    };

    fn asset(name: &str) -> GitHubAsset {
        GitHubAsset {
            name: name.to_owned(),
            browser_download_url: format!("https://example.test/{name}"),
            size: 7,
        }
    }

    #[test]
    fn the_dmg_is_chosen_over_its_sidecars_whatever_the_listing_order() -> gpui_updater::Result<()>
    {
        let dmg = "Kitling-1.2.0-macos-ARM64.dmg";
        let release = GitHubRelease {
            tag_name: "v1.2.0".to_owned(),
            name: Some("Kitling 1.2.0".to_owned()),
            body: Some("  ".to_owned()),
            assets: vec![
                asset(&format!("{dmg}.minisig")),
                asset(&format!("{dmg}.sha256")),
                asset("SHA256SUMS.minisig"),
                asset(dmg),
                asset("SHA256SUMS"),
            ],
        };
        let sums = format!("ABCDEF  {dmg}\n0123  other.dmg\n");

        let chosen = release_for_this_mac(&release, Some(&sums))?;

        assert_eq!(chosen.version.to_string(), "1.2.0");
        assert_eq!(chosen.asset.name, dmg);
        assert_eq!(
            chosen.signature_url.as_deref(),
            Some("https://example.test/Kitling-1.2.0-macos-ARM64.dmg.minisig")
        );
        assert_eq!(chosen.sha256.as_deref(), Some("abcdef"));
        assert_eq!(chosen.notes.as_deref(), Some("Kitling 1.2.0"));
        Ok(())
    }

    #[test]
    fn a_release_without_the_dmg_offers_nothing() {
        let release = GitHubRelease {
            tag_name: "v1.2.0".to_owned(),
            name: None,
            body: None,
            assets: vec![asset("Kitling-1.2.0-macos-ARM64.dmg.minisig")],
        };
        assert!(matches!(
            release_for_this_mac(&release, None),
            Err(gpui_updater::Error::NoMatchingAsset { .. })
        ));
    }

    #[test]
    fn release_workflow_publishes_directly_from_this_repository() {
        let workflow = include_str!("../../../../.github/workflows/release.yml");
        assert!(
            workflow.contains("softprops/action-gh-release"),
            "release workflow should publish GitHub Releases"
        );
        let external_repositories = workflow
            .lines()
            .filter_map(|line| line.trim().strip_prefix("repository: "))
            .collect::<Vec<_>>();

        assert!(
            external_repositories.is_empty(),
            "release workflow should publish to {RELEASE_OWNER}/{RELEASE_REPOSITORY} directly, not {external_repositories:?}"
        );
        assert!(
            workflow.contains(desktop_app::updater::MINISIGN_PUBLIC_KEY),
            "release workflow should verify minisign signatures against the embedded public key"
        );
    }
}
