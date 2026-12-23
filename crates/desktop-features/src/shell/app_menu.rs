use gpui::{App, Global, Menu, MenuItem, OsAction, SystemMenuType};
use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};

#[cfg(feature = "dev-fps")]
use crate::actions::ToggleFps;
use crate::actions::{
    AddFromGit, CancelEditor, CheckForUpdates, CheckSourcesForUpdates, CloseWindow, FocusSearch,
    ImportResource, MinimizeWindow, NewAgent, NewCommand, NewContext, NewPrompt, NewResource,
    OpenGlobalSearch, Quit, RefreshStatus, ReportProblem, SaveResource, ShowAbout, ShowAgents,
    ShowCommands, ShowContexts, ShowDiscover, ShowEvals, ShowGuide, ShowInstructions, ShowPrompts,
    ShowSettings, ShowSetup, ShowSkills, ShowUsage, ShowWhatsNew, ZoomWindow,
};
use crate::actions::{HideKitling, HideOtherApps, ShowAllApps};
use crate::shell::menu_bar::MenuBarHost;

pub fn install_menus(cx: &mut App) {
    // GPUI derives native menu enabled state from action availability. These
    // global fallbacks keep commands available while the macOS menu bar
    // temporarily owns focus; the active window still handles them first during
    // normal dispatch. Commands that open a view also work from the tray-only
    // state: with no window open they open the main window and replay there.
    // Save and Cancel Editing have no fallback: only an open editor handles
    // them, so they are disabled without one.
    cx.on_action(|action: &ShowAbout, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &CheckForUpdates, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowGuide, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowWhatsNew, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ReportProblem, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowSettings, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowPrompts, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowContexts, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowDiscover, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowUsage, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowEvals, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowSetup, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &NewResource, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &NewAgent, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &NewCommand, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &NewPrompt, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &NewContext, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ImportResource, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &AddFromGit, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &CheckSourcesForUpdates, cx| {
            MenuBarHost::open_window_for(action, cx);
        })
        .on_action(|action: &FocusSearch, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &OpenGlobalSearch, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowSkills, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowAgents, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowCommands, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|action: &ShowInstructions, cx| MenuBarHost::open_window_for(action, cx))
        .on_action(|_: &RefreshStatus, _| {})
        .on_action(|_: &MinimizeWindow, _| {})
        .on_action(|_: &ZoomWindow, _| {})
        .on_action(|_: &CloseWindow, _| {})
        .on_action(|_: &HideKitling, cx| cx.hide())
        .on_action(|_: &HideOtherApps, cx| cx.hide_other_apps())
        .on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    #[cfg(feature = "dev-fps")]
    cx.on_action(|_: &ToggleFps, _| {});

    cx.default_global::<MenuBarState>().installed = true;
    refresh_menus(cx);
}

/// A native menu can't hold a spinner, so while a check of every source runs the File menu's
/// item names the work and is disabled.
pub(crate) const CHECKING_SOURCES: &str = "Checking Sources";

#[derive(Default)]
struct MenuBarState {
    installed: bool,
    source_checks_running: usize,
    open_sheets: usize,
}

impl Global for MenuBarState {}

fn refresh_menus(cx: &mut App) {
    let (installed, checking_sources, sheet_open) = {
        let state = cx.default_global::<MenuBarState>();
        (
            state.installed,
            state.source_checks_running > 0,
            state.open_sheets > 0,
        )
    };
    if installed {
        cx.set_menus(app_menus(checking_sources, sheet_open));
    }
}

pub(crate) fn sheet_opened(cx: &mut App) {
    let count = {
        let state = cx.default_global::<MenuBarState>();
        state.open_sheets += 1;
        state.open_sheets
    };
    if count == 1 {
        refresh_menus(cx);
    }
}

pub(crate) fn sheet_closed(cx: &mut App) {
    let count = {
        let state = cx.default_global::<MenuBarState>();
        state.open_sheets = state.open_sheets.saturating_sub(1);
        state.open_sheets
    };
    if count == 0 {
        refresh_menus(cx);
    }
}

pub(crate) fn source_check_started(cx: &mut App) {
    let running = {
        let state = cx.default_global::<MenuBarState>();
        state.source_checks_running += 1;
        state.source_checks_running
    };
    if running == 1 {
        refresh_menus(cx);
    }
}

#[cfg(test)]
pub(crate) fn source_checks_running(cx: &mut App) -> usize {
    cx.default_global::<MenuBarState>().source_checks_running
}

pub(crate) fn source_check_finished(cx: &mut App) {
    let running = {
        let state = cx.default_global::<MenuBarState>();
        state.source_checks_running = state.source_checks_running.saturating_sub(1);
        state.source_checks_running
    };
    if running == 0 {
        refresh_menus(cx);
    }
}

