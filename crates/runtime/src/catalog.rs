//! The Kitling catalog on this machine, and installing its picks without `git`.
//!
//! It holds the signed catalog bundled with the app, the last newer one fetched, the HTTPS
//! refresh from one fixed Kitling host, and pick downloads (an HTTPS archive of the pinned
//! commit, read in memory).
//!
//! - **Offline first.** [`KitlingCatalog::open`] loads the bundled catalog and the saved one (if
//!   any), each verified against the built-in keys, and never touches the network. An app built
//!   without real keys, or a bundled catalog that is unsigned, shows an empty catalog; nothing
//!   fails.
//! - **Refresh.** [`KitlingCatalog::refresh`] fetches [`CATALOG_URL`] and keeps it only when it
//!   is signed by Kitling and newer than every catalog this machine accepted (a high-water
//!   sequence kept beside the saved catalog), so a replayed old catalog cannot roll entries back;
//!   the bundled catalog is the floor.
//! - **Picks.** [`download_pick`] streams the pick's archive through the shared entry checks and
//!   refuses it unless its files reproduce the reviewed `upstream_digest`. Installing then runs
//!   the ordinary install preview and `InstallFromUpstream`
//!   (`sources::install_from_upstream`, shared with git sources).
//! - **Updates.** An update check of a pick (`sources::check_source`) offers an update only
//!   where the current catalog moved its pin; a pick's own repository is never consulted. It is
//!   reviewed in the same update pane as a git source.
//!
//! The network sits behind [`CatalogTransport`]; tests replace it, so no test reaches the
//! network.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::catalog::{Catalog, CatalogEntry, CatalogKeys, MAX_CATALOG_BYTES, verify_catalog};
use domain::trust::remote_text;
use domain::upstream::UpstreamSnapshot;
use harnesses::upstream_archive::{ArchiveRefusal, MAX_ARCHIVE_BYTES, read_tarball};

/// Where the signed catalog is published.
///
/// MAINTAINER: placeholder. Replace with the real Kitling catalog URL (one fixed `https://`
/// host) before release. `.invalid` never resolves; [`release_problems`] refuses it.
pub const CATALOG_URL: &str = "https://catalog.kitling.invalid/v1/kitling-catalog.json";

/// The public keys a catalog must be signed by.
///
/// MAINTAINER: placeholders. Generate the primary and offline backup Ed25519 keys on hardware
/// or offline (never in CI or this repository), then replace each `None` with
/// `Some(<32-byte public key>)`; `cargo xtask catalog public-key --key <path>` prints one. Until
/// then every catalog, the bundled one included, is treated as unsigned, so Discover is empty.
pub const PRODUCTION_CATALOG_KEYS: CatalogKeys = CatalogKeys {
    primary: None,
    backup: None,
};

pub const BUNDLED_CATALOG: &[u8] = include_bytes!("../catalog/kitling-catalog.json");

const SAVED_CATALOG_FILE: &str = "kitling-catalog.json";
const HIGH_WATER_FILE: &str = "high-water";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FetchLimits {
    pub bytes: u64,
    pub body_timeout: Duration,
}

impl FetchLimits {
    pub const CATALOG: Self = Self {
        bytes: MAX_CATALOG_BYTES + 1,
        body_timeout: Duration::from_secs(30),
    };
    pub const ARCHIVE: Self = Self {
        bytes: MAX_ARCHIVE_BYTES,
        body_timeout: Duration::from_mins(10),
    };
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum FetchError {
    #[error("offline: {0}")]
    Offline(String),
    #[error("the server answered {0}")]
    Status(u16),
    #[error("only https is fetched")]
    NotHttps,
}

pub trait CatalogTransport: Send + Sync {
    fn open(&self, url: &str, limits: FetchLimits) -> Result<Box<dyn Read + Send>, FetchError>;
}

#[derive(Debug, thiserror::Error)]
#[error("over the size cap")]
pub(crate) struct OverCap;

impl OverCap {
    pub(crate) fn is(error: &std::io::Error) -> bool {
        matches!(error.get_ref(), Some(inner) if inner.is::<Self>())
    }
}

pub(crate) fn read_capped(reader: impl Read, cap: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).map_or(true, |length| length > cap) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            OverCap,
        ));
    }
    Ok(bytes)
}

/// The production transport: HTTPS only, no redirects, platform certificate verification.
///
/// Only a `2xx` answer is read. A redirect is never followed (`max_redirects(0)`, which makes
/// ureq hand back the `3xx` itself) and is refused like any other status, so a host can never
/// send Kitling, or anything it sends, to another host. It sends no credentials: no
/// `Authorization` header, cookie, or URL userinfo is ever added.
pub struct HttpsTransport {
    agent: ureq::Agent,
    https_only: bool,
}

impl Default for HttpsTransport {
    fn default() -> Self {
        Self {
            agent: hardened(ureq::Agent::config_builder().https_only(true)),
            https_only: true,
        }
    }
}

