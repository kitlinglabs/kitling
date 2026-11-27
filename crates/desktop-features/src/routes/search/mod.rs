//! Global search.

pub(crate) mod global_search_route;
pub(crate) mod global_search_view;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