fn app_menus(checking_sources: bool, sheet_open: bool) -> Vec<Menu> {
    vec![
        Menu {
            name: "Kitling".into(),
            disabled: false,
            items: vec![
                MenuItem::action("About Kitling", ShowAbout).disabled(sheet_open),
                MenuItem::action("Check for Updates", CheckForUpdates).disabled(sheet_open),
                MenuItem::separator(),
                MenuItem::action("Settings", ShowSettings).disabled(sheet_open),
                MenuItem::separator(),
                MenuItem::os_submenu("Services", SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action("Hide Kitling", HideKitling),
                MenuItem::action("Hide Others", HideOtherApps),
                MenuItem::action("Show All", ShowAllApps),
                MenuItem::separator(),
                MenuItem::action("Quit Kitling", Quit),
            ],
        },
        Menu {
            name: "File".into(),
            disabled: false,
            items: vec![
                MenuItem::action("New", NewResource).disabled(sheet_open),
                MenuItem::action("New Agent", NewAgent).disabled(sheet_open),
                MenuItem::action("New Command", NewCommand).disabled(sheet_open),
                MenuItem::action("New Prompt", NewPrompt).disabled(sheet_open),
                MenuItem::action("New Context", NewContext).disabled(sheet_open),
                MenuItem::action("Run Setup Again", ShowSetup).disabled(sheet_open),
                MenuItem::action("Import", ImportResource).disabled(sheet_open),
                MenuItem::action("Add from Git", AddFromGit).disabled(sheet_open),
                if checking_sources {
                    MenuItem::action(CHECKING_SOURCES, CheckSourcesForUpdates).disabled(true)
                } else {
                    MenuItem::action("Check Sources for Updates", CheckSourcesForUpdates)
                        .disabled(sheet_open)
                },
                MenuItem::separator(),
                MenuItem::action("Save", SaveResource),
                MenuItem::action("Cancel Editing", CancelEditor),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
            ],
        },
        Menu {
            name: "Edit".into(),
            disabled: false,
            items: vec![
                MenuItem::os_action("Undo", Undo, OsAction::Undo),
                MenuItem::os_action("Redo", Redo, OsAction::Redo),
                MenuItem::separator(),
                MenuItem::os_action("Cut", Cut, OsAction::Cut),
                MenuItem::os_action("Copy", Copy, OsAction::Copy),
                MenuItem::os_action("Paste", Paste, OsAction::Paste),
                MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
                MenuItem::separator(),
                MenuItem::action("Find", FocusSearch).disabled(sheet_open),
                MenuItem::action("Search Library", OpenGlobalSearch).disabled(sheet_open),
            ],
        },
        Menu {
            name: "View".into(),
            disabled: false,
            items: view_menu_items(sheet_open),
        },
        Menu {
            name: "Window".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Minimize", MinimizeWindow).disabled(sheet_open),
                MenuItem::action("Zoom", ZoomWindow).disabled(sheet_open),
                MenuItem::separator(),
                MenuItem::action("Close Window", CloseWindow),
            ],
        },
        Menu {
            name: "Help".into(),
            disabled: false,
            items: vec![
                MenuItem::action("Kitling Guide", ShowGuide).disabled(sheet_open),
                MenuItem::action("What’s New in Kitling", ShowWhatsNew).disabled(sheet_open),
                MenuItem::action("Report a Problem…", ReportProblem).disabled(sheet_open),
                MenuItem::action("Check for Updates", CheckForUpdates).disabled(sheet_open),
                MenuItem::separator(),
                MenuItem::action("About Kitling", ShowAbout).disabled(sheet_open),
            ],
        },
    ]
}

