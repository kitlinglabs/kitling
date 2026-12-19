//! What a one-click install of a git source or plugin carries.

use desktop_app::supervisor::sources::FetchAuthority;
use domain::upstream::UpstreamName;
use runtime::sources::Marketplace;
use std::sync::Arc;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PluginRef {
    pub(crate) marketplace: Arc<Marketplace>,
    pub(crate) plugin: UpstreamName,
    pub(crate) flags: Vec<engine::marketplace::CatalogFlag>,
}

impl PluginRef {
    pub(crate) fn authority(&self) -> FetchAuthority {
        FetchAuthority::of_discovered(self.marketplace.anonymous)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Discovered {
    pub(crate) flags: Vec<engine::marketplace::CatalogFlag>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceRequestRef {
    pub(crate) id: String,
    pub(crate) actor: String,
}
