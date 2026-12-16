//! Bringing things into the Library: the Install sheet, one-click installs from git, and a
//! harness's plugins brought in one after another ([`install_controller::InstallFlow`]).

pub(crate) mod harness_plugins;
pub(crate) mod harness_plugins_controller;
pub(crate) mod install_controller;
pub(crate) mod install_questions_presenters;
pub(crate) mod install_questions_view;
pub(crate) mod install_sheet;
pub(crate) mod install_sheet_presenters;
pub(crate) mod install_sheet_view;
pub(crate) mod one_click_install;
