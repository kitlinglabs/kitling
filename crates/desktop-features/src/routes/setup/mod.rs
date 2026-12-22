//! First-run setup.

pub(crate) mod setup_agents_view;
pub(crate) mod setup_presenters;
pub(crate) mod setup_review_view;
pub(crate) mod setup_route;
pub(crate) mod setup_sources;
pub(crate) mod setup_sources_view;
pub(crate) mod setup_view;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
