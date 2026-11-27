//! Top-level pages the shell navigates between.

pub(crate) mod contexts;
pub(crate) mod discover;
pub(crate) mod evals;
pub(crate) mod library;
pub(crate) mod paged_query_collection;
pub(crate) mod prompts;
pub(crate) mod resource_editor;
pub(crate) mod resources;
pub(crate) mod search;
pub(crate) mod settings;
pub(crate) mod setup;
pub(crate) mod usage;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
