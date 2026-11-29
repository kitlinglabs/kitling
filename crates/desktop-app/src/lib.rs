//! The desktop's application layer: sessions, query state, the supervisor that owns each
//! Library runtime on behalf of the GPUI windows, and the ports (`host`) the composition root
//! fills with adapters. It never renders and never names presentation or an adapter.

pub mod account;
pub mod account_session;
pub mod agent_setup;
pub mod catalog;
pub mod content_authoring;
pub mod diagnostics;
pub mod eval_drafts;
pub mod eval_harnesses;
pub mod eval_runs;
pub mod github_connection;
pub mod github_session;
pub mod host;
pub mod library_queries;
pub mod library_session;
pub mod library_status;
#[cfg(any(test, feature = "test-support"))]
pub mod library_test_support;
pub mod library_watch;
pub mod navigation;
pub mod navigation_history;
pub mod paged_collection;
pub mod preference_writer;
pub mod preferences;
pub mod query_state;
pub mod resource_edit_session;
pub mod resource_inspector_session;
pub mod resource_mutations;
#[cfg(any(test, feature = "test-support"))]
pub mod resource_test_support;
pub mod revision_diff;
pub mod save_admission;
pub mod setup;
pub mod supervisor;
pub mod updater;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub mod verify_faults;
pub mod workspace_selection;

/// Parses a test literal into a validated identifier, panicking on an invalid fixture.
///
/// # Panics
///
/// Panics when `value` is not a valid identifier.
#[cfg(any(test, feature = "test-support"))]
pub fn test_id<T>(value: impl Into<String>) -> T
where
    T: TryFrom<String, Error = domain::errors::ValidationError>,
{
    T::try_from(value.into()).unwrap_or_else(|error| panic!("invalid test identifier: {error}"))
}
