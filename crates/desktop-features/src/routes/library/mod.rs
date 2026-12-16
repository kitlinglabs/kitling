//! The Library route: resource collection state, projections, and its session controller.

pub(crate) mod add_from_git;
pub(crate) mod add_from_git_view;
pub(crate) mod git_sheet_preview;
pub(crate) mod harness_line;
pub(crate) mod harness_plugins;
pub(crate) mod install_questions_presenters;
pub(crate) mod install_questions_view;
pub(crate) mod install_sheet;
pub(crate) mod install_sheet_presenters;
pub(crate) mod install_sheet_view;
pub(crate) mod library_changes;
#[cfg(test)]
mod library_collection_tests;
pub(crate) mod library_collection_view;
pub(crate) mod library_presenters;
pub(crate) mod library_projection;
pub(crate) mod library_requests;
pub(crate) mod library_route;
pub(crate) mod library_session_controller;
pub(crate) mod library_status;
pub(crate) mod marketplace_publish_controller;
pub(crate) mod pending_projection;
pub(crate) mod project_page_header;
pub(crate) mod project_trust;
pub(crate) mod project_trust_presenters;
pub(crate) mod project_trust_sheet;
pub(crate) mod publications;
pub(crate) mod request_presenters;
pub(crate) mod share_sheet;
pub(crate) mod share_sheet_view;
pub(crate) mod sheet_dialogs;
pub(crate) mod source_folder;
pub(crate) mod source_folder_view;
pub(crate) mod source_presenters;
pub(crate) mod sources_state;
pub(crate) mod tag_page_header;
pub(crate) mod tag_presenters;
