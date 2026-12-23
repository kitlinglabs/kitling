//! The Resources route: detail, inspection, editing, and deletion of one Resource.

pub(crate) mod delete_sheet_presenters;
pub(crate) mod delete_sheet_view;
pub(crate) mod publish;
#[cfg(test)]
mod resource_detail_tests;
pub(crate) mod resource_inspector;
pub(crate) mod resource_presenters;
pub(crate) mod resource_route;
pub(crate) mod resource_route_view;
pub(crate) mod run_with;
pub(crate) mod selection;
mod taken_copy_review;
#[cfg(any(test, feature = "test-support", feature = "verify"))]
pub(crate) mod verify_scenarios;
pub(crate) mod version_history;
pub(crate) mod version_history_view;
pub(crate) mod version_picker;
