//! What a one-click install of a git source or plugin carries: the
//! plugin of a marketplace it reads, a repository discovery found, and the `source` proposal it
//! answers.

use desktop_app::supervisor::sources::FetchAuthority;
use domain::upstream::UpstreamName;
use runtime::sources::Marketplace;
use std::sync::Arc;

/// A plugin of a marketplace, to read again, with the flags of the result or marketplace it
/// was installed from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginRef {
    pub(crate) marketplace: Arc<Marketplace>,
    pub(crate) plugin: UpstreamName,
    pub(crate) flags: Vec<engine::marketplace::CatalogFlag>,
}

impl PluginRef {
    /// How the plugin is fetched, every time it is read: anonymously when discovery
    /// found its marketplace ([`Marketplace::anonymous`]), else with the user's authority as
    /// far as the catalog's host and owner allow.
    pub(crate) fn authority(&self) -> FetchAuthority {
        FetchAuthority::of_discovered(self.marketplace.anonymous)
    }
}

/// A repository discovery found (a GitHub search result): fetched with none of the user's
/// authority, every time it is read, and shown with the flags its result carried.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Discovered {
    /// What its owner or name imitates ("⚑ Lookalike").
    pub(crate) flags: Vec<engine::marketplace::CatalogFlag>,
}

/// A `source` proposal an agent or the command line filed, which an install from it answers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceRequestRef {
    /// The proposal's id; the install consumes it.
    pub(crate) id: String,
    /// Who asked, for "Asked by".
    pub(crate) actor: String,
}