fn hardened(builder: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>) -> ureq::Agent {
    builder
        .max_redirects(0)
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_send_request(Some(CONNECT_TIMEOUT))
        .timeout_recv_response(Some(RESPONSE_TIMEOUT))
        .user_agent("Kitling")
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

#[cfg(test)]
impl HttpsTransport {
    pub(crate) fn for_loopback_tests() -> Self {
        Self {
            agent: hardened(ureq::Agent::config_builder().https_only(false).proxy(None)),
            https_only: false,
        }
    }
}

impl CatalogTransport for HttpsTransport {
    fn open(&self, url: &str, limits: FetchLimits) -> Result<Box<dyn Read + Send>, FetchError> {
        if self.https_only && !url.starts_with("https://") {
            return Err(FetchError::NotHttps);
        }
        let response = match self
            .agent
            .get(url)
            .config()
            .timeout_recv_body(Some(limits.body_timeout))
            .http_status_as_error(false)
            .build()
            .call()
        {
            Ok(response) => response,
            Err(error) => return Err(FetchError::Offline(remote_text(&error.to_string()))),
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(FetchError::Status(status));
        }
        Ok(Box::new(
            response
                .into_body()
                .into_with_config()
                .limit(limits.bytes)
                .reader(),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RefreshOutcome {
    Updated,
    Unchanged,
    Ignored,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RefreshError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("the catalog could not be read: {0}")]
    Read(String),
}

#[derive(Clone, Debug)]
pub struct CatalogConfig {
    pub keys: CatalogKeys,
    pub bundled: Vec<u8>,
    pub directory: Option<PathBuf>,
    pub url: String,
}

impl CatalogConfig {
    #[must_use]
    pub fn production(directory: Option<PathBuf>) -> Self {
        Self {
            keys: PRODUCTION_CATALOG_KEYS,
            bundled: BUNDLED_CATALOG.to_vec(),
            directory,
            url: CATALOG_URL.to_owned(),
        }
    }
}

/// Why a build must not be released with this catalog configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ReleaseProblem {
    #[error("the primary and backup catalog public keys are not both set")]
    MissingKeys,
    /// The catalog URL is not https, or its host can never serve a real catalog.
    #[error("the catalog URL is a placeholder: set one real https host")]
    PlaceholderHost,
    #[error("the bundled catalog is not signed by a built-in key")]
    UnsignedCatalog,
    #[error("the bundled catalog has no picks")]
    EmptyCatalog,
}

/// Host suffixes reserved for documentation and tests, which never serve a real catalog.
const PLACEHOLDER_HOST_SUFFIXES: [&str; 4] = [".invalid", ".test", ".example", ".localhost"];

#[must_use]
pub fn release_problems(config: &CatalogConfig) -> Vec<ReleaseProblem> {
    let mut problems = Vec::new();
    if !config.keys.both() {
        problems.push(ReleaseProblem::MissingKeys);
    }
    let host = config
        .url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next());
    let real_host = host.is_some_and(|host| {
        !host.is_empty()
            && !PLACEHOLDER_HOST_SUFFIXES
                .iter()
                .any(|suffix| host.ends_with(suffix))
    });
    if !real_host {
        problems.push(ReleaseProblem::PlaceholderHost);
    }
    match verify_catalog(&config.bundled, &config.keys) {
        Ok(catalog) if catalog.entries.is_empty() => problems.push(ReleaseProblem::EmptyCatalog),
        Ok(_) => {}
        Err(_) => problems.push(ReleaseProblem::UnsignedCatalog),
    }
    problems
}

struct CatalogState {
    catalog: Arc<Catalog>,
    /// The highest sequence ever accepted here (or bundled): a catalog must be newer.
    floor: u64,
}

pub struct KitlingCatalog {
    config: CatalogConfig,
    state: Mutex<CatalogState>,
}

impl KitlingCatalog {
    #[must_use]
    pub fn open(config: CatalogConfig) -> Self {
        let bundled = verify_catalog(&config.bundled, &config.keys).unwrap_or_else(|error| {
            tracing::info!(%error, "the bundled Kitling catalog is not usable; showing none");
            Catalog::empty()
        });
        let directory = config.directory.as_deref();
        let high_water = directory.map_or(0, read_high_water);
        let floor = high_water.max(bundled.sequence);
        let saved = directory
            .and_then(|directory| read_saved(directory, &config.keys))
            .filter(|saved| saved.sequence > bundled.sequence && saved.sequence >= high_water);
        let catalog = Arc::new(saved.unwrap_or(bundled));
        let floor = floor.max(catalog.sequence);
        Self {
            config,
            state: Mutex::new(CatalogState { catalog, floor }),
        }
    }

    #[must_use]
    pub fn current(&self) -> Arc<Catalog> {
        Arc::clone(
            &self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .catalog,
        )
    }

    /// Fetches the catalog from the Kitling host and keeps it when it is within the size cap,
    /// signed by Kitling, and newer than any catalog this machine accepted; anything else the
    /// host sends is [`RefreshOutcome::Ignored`]. Blocks on the network: run it on a
    /// background task.
    pub fn refresh(
        &self,
        transport: &dyn CatalogTransport,
    ) -> Result<RefreshOutcome, RefreshError> {
        // No key could accept an answer, so asking would only report a placeholder host as
        // "Offline".
        if !self.config.keys.any() {
            return Ok(RefreshOutcome::Ignored);
        }
        let bytes = match read_capped(
            transport.open(&self.config.url, FetchLimits::CATALOG)?,
            MAX_CATALOG_BYTES,
        ) {
            Ok(bytes) => bytes,
            // The host answered with more than a catalog may be: refused unread, like a badly
            // signed one.
            Err(error) if OverCap::is(&error) => {
                tracing::warn!("ignored a Kitling catalog over the size cap");
                return Ok(RefreshOutcome::Ignored);
            }
            Err(error) => return Err(RefreshError::Read(remote_text(&error.to_string()))),
        };
        let fetched = match verify_catalog(&bytes, &self.config.keys) {
            Ok(fetched) => fetched,
            Err(error) => {
                tracing::warn!(%error, "ignored a Kitling catalog");
                return Ok(RefreshOutcome::Ignored);
            }
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if fetched.sequence == state.catalog.sequence {
            return Ok(RefreshOutcome::Unchanged);
        }
        if fetched.sequence <= state.floor {
            tracing::warn!(
                fetched = fetched.sequence,
                floor = state.floor,
                "ignored an older Kitling catalog"
            );
            return Ok(RefreshOutcome::Ignored);
        }
        if let Some(directory) = &self.config.directory
            && let Err(error) = save(directory, &bytes, fetched.sequence)
        {
            // Still shown this session; the next launch falls back to what was saved before.
            tracing::warn!(%error, "could not save the Kitling catalog");
        }
        state.floor = fetched.sequence;
        state.catalog = Arc::new(fetched);
        drop(state);
        Ok(RefreshOutcome::Updated)
    }
}

fn read_saved(directory: &Path, keys: &CatalogKeys) -> Option<Catalog> {
    let file = std::fs::File::open(directory.join(SAVED_CATALOG_FILE)).ok()?;
    let bytes = read_capped(file, MAX_CATALOG_BYTES).ok()?;
    verify_catalog(&bytes, keys)
        .inspect_err(|error| tracing::warn!(%error, "ignored the saved Kitling catalog"))
        .ok()
}

/// The highest sequence this machine accepted, kept apart from the saved catalog so a damaged
/// catalog file cannot lower the floor. Missing or unreadable is 0.
fn read_high_water(directory: &Path) -> u64 {
    std::fs::read_to_string(directory.join(HIGH_WATER_FILE))
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or(0)
}

fn save(directory: &Path, bytes: &[u8], sequence: u64) -> std::io::Result<()> {
    std::fs::create_dir_all(directory)?;
    crate::private_fs::replace_file(&directory.join(SAVED_CATALOG_FILE), bytes)?;
    crate::private_fs::replace_file(
        &directory.join(HIGH_WATER_FILE),
        sequence.to_string().as_bytes(),
    )
}

/// Why a pick cannot be downloaded. Nothing is installed.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PickError {
    #[error("picks from {0} cannot be downloaded yet")]
    UnsupportedHost(String),
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Archive(#[from] ArchiveRefusal),
    #[error("the files do not match the reviewed version")]
    DigestMismatch,
    #[error("the files are invalid: {0}")]
    Invalid(String),
}

fn is_plain_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.starts_with(['.', '-'])
        && segment
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub fn archive_url(entry: &CatalogEntry) -> Result<String, PickError> {
    let unsupported = || PickError::UnsupportedHost(remote_text(&entry.source.identity()));
    let path = entry
        .source
        .as_str()
        .strip_prefix("https://github.com/")
        .ok_or_else(unsupported)?
        .trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments = path.split('/').collect::<Vec<_>>();
    let [owner, repository] = segments.as_slice() else {
        return Err(unsupported());
    };
    if !is_plain_segment(owner) || !is_plain_segment(repository) {
        return Err(unsupported());
    }
    Ok(format!(
        "https://codeload.github.com/{owner}/{repository}/tar.gz/{}",
        entry.commit
    ))
}

pub fn download_pick(
    transport: &dyn CatalogTransport,
    entry: &CatalogEntry,
) -> Result<UpstreamSnapshot, PickError> {
    let url = archive_url(entry)?;
    let files = read_tarball(
        transport.open(&url, FetchLimits::ARCHIVE)?,
        entry.path.as_ref(),
    )?;
    let snapshot = UpstreamSnapshot::new(entry.commit.clone(), files)
        .map_err(|error| PickError::Invalid(error.message))?;
    if snapshot.upstream_digest != entry.upstream_digest {
        return Err(PickError::DigestMismatch);
    }
    Ok(snapshot.from_repository(entry.source.clone()))
}

#[cfg(test)]
#[path = "catalog/tests.rs"]
mod tests;
