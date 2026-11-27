//! The Kitling catalog for the app's windows: one [`KitlingCatalog`] per Library data folder
//! (opened off the foreground on first use) and the HTTPS transport that refreshes it and
//! downloads picks.
//!
//! A newer catalog is saved under the Library's data folder (`<data-dir>/catalog`), never in
//! the per-user support directory, so `--data-dir` isolates it completely. The service is a GPUI
//! global installed at startup; views tested apart from the app have none, so nothing in a test
//! reaches the network.

use domain::catalog::{Catalog, CatalogEntry};
use domain::upstream::{UpstreamPath, UpstreamSnapshot};
use engine::install_preview::InstallPreview;
use gpui::{App, Global};
use runtime::catalog::{
    CatalogConfig, CatalogTransport, FetchError, HttpsTransport, KitlingCatalog, RefreshError,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

/// The folder, inside a Library's data folder, that holds its saved catalog.
const CATALOG_DIRECTORY: &str = "catalog";

/// A pick downloaded and previewed for install: the files it brings, bound to the catalog
/// entry, and the ordinary install preview of its one member.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickPreview {
    pub entry: CatalogEntry,
    pub snapshot: Arc<UpstreamSnapshot>,
    /// The member folder within the pick (`None` for the pick folder itself).
    pub upstream_path: Option<UpstreamPath>,
    pub preview: InstallPreview,
}

/// Why what the Install sheet shows could not be read.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ReadFailure {
    /// No connection (a pick's download): the sheet says "Offline" with Retry.
    #[error("offline")]
    Offline,
    /// git is missing (a git source's read): "Needs git" with Install tools and Try again.
    #[error("needs git")]
    NeedsGit,
    #[error("{0}")]
    Failed(String),
}

/// Why a refresh did not bring the catalog.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshFailure {
    /// No connection: the saved or bundled picks stay, marked "Offline".
    Offline,
    /// The host answered with an error, or the answer could not be read.
    Failed,
}

/// The shared catalogs and their transport.
#[derive(Clone)]
pub struct CatalogService {
    /// The configuration every catalog shares; its directory is set per data folder.
    config: CatalogConfig,
    catalogs: Arc<Mutex<HashMap<Option<PathBuf>, Arc<KitlingCatalog>>>>,
    transport: Arc<dyn CatalogTransport>,
    /// The frame's verify faults, taken when the service is got: a faulted refresh fails as a
    /// host answering with an error does (`refresh_catalog` in `crate::verify_faults`).
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    faults: Option<crate::verify_faults::VerifyFaults>,
}

impl Global for CatalogService {}

impl CatalogService {
    /// Installs the production service: the built-in keys and bundled catalog, fetched over
    /// HTTPS, saved under each Library's data folder.
    pub fn install(cx: &mut App) {
        cx.set_global(Self::new(
            CatalogConfig::production(None),
            Arc::new(HttpsTransport::default()),
        ));
    }

