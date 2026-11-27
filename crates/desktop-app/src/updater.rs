//! The updater configuration and the release-source port it checks.

use gpui_updater::Version;
use gpui_updater::{EngineConfig, Release, UpdateSource, Updater, Verification};

/// Where this build's releases come from; the composition root installs it (see
/// [`crate::host::Host::releases`]).
pub(crate) type Releases = std::sync::Arc<dyn Fn() -> Box<dyn UpdateSource> + Send + Sync>;

/// The updater for this build, checking `releases`.
pub fn new(
    source_version: Version,
    releases: &Releases,
    cx: &mut gpui::Context<Updater>,
) -> Updater {
    let config = EngineConfig::new(source_version).verification(Verification::Checksum);
    Updater::new(releases(), config, cx)
}

/// The release source of a process with no network (tests, the verify sandbox): every check
/// fails at once, so nothing is ever downloaded or installed.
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
}
