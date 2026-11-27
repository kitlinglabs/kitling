//! Kitling's GitHub Release update source: the production release port.

use gpui_updater::{GitHubSource, UpdateSource};

/// The public repository the release workflow publishes to (decision 7 in
/// `docs/desktop-release-plan.md`). The source repository is private, so its releases 404 for
/// anonymous update checks.
pub(crate) const RELEASE_OWNER: &str = "kitling";
pub(crate) const RELEASE_REPOSITORY: &str = "releases";

/// Kitling's GitHub Releases: the production release source.
pub(crate) fn github_releases() -> Box<dyn UpdateSource> {
    Box::new(
        GitHubSource::new(RELEASE_OWNER, RELEASE_REPOSITORY)
            .asset_contains("macos")
            .asset_contains(".dmg")
            .with_checksums("SHA256SUMS"),
    )
}

#[cfg(test)]
mod tests {
    use super::{RELEASE_OWNER, RELEASE_REPOSITORY};

    /// The updater reads the repository the release workflow publishes to; if the two drift
    /// apart, every update check 404s.
    #[test]
    fn releases_feed_is_the_public_repository_the_release_workflow_publishes_to() {
        let workflow = include_str!("../../../../.github/workflows/release.yml");
        let published_to = workflow
            .lines()
            .filter_map(|line| line.trim().strip_prefix("repository: "))
            .collect::<Vec<_>>();

        assert_eq!(published_to, ["kitling/releases"]);
        assert_eq!(
            format!("{RELEASE_OWNER}/{RELEASE_REPOSITORY}"),
            published_to[0]
        );
    }
}