    /// Installs the service a sandboxed process uses (`kitling-desktop verify`, the scenario
    /// tests): the production keys and bundled catalog, read as the app reads them, over a
    /// transport that is always offline, so Discover shows its real offline state and nothing
    /// reaches the network.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_offline(cx: &mut App) {
        cx.set_global(Self::new(
            CatalogConfig::production(None),
            Arc::new(OfflineTransport),
        ));
    }

    /// [`Self::install_offline`], with a catalog that lists the sandbox's picks
    /// ([`SANDBOX_PICKS`]) so a scenario can show them: signed here by a key only test and
    /// verify builds hold, which no production key accepts.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogSignError`] when the sandbox's picks could not be signed.
    #[cfg(any(test, feature = "test-support", feature = "verify"))]
    pub fn install_offline_with_picks(
        cx: &mut App,
    ) -> Result<(), domain::catalog::CatalogSignError> {
        let config = CatalogConfig {
            keys: domain::catalog::CatalogKeys {
                primary: Some(domain::catalog::public_key_of(&SANDBOX_PICKS_SEED)?),
                backup: None,
            },
            bundled: domain::catalog::sign_catalog(SANDBOX_PICKS, &SANDBOX_PICKS_SEED)?,
            ..CatalogConfig::production(None)
        };
        cx.set_global(Self::new(config, Arc::new(OfflineTransport)));
        Ok(())
    }

    pub fn new(config: CatalogConfig, transport: Arc<dyn CatalogTransport>) -> Self {
        Self {
            config,
            catalogs: Arc::new(Mutex::new(HashMap::new())),
            transport,
            #[cfg(any(test, feature = "test-support", feature = "verify"))]
            faults: None,
        }
    }

    /// The installed service, if the app has one.
    pub fn get(cx: &App) -> Option<Self> {
        let service = cx.try_global::<Self>().cloned()?;
        #[cfg(any(test, feature = "test-support", feature = "verify"))]
        let service = Self {
            faults: crate::verify_faults::VerifyFaults::current(cx),
            ..service
        };
        Some(service)
    }

    /// Where the catalog of the Library at `data_root` is saved. Without a data folder it is
    /// kept in memory only.
    pub(crate) fn directory_for(data_root: &Path) -> PathBuf {
        data_root.join(CATALOG_DIRECTORY)
    }

    /// The catalog of the Library at `data_root`, opened on first use. Reads small files: call
    /// it off the foreground.
    pub(crate) fn catalog(&self, data_root: Option<&Path>) -> Arc<KitlingCatalog> {
        // One catalog per folder, however its path is spelled.
        let key = data_root.map(|root| root.canonicalize().unwrap_or_else(|_| root.to_path_buf()));
        let mut catalogs = self.catalogs.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(catalogs.entry(key).or_insert_with(|| {
            Arc::new(KitlingCatalog::open(CatalogConfig {
                directory: data_root.map(Self::directory_for),
                ..self.config.clone()
            }))
        }))
    }

    #[must_use]
    pub fn transport(&self) -> &dyn CatalogTransport {
        self.transport.as_ref()
    }

    /// The catalog shown now, offline. Call it off the foreground.
    #[must_use]
    pub fn current(&self, data_root: Option<&Path>) -> Arc<Catalog> {
        self.catalog(data_root).current()
    }

    /// Fetches a newer catalog. Blocks on the network: call it off the foreground. A catalog
    /// over the size cap, refused, or older is ignored and the current one kept, with no
    /// failure; only a host that could not be reached or read in full fails.
    ///
    /// # Errors
    ///
    /// Returns [`RefreshFailure`] when the catalog host could not be reached or read in full.
    pub fn refresh(&self, data_root: Option<&Path>) -> Result<Arc<Catalog>, RefreshFailure> {
        // A faulted refresh fails as a host answering with an error does, before the transport,
        // which a build without the catalog keys never asks.
        #[cfg(any(test, feature = "test-support", feature = "verify"))]
        if self.faults.as_ref().is_some_and(|faults| {
            faults
                .answer(crate::verify_faults::Read::CatalogRefresh)
                .is_some()
        }) {
            tracing::warn!("could not refresh the Kitling catalog: failed (a verify fault)");
            return Err(RefreshFailure::Failed);
        }
        let catalog = self.catalog(data_root);
        match catalog.refresh(self.transport()) {
            // The runtime logs why an ignored catalog was ignored.
            Ok(_) => Ok(catalog.current()),
            Err(RefreshError::Fetch(FetchError::Offline(error))) => {
                tracing::info!(%error, "the Kitling catalog host is unreachable");
                Err(RefreshFailure::Offline)
            }
            Err(error) => {
                tracing::warn!(%error, "could not refresh the Kitling catalog");
                Err(RefreshFailure::Failed)
            }
        }
    }
}

/// The private key that signs [`SANDBOX_PICKS`]: a fixed, public test seed, so nothing it signs
/// is trusted outside the sandbox.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
const SANDBOX_PICKS_SEED: [u8; 32] = [0x5a; 32];

