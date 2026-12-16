//! The Discover page (design spec S7): Kitling picks first, then Popular and local search.

pub(crate) mod discover_layout;
pub(crate) mod discover_picks;
pub(crate) mod discover_popular_view;
pub(crate) mod discover_presenters;
pub(crate) mod discover_search;
pub(crate) mod discover_search_view;
pub(crate) mod discover_view;
pub(crate) mod install;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
