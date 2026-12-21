//! The desktop window shell: layout, navigation, menus, and window lifecycle.

pub mod app_menu;
pub mod app_window;
pub mod approval_links;
pub(crate) mod change_notices;
pub(crate) mod desktop_render;
pub mod desktop_shell;
pub(crate) mod editor_lifecycle;
pub(crate) mod layout;
pub(crate) mod library_link;
pub mod menu_bar;
pub(crate) mod native_sheet;
pub(crate) mod navigation;
pub(crate) mod navigation_controller;
pub mod notifications;
pub(crate) mod numbered_copies;
pub(crate) mod plugin_duplicate_cleanup;
pub(crate) mod primary_sidebar;
pub(crate) mod problem_toast;
pub(crate) mod project_menu;
pub mod prompt;
#[cfg(test)]
mod responsive_layout_tests;
pub(crate) mod route_events;
pub(crate) mod setup_toasts;
pub(crate) mod sheet_dialogs;
pub(crate) mod shell_state;
pub mod source_notifications;
