//! Kitling's GitHub Release update source: the production release port.

use gpui_updater::{GitHubSource, UpdateSource};

pub(crate) const RELEASE_OWNER: &str = "kitlinglabs";
pub(crate) const RELEASE_REPOSITORY: &str = "kitling";

pub(crate) fn github_releases() -> Box<dyn UpdateSource> {
    Box::new(
        GitHubSource::new(RELEASE_OWNER, RELEASE_REPOSITORY)
            .asset_contains("macos")
            .asset_contains("ARM64")
            .asset_contains(".dmg")
            .with_checksums("SHA256SUMS")
            .with_minisig(),
    )
}

#[cfg(test)]
mod tests {
    use super::{RELEASE_OWNER, RELEASE_REPOSITORY};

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