fn view_menu_items(sheet_open: bool) -> Vec<MenuItem> {
    let items = vec![
        MenuItem::action("Skills", ShowSkills).disabled(sheet_open),
        MenuItem::action("Agents", ShowAgents).disabled(sheet_open),
        MenuItem::action("Commands", ShowCommands).disabled(sheet_open),
        MenuItem::action("Instructions", ShowInstructions).disabled(sheet_open),
        MenuItem::action("Prompts", ShowPrompts).disabled(sheet_open),
        MenuItem::action("Contexts", ShowContexts).disabled(sheet_open),
        MenuItem::action("Discover", ShowDiscover).disabled(sheet_open),
        MenuItem::action("Usage", ShowUsage).disabled(sheet_open),
        MenuItem::action("Evals", ShowEvals).disabled(sheet_open),
        MenuItem::separator(),
        MenuItem::action("Refresh Status", RefreshStatus).disabled(sheet_open),
    ];
    #[cfg(feature = "dev-fps")]
    let mut items = items;
    #[cfg(feature = "dev-fps")]
    {
        items.push(MenuItem::separator());
        items.push(MenuItem::action("FPS Monitor", ToggleFps));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu_actions() -> Vec<(String, String, String)> {
        app_menus(false, false)
            .into_iter()
            .flat_map(|menu| {
                let menu_name = menu.name.to_string();
                menu.items.into_iter().filter_map(move |item| match item {
                    MenuItem::Action { name, action, .. } => Some((
                        menu_name.clone(),
                        name.to_string(),
                        action.name().to_owned(),
                    )),
                    _ => None,
                })
            })
            .collect()
    }

    fn has_item(menu: &str, item: &str, action: &dyn gpui::Action) -> bool {
        menu_actions().iter().any(|(menu_name, name, action_name)| {
            menu_name == menu && name == item && action_name == action.name()
        })
    }

    #[test]
    fn while_sources_are_checked_the_file_menu_says_so_and_cannot_start_another() {
        let file = app_menus(true, false)
            .into_iter()
            .find(|menu| menu.name == "File")
            .unwrap_or_else(|| panic!("a File menu"));
        let checking = file
            .items
            .iter()
            .find_map(|item| match item {
                MenuItem::Action { name, disabled, .. } if name == CHECKING_SOURCES => {
                    Some(*disabled)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the checking item"));
        assert!(checking, "disabled while it runs");
        assert!(has_item(
            "File",
            "Check Sources for Updates",
            &CheckSourcesForUpdates
        ));
    }

    #[test]
    fn menus_reopen_setup_browse_contexts_and_search_everything() {
        assert!(has_item(
            "File",
            "Run Setup Again",
            &crate::actions::ShowSetup
        ));
        assert!(has_item("View", "Contexts", &crate::actions::ShowContexts));
        assert!(has_item("View", "Discover", &ShowDiscover));
        assert!(has_item("View", "Usage", &ShowUsage));
        assert!(has_item("View", "Skills", &ShowSkills));
        assert!(has_item("View", "Agents", &ShowAgents));
        assert!(has_item("View", "Commands", &ShowCommands));
        assert!(has_item("View", "Instructions", &ShowInstructions));
        assert!(
            has_item("Help", "Check for Updates", &CheckForUpdates),
            "the update notice sends people to Help"
        );
        assert!(
            !menu_actions()
                .iter()
                .any(|(_, name, _)| name == "Approvals"),
            "there is no Approvals page"
        );
        assert!(has_item("File", "Add from Git", &AddFromGit));
        assert!(
            has_item("File", "Check Sources for Updates", &CheckSourcesForUpdates),
            "the update check of sources, apart from Kitling's own Check for Updates"
        );
        assert!(has_item("Kitling", "Check for Updates", &CheckForUpdates));
        assert!(has_item("Help", "Kitling Guide", &ShowGuide));
        assert!(has_item("Help", "What’s New in Kitling", &ShowWhatsNew));
        assert!(
            has_item("Help", "Report a Problem…", &ReportProblem),
            "the native menu's item opens a sheet, so it ends in an ellipsis"
        );
        assert!(
            has_item("Edit", "Find", &FocusSearch),
            "⌘F finds in the page"
        );
        assert!(
            has_item("Edit", "Search Library", &OpenGlobalSearch),
            "⌘K searches the whole Library"
        );
        assert!(
            !menu_actions()
                .iter()
                .any(|(_, name, _)| name == "Find in Library"),
            "search covers Prompts and Contexts, not only the Library"
        );
    }

    #[test]
    fn open_sheet_disables_parent_window_menu_items_but_keeps_edit_and_save() {
        let menus = app_menus(false, true);
        let is_disabled = |menu_name: &str, item_name: &str| {
            menus
                .iter()
                .find(|m| m.name == menu_name)
                .and_then(|m| {
                    m.items.iter().find_map(|item| match item {
                        MenuItem::Action { name, disabled, .. } if name == item_name => {
                            Some(*disabled)
                        }
                        _ => None,
                    })
                })
                .unwrap_or_else(|| panic!("missing {menu_name} -> {item_name}"))
        };
        assert!(is_disabled("File", "New"));
        assert!(is_disabled("Edit", "Search Library"));
        assert!(is_disabled("View", "Prompts"));
        assert!(!is_disabled("File", "Save"));
        assert!(!is_disabled("File", "Cancel Editing"));
        assert!(!is_disabled("Edit", "Copy"));
        assert!(!is_disabled("Edit", "Paste"));
    }
}