/// The sandbox's catalog: a few picks, four of them in the first category, from a repository
/// that does not exist.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
const SANDBOX_PICKS: &str = r#"{"sequence":1,"published":"2026-10-31","entries":[
{"id":"release-notes","name":"Release notes","summary":"Writes release notes from merged changes.","category":"writing","source":"https://github.com/acme/skills","path":"skills/release-notes","commit":"1111111111111111111111111111111111111111","upstreamDigest":"sha256:1111111111111111111111111111111111111111111111111111111111111111","licence":"MIT","reviewed":"2026-10-30"},
{"id":"meeting-notes","name":"Meeting notes","summary":"Turns a transcript into decisions and actions.","category":"writing","source":"https://github.com/acme/skills","path":"skills/meeting-notes","commit":"1111111111111111111111111111111111111111","upstreamDigest":"sha256:2222222222222222222222222222222222222222222222222222222222222222","licence":"MIT","reviewed":"2026-10-30"},
{"id":"plain-english","name":"Plain English","summary":"Rewrites jargon in short, plain sentences.","category":"writing","source":"https://github.com/acme/skills","path":"skills/plain-english","commit":"1111111111111111111111111111111111111111","upstreamDigest":"sha256:4444444444444444444444444444444444444444444444444444444444444444","licence":"MIT","reviewed":"2026-10-30"},
{"id":"commit-messages","name":"Commit messages","summary":"Writes a commit message that says why.","category":"writing","source":"https://github.com/acme/skills","path":"skills/commit-messages","commit":"1111111111111111111111111111111111111111","upstreamDigest":"sha256:5555555555555555555555555555555555555555555555555555555555555555","licence":"MIT","reviewed":"2026-10-30"},
{"id":"code-review","name":"Code review","summary":"Reviews a diff for bugs before it is merged.","category":"coding","source":"https://github.com/acme/skills","path":"skills/code-review","commit":"1111111111111111111111111111111111111111","upstreamDigest":"sha256:3333333333333333333333333333333333333333333333333333333333333333","licence":"MIT","reviewed":"2026-10-30"}
]}"#;

/// A transport with no connection: every fetch fails as offline, before any request is made.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
struct OfflineTransport;

