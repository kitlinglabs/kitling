//! Followed marketplaces.
//!
//! A Library follows a marketplace by its catalog repository. The daily update check reads the
//! catalog and records which plugins it lists; a plugin listed now that the user has not seen is
//! offered (a notification and a "New" mark in Discover), never installed. Follows are
//! machine-local rows outside authority, like update checks: they publish nothing.

use std::collections::BTreeSet;

use domain::upstream::{CommitId, ProposedSource};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FollowedMarketplace {
    pub catalog: ProposedSource,
    pub followed_at_ms: i64,
    pub catalog_commit: Option<CommitId>,
    /// The plugin names the catalog listed at that read. Untrusted names.
    pub catalog_plugins: BTreeSet<String>,
    pub seen_plugins: Option<BTreeSet<String>>,
    pub checked_at_ms: Option<i64>,
    pub notified_at_ms: Option<i64>,
}

impl FollowedMarketplace {
    /// Whether the daily check should read the catalog at `now_ms`: never read, or last read a
    /// day or more ago.
    #[must_use]
    pub const fn is_due(&self, now_ms: i64) -> bool {
        match self.checked_at_ms {
            None => true,
            Some(at) => now_ms.saturating_sub(at) >= crate::upstream::UPDATE_CHECK_INTERVAL_MS,
        }
    }

    #[must_use]
    pub const fn may_notify(&self, now_ms: i64) -> bool {
        match self.notified_at_ms {
            None => true,
            Some(at) => now_ms.saturating_sub(at) >= crate::upstream::UPDATE_CHECK_INTERVAL_MS,
        }
    }

    #[must_use]
    pub fn installed_from<'a>(
        &self,
        sources: impl IntoIterator<Item = &'a domain::upstream::UpstreamSourceKind>,
    ) -> BTreeSet<&'a str> {
        let key = marketplace_key(&self.catalog);
        sources
            .into_iter()
            .filter_map(|kind| match kind {
                domain::upstream::UpstreamSourceKind::Marketplace {
                    catalog, plugin, ..
                } if marketplace_key(catalog) == key => Some(plugin.as_str()),
                _ => None,
            })
            .collect()
    }

    #[must_use]
    pub fn new_plugins<'a>(&'a self, installed: &BTreeSet<&str>) -> Vec<&'a str> {
        let Some(seen) = &self.seen_plugins else {
            return Vec::new();
        };
        self.catalog_plugins
            .iter()
            .filter(|name| !seen.contains(*name) && !installed.contains(name.as_str()))
            .map(String::as_str)
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MarketplaceFollowWrite {
    Follow {
        catalog: ProposedSource,
        at_ms: i64,
        read: Option<(CommitId, BTreeSet<String>)>,
    },
    Unfollow {
        catalog: ProposedSource,
    },
    Checked {
        catalog: ProposedSource,
        at_ms: i64,
        commit: CommitId,
        plugins: BTreeSet<String>,
    },
    Seen {
        catalog: ProposedSource,
        plugins: BTreeSet<String>,
    },
    Notified {
        catalog: ProposedSource,
        at_ms: i64,
    },
}

impl MarketplaceFollowWrite {
    #[must_use]
    pub const fn catalog(&self) -> &ProposedSource {
        match self {
            Self::Follow { catalog, .. }
            | Self::Unfollow { catalog }
            | Self::Checked { catalog, .. }
            | Self::Seen { catalog, .. }
            | Self::Notified { catalog, .. } => catalog,
        }
    }

    #[must_use]
    pub const fn is_users_decision(&self) -> bool {
        matches!(
            self,
            Self::Follow { .. } | Self::Unfollow { .. } | Self::Seen { .. }
        )
    }
}

#[must_use]
pub fn marketplace_key(catalog: &ProposedSource) -> String {
    catalog.path.as_ref().map_or_else(
        || catalog.url.identity(),
        |path| format!("{}/{path}", catalog.url.identity()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn followed(listed: &[&str], seen: Option<&[&str]>) -> FollowedMarketplace {
        FollowedMarketplace {
            catalog: ProposedSource::parse("https://github.com/acme/marketplace", None, None)
                .unwrap_or_else(|error| panic!("catalog: {error}")),
            followed_at_ms: 1,
            catalog_commit: None,
            catalog_plugins: names(listed),
            seen_plugins: seen.map(names),
            checked_at_ms: None,
            notified_at_ms: None,
        }
    }

    #[test]
    fn new_plugins_are_listed_unseen_and_not_installed() {
        let marketplace = followed(&["deploy", "lint", "review"], Some(&["review"]));
        assert_eq!(
            marketplace.new_plugins(&BTreeSet::new()),
            ["deploy", "lint"]
        );
        assert_eq!(
            marketplace.new_plugins(&BTreeSet::from(["lint"])),
            ["deploy"],
            "an installed plugin is not offered"
        );
    }

    #[test]
    fn nothing_is_new_before_the_first_read() {
        let marketplace = followed(&["deploy"], None);
        assert!(marketplace.new_plugins(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn only_following_choices_are_the_users() {
        let catalog = followed(&[], None).catalog;
        assert!(
            MarketplaceFollowWrite::Unfollow {
                catalog: catalog.clone()
            }
            .is_users_decision()
        );
        assert!(!MarketplaceFollowWrite::Notified { catalog, at_ms: 0 }.is_users_decision());
    }
}
