//! The updater configuration and the release-source port it checks.

use gpui_updater::Version;
use gpui_updater::{EngineConfig, Release, UpdateSource, Updater, Verification};

/// Ed25519 minisign public key matching the private key used by `.github/workflows/release.yml`.
pub const MINISIGN_PUBLIC_KEY: &str = "RWQURBWE/9iVB3XGfB+cXnpip1/ukODm6CvT7zGbMX4PD7uHPXBvKehW";

pub(crate) type Releases = std::sync::Arc<dyn Fn() -> Box<dyn UpdateSource> + Send + Sync>;

pub fn new(
    source_version: Version,
    releases: &Releases,
    cx: &mut gpui::Context<Updater>,
) -> Updater {
    let config = EngineConfig::new(source_version)
        .minisign_public_key(MINISIGN_PUBLIC_KEY)
        .verification(Verification::Strict);
    Updater::new(releases(), config, cx)
}

pub(crate) struct SandboxedSource;

impl UpdateSource for SandboxedSource {
    fn fetch_latest(&self) -> gpui_updater::Result<Release> {
        tracing::info!("verify sandbox: not checking for updates");
        Err(gpui_updater::Error::Http(
            "unavailable in the verify sandbox".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::AppContext as _;
    use gpui_updater::UpdateStatus;

    #[gpui::test]
    fn a_sandboxed_updater_checks_nothing(cx: &mut gpui::TestAppContext) {
        let releases: Releases =
            std::sync::Arc::new(|| Box::new(SandboxedSource) as Box<dyn UpdateSource>);
        let updater = cx.new(|cx| new(Version::new(0, 0, 1), &releases, cx));
        updater.update(cx, Updater::check);
        cx.run_until_parked();
        updater.read_with(cx, |updater, _| match updater.status() {
            UpdateStatus::Errored(error) => {
                assert!(error.contains("verify sandbox"), "{error}");
            }
            other => panic!("expected the check to fail in the sandbox, got {other:?}"),
        });
    }

    struct UnsignedReleaseSource;

    impl UpdateSource for UnsignedReleaseSource {
        fn fetch_latest(&self) -> gpui_updater::Result<Release> {
            Ok(Release {
                version: Version::new(0, 9, 0),
                notes: None,
                asset: gpui_updater::Asset {
                    name: "Kitling-0.9.0-macos-ARM64.dmg".to_owned(),
                    url: "https://github.com/kitlinglabs/kitling/releases/download/v0.9.0/Kitling-0.9.0-macos-ARM64.dmg"
                        .to_owned(),
                    size: 1024,
                },
                signature: None,
                signature_url: None,
                sha256: Some("0".repeat(64)),
            })
        }
    }

    #[gpui::test]
    fn an_unsigned_release_is_refused_under_strict_verification(cx: &mut gpui::TestAppContext) {
        let releases: Releases =
            std::sync::Arc::new(|| Box::new(UnsignedReleaseSource) as Box<dyn UpdateSource>);
        let updater = cx.new(|cx| new(Version::new(0, 1, 0), &releases, cx));
        updater.update(cx, Updater::check);
        cx.run_until_parked();
        updater.read_with(cx, |updater, _| match updater.status() {
            UpdateStatus::Errored(error) => {
                assert!(
                    error.to_lowercase().contains("signature"),
                    "expected missing-signature refusal, got {error}"
                );
            }
            other => {
                panic!("expected strict verification to reject unsigned release, got {other:?}")
            }
        });
    }
}