#[cfg(any(test, feature = "test-support", feature = "verify"))]
impl CatalogTransport for OfflineTransport {
    fn open(
        &self,
        _: &str,
        _: runtime::catalog::FetchLimits,
    ) -> Result<Box<dyn std::io::Read + Send>, FetchError> {
        Err(FetchError::Offline(
            "unavailable in the verify sandbox".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::catalog::{CatalogKeys, public_key_of, sign_catalog};
    use runtime::catalog::FetchLimits;
    use std::io::Read;

    const SEED: [u8; 32] = [0x44; 32];
    const URL: &str = "https://catalog.test/kitling-catalog.json";

    struct Serve(Vec<u8>);

    impl CatalogTransport for Serve {
        fn open(&self, url: &str, _: FetchLimits) -> Result<Box<dyn Read + Send>, FetchError> {
            assert_eq!(url, URL);
            Ok(Box::new(std::io::Cursor::new(self.0.clone())))
        }
    }

    fn signed(sequence: u64) -> Vec<u8> {
        let payload = format!(r#"{{"sequence":{sequence},"published":"2026-10-31","entries":[]}}"#);
        sign_catalog(&payload, &SEED).unwrap_or_else(|error| panic!("sign: {error}"))
    }

    /// A newer catalog is saved under the Library's data folder only: nothing outside it (the
    /// per-user support directory included) is read or written, and without a data folder
    /// nothing is saved at all.
    #[test]
    fn the_catalog_lives_under_the_data_folder() {
        let scratch = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let data_root = scratch.path().join("library");
        std::fs::create_dir(&data_root).unwrap_or_else(|error| panic!("{error}"));
        let service = CatalogService::new(
            CatalogConfig {
                keys: CatalogKeys {
                    primary: public_key_of(&SEED).ok(),
                    backup: None,
                },
                bundled: signed(1),
                directory: None,
                url: URL.to_owned(),
            },
            Arc::new(Serve(signed(2))),
        );
        assert_eq!(
            CatalogService::directory_for(&data_root),
            data_root.join("catalog")
        );
        assert_eq!(service.refresh(Some(&data_root)).map(|c| c.sequence), Ok(2));
        let written = walk(scratch.path());
        assert!(
            written
                .iter()
                .all(|path| path.starts_with(data_root.join("catalog"))
                    || *path == data_root.join("catalog")),
            "{written:?}"
        );
        assert!(data_root.join("catalog/kitling-catalog.json").is_file());
        assert_eq!(service.refresh(None).map(|c| c.sequence), Ok(2));
    }

    /// A catalog over the size cap is ignored like a badly signed one: the current catalog stays
    /// and the refresh does not fail ("Couldn't refresh" never shows for it).
    #[test]
    fn an_oversized_catalog_is_ignored_not_a_failure() {
        let service = CatalogService::new(
            CatalogConfig {
                keys: CatalogKeys {
                    primary: public_key_of(&SEED).ok(),
                    backup: None,
                },
                bundled: signed(1),
                directory: None,
                url: URL.to_owned(),
            },
            Arc::new(Serve(vec![
                b' ';
                usize::try_from(
                    domain::catalog::MAX_CATALOG_BYTES
                )
                .unwrap_or_else(|error| panic!("{error}"))
                    + 1
            ])),
        );
        assert_eq!(service.refresh(None).map(|c| c.sequence), Ok(1));
    }

    fn walk(root: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(walk(&path));
            }
            if path.file_name().is_some_and(|name| name != "library") {
                found.push(path);
            }
        }
        found
    }

    /// The sandbox's picks show under their own key, and no production key accepts them.
    #[gpui::test]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "`#[gpui::test]` passes its context by mutable reference"
    )]
    fn the_sandbox_picks_are_trusted_only_in_the_sandbox(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            CatalogService::install_offline_with_picks(cx)
                .unwrap_or_else(|error| panic!("sign the sandbox picks: {error}"));
            let Some(service) = CatalogService::get(cx) else {
                panic!("the catalog service is installed");
            };
            let ids = service
                .current(None)
                .entries
                .iter()
                .map(|entry| entry.id.to_string())
                .collect::<Vec<_>>();
            assert_eq!(
                ids,
                [
                    "release-notes",
                    "meeting-notes",
                    "plain-english",
                    "commit-messages",
                    "code-review"
                ]
            );
        });
        let signed = sign_catalog(SANDBOX_PICKS, &SANDBOX_PICKS_SEED)
            .unwrap_or_else(|error| panic!("sign: {error}"));
        let production =
            domain::catalog::verify_catalog(&signed, &runtime::catalog::PRODUCTION_CATALOG_KEYS);
        assert!(
            matches!(production, Err(domain::catalog::CatalogError::BadSignature)),
            "{production:?}"
        );
    }

    /// A faulted refresh fails as a host answering with an error does; the next one is the
    /// sandbox's own.
    #[gpui::test]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "`#[gpui::test]` passes its context by mutable reference"
    )]
    fn a_faulted_refresh_fails_rather_than_going_offline(cx: &mut gpui::TestAppContext) {
        use crate::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
        cx.update(|cx| {
            CatalogService::install_offline(cx);
            VerifyFaults::install(cx, &[ReadFault::catalog(FaultAnswer::Fail).times(1)]);
            let Some(service) = CatalogService::get(cx) else {
                panic!("the catalog service is installed");
            };
            assert_eq!(
                service.refresh(None).map(|_| ()),
                Err(RefreshFailure::Failed)
            );
            assert_ne!(
                service.refresh(None).map(|_| ()),
                Err(RefreshFailure::Failed),
                "only one refresh was faulted"
            );
        });
    }
}
