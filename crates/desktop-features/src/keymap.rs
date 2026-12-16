//! The application's keyboard shortcuts and the Quit handler.

use gpui::{App, KeyBinding};

#[cfg(feature = "dev-fps")]
use crate::actions::ToggleFps;
use crate::actions::{
    CancelEditor, ChooseProjectFolder, CloseResourceDetails, CloseWindow, ConfirmProjectTrust,
    FocusSearch, ImportResource, MinimizeWindow, NavigateBack, NavigateForward, NewResource,
    OpenGlobalSearch, OpenSelectedResource, Quit, RefreshStatus, SaveResource, SelectFirstResource,
    SelectLastResource, SelectNextResource, SelectPreviousResource, SelectResourceLeft,
    SelectResourceRight, ShowContexts, ShowPrompts, ShowSettings, ShowSkills,
};
use crate::routes::contexts::context_view::CONTEXT_LIST_CONTEXT;
use crate::routes::library::library_route::{RESOURCE_GRID_CONTEXT, RESOURCE_LIST_CONTEXT};
use crate::routes::library::project_trust_sheet::PROJECT_TRUST_CONTEXT;
use crate::routes::prompts::prompt_view::{PROMPT_EDITOR_CONTEXT, PROMPT_LIST_CONTEXT};
use crate::routes::resources::resource_route::detail_view::{
    RESOURCE_EDITING_CONTEXT, VERSION_HISTORY_CONTEXT, VERSION_PREVIEW_CONTEXT,
};

pub fn quit(_: &Quit, cx: &mut App) {
    crate::shell::editor_lifecycle::request_quit(cx);
}

fn list_navigation(context: &str) -> [KeyBinding; 5] {
    [
        KeyBinding::new("up", SelectPreviousResource, Some(context)),
        KeyBinding::new("down", SelectNextResource, Some(context)),
        KeyBinding::new("home", SelectFirstResource, Some(context)),
        KeyBinding::new("end", SelectLastResource, Some(context)),
        KeyBinding::new("enter", OpenSelectedResource, Some(context)),
    ]
}

fn multi_select(context: &str) -> [KeyBinding; 4] {
    [
        KeyBinding::new(
            "space",
            crate::actions::ToggleResourceSelected,
            Some(context),
        ),
        KeyBinding::new(
            "shift-up",
            crate::actions::ExtendResourceSelectionUp,
            Some(context),
        ),
        KeyBinding::new(
            "shift-down",
            crate::actions::ExtendResourceSelectionDown,
            Some(context),
        ),
        KeyBinding::new("cmd-a", crate::actions::SelectAllResources, Some(context)),
    ]
}

#[expect(
    clippy::too_many_lines,
    reason = "one flat list of bindings, read top to bottom"
)]
#[must_use]
pub fn app_key_bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        // The sidebar's pages, top to bottom.
        KeyBinding::new("cmd-1", ShowSkills, Some("Kitling")),
        KeyBinding::new("cmd-2", crate::actions::ShowAgents, Some("Kitling")),
        KeyBinding::new("cmd-3", crate::actions::ShowCommands, Some("Kitling")),
        KeyBinding::new("cmd-4", crate::actions::ShowInstructions, Some("Kitling")),
        KeyBinding::new("cmd-5", ShowPrompts, Some("Kitling")),
        KeyBinding::new("cmd-6", ShowContexts, Some("Kitling")),
        KeyBinding::new("cmd-7", crate::actions::ShowDiscover, Some("Kitling")),
        KeyBinding::new("cmd-8", crate::actions::ShowUsage, Some("Kitling")),
        KeyBinding::new("cmd-9", crate::actions::ShowEvals, Some("Kitling")),
        KeyBinding::new(
            "cmd-r",
            crate::actions::RunEvals,
            Some(crate::routes::evals::evals_view::EVALS_CONTEXT),
        ),
        KeyBinding::new(
            "cmd-.",
            crate::actions::StopEvals,
            Some(crate::routes::evals::evals_view::EVALS_CONTEXT),
        ),
        // The Run popover: Return starts its primary button (Run N trials, or Done).
        KeyBinding::new(
            "enter",
            crate::actions::ConfirmRunPopover,
            Some(crate::routes::evals::evals_view::RUN_POPOVER_CONTEXT),
        ),
        // The try viewer, Quick Look–style: Space opens and closes it, ← → move between tries.
        KeyBinding::new(
            "space",
            crate::actions::OpenTry,
            Some(crate::routes::evals::evals_view::EVALS_CONTEXT),
        ),
        KeyBinding::new(
            "space",
            crate::actions::CloseTry,
            Some(crate::routes::evals::evals_view::TRY_VIEWER_CONTEXT),
        ),
        KeyBinding::new(
            "escape",
            crate::actions::CloseTry,
            Some(crate::routes::evals::evals_view::TRY_VIEWER_CONTEXT),
        ),
        KeyBinding::new(
            "left",
            crate::actions::PreviousTry,
            Some(crate::routes::evals::evals_view::TRY_VIEWER_CONTEXT),
        ),
        KeyBinding::new(
            "right",
            crate::actions::NextTry,
            Some(crate::routes::evals::evals_view::TRY_VIEWER_CONTEXT),
        ),
        KeyBinding::new("cmd-,", ShowSettings, Some("Kitling")),
        KeyBinding::new("cmd-f", FocusSearch, Some("Kitling")),
        KeyBinding::new("cmd-k", OpenGlobalSearch, Some("Kitling")),
        #[cfg(feature = "dev-fps")]
        KeyBinding::new("cmd-alt-f", ToggleFps, Some("Kitling")),
        KeyBinding::new("cmd-shift-r", RefreshStatus, Some("Kitling")),
        KeyBinding::new("cmd-[", NavigateBack, Some("Kitling")),
        KeyBinding::new("cmd-]", NavigateForward, Some("Kitling")),
        KeyBinding::new("cmd-n", NewResource, Some("Kitling")),
        KeyBinding::new("cmd-o", ChooseProjectFolder, Some("Kitling")),
        KeyBinding::new("cmd-shift-i", ImportResource, Some("Kitling")),
        // ⌥⌘I and ⌥⌘R. In debug builds gpui-component binds ⌥⌘I to its inspector with no
        // context; this binding's "Kitling" context makes it win inside a window.
        KeyBinding::new("cmd-alt-i", crate::actions::AddFromGit, Some("Kitling")),
        KeyBinding::new(
            "cmd-alt-r",
            crate::actions::CheckSourcesForUpdates,
            Some("Kitling"),
        ),
        KeyBinding::new("cmd-s", SaveResource, Some("Kitling")),
        KeyBinding::new("cmd-s", SaveResource, Some("ResourceEditor")),
        KeyBinding::new("cmd-s", SaveResource, Some("CreateResourceEditor")),
        KeyBinding::new("escape", CancelEditor, Some("CreateResourceEditor")),
        KeyBinding::new("escape", CancelEditor, Some("CreateResourceEditor > Input")),
        KeyBinding::new("cmd-.", CancelEditor, Some("CreateResourceEditor")),
        KeyBinding::new("cmd-.", CancelEditor, Some("ResourceEditor")),
        KeyBinding::new("cmd-.", gpui_component::dialog::Cancel, Some("Dialog")),
        KeyBinding::new("cmd-enter", SaveResource, Some("CreateResourceEditor")),
        KeyBinding::new(
            "cmd-enter",
            crate::actions::ContinueSetup,
            Some(crate::routes::setup::setup_view::SETUP_CONTEXT),
        ),
        KeyBinding::new(
            "enter",
            crate::actions::ContinueSetup,
            Some("Setup && !Input"),
        ),
        KeyBinding::new(
            "cmd-enter",
            crate::actions::ContinueSetup,
            Some("Setup > Input"),
        ),
        // A trust grant takes ⌘Return, never a bare Return.
        KeyBinding::new(
            "cmd-enter",
            ConfirmProjectTrust,
            Some(PROJECT_TRUST_CONTEXT),
        ),
        KeyBinding::new(
            "cmd-enter",
            crate::actions::ConfirmInstall,
            Some(crate::routes::discover::install::install_sheet_view::INSTALL_CONTEXT),
        ),
        KeyBinding::new(
            "cmd-enter",
            SaveResource,
            Some("CreateResourceEditor > Input"),
        ),
    ];
    bindings.extend(list_navigation(RESOURCE_LIST_CONTEXT));
    bindings.extend(list_navigation(RESOURCE_GRID_CONTEXT));
    bindings.extend([
        KeyBinding::new("left", SelectResourceLeft, Some(RESOURCE_GRID_CONTEXT)),
        KeyBinding::new("right", SelectResourceRight, Some(RESOURCE_GRID_CONTEXT)),
    ]);
    // Selecting several Resources: Space toggles
    // the row, Shift+↑/↓ extend from the anchor, ⌘A selects every shown row.
    bindings.extend(multi_select(RESOURCE_LIST_CONTEXT));
    bindings.extend(multi_select(RESOURCE_GRID_CONTEXT));
    bindings.extend(list_navigation(PROMPT_LIST_CONTEXT));
    bindings.push(KeyBinding::new(
        "space",
        OpenSelectedResource,
        Some(PROMPT_LIST_CONTEXT),
    ));
    bindings.extend([
        KeyBinding::new(
            "up",
            SelectPreviousResource,
            Some(crate::routes::evals::evals_view::EVALS_CONTEXT),
        ),
        KeyBinding::new(
            "down",
            SelectNextResource,
            Some(crate::routes::evals::evals_view::EVALS_CONTEXT),
        ),
    ]);
    bindings.extend(list_navigation(CONTEXT_LIST_CONTEXT));
    bindings.extend([
        KeyBinding::new("space", OpenSelectedResource, Some(CONTEXT_LIST_CONTEXT)),
        KeyBinding::new("escape", CloseResourceDetails, Some("Kitling")),
        // Escape while editing the details cancels the edit, as in the editor sheet, instead of
        // closing them.
        KeyBinding::new("escape", CancelEditor, Some(RESOURCE_EDITING_CONTEXT)),
        // Escape on a Discover detail returns to the cards; with none open, it leaves a
        // marketplace, or a search for the picks.
        KeyBinding::new(
            "escape",
            crate::actions::CloseDiscoverDetail,
            Some(crate::routes::discover::discover_view::DISCOVER_DETAIL_CONTEXT),
        ),
        // The arrow keys move between Discover's cards.
        KeyBinding::new(
            "up",
            SelectPreviousResource,
            Some(crate::routes::discover::discover_view::DISCOVER_RESULTS_CONTEXT),
        ),
        KeyBinding::new(
            "down",
            SelectNextResource,
            Some(crate::routes::discover::discover_view::DISCOVER_RESULTS_CONTEXT),
        ),
        // A grid's row is several cards: ← and → move one card, ↑ and ↓ one row.
        KeyBinding::new(
            "left",
            SelectResourceLeft,
            Some(crate::routes::discover::discover_view::DISCOVER_RESULTS_CONTEXT),
        ),
        KeyBinding::new(
            "right",
            SelectResourceRight,
            Some(crate::routes::discover::discover_view::DISCOVER_RESULTS_CONTEXT),
        ),
        // Escape in the version history returns to the details instead of closing them.
        KeyBinding::new(
            "escape",
            crate::actions::LeaveVersionHistory,
            Some(VERSION_HISTORY_CONTEXT),
        ),
        // Escape while an earlier version is previewed returns to the version in use, instead of
        // closing the details.
        KeyBinding::new(
            "escape",
            crate::actions::LeaveVersionPreview,
            Some(VERSION_PREVIEW_CONTEXT),
        ),
        // Escape leaves the open prompt, as it leaves the Resource editor.
        KeyBinding::new("escape", CancelEditor, Some(PROMPT_EDITOR_CONTEXT)),
        KeyBinding::new(
            "escape",
            CancelEditor,
            Some(&format!("{PROMPT_EDITOR_CONTEXT} > Input")),
        ),
        KeyBinding::new("escape", CancelEditor, Some("ResourceEditor")),
        KeyBinding::new("escape", CancelEditor, Some("ResourceEditor > Input")),
        KeyBinding::new("cmd-s", SaveResource, Some("ResourceEditor > Input")),
        KeyBinding::new("cmd-w", CloseWindow, Some("Kitling")),
        KeyBinding::new("cmd-m", MinimizeWindow, Some("Kitling")),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", crate::actions::HideKitling, None),
        KeyBinding::new("cmd-alt-h", crate::actions::HideOtherApps, None),
    ]);
    bindings
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn keyshortcuts_come_from_the_app_keymap(cx: &gpui::TestAppContext) {
        use crate::actions::{
            CancelEditor, NavigateBack, NewResource, RefreshStatus, SelectLastResource,
        };
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.bind_keys(super::app_key_bindings());
        });
        cx.update(|cx| {
            assert_eq!(
                desktop_ui::primitives::button::keyshortcut(&NavigateBack, "Kitling", cx)
                    .as_deref(),
                Some("Command+[")
            );
            assert_eq!(
                desktop_ui::primitives::button::keyshortcut(&NewResource, "Kitling", cx).as_deref(),
                Some("Command+N")
            );
            assert_eq!(
                desktop_ui::primitives::button::keyshortcut(&RefreshStatus, "Kitling", cx)
                    .as_deref(),
                Some("Command+Shift+R")
            );
            assert_eq!(
                desktop_ui::primitives::button::keyshortcut(&CancelEditor, "ResourceEditor", cx)
                    .as_deref(),
                Some("Escape")
            );
            assert_eq!(
                desktop_ui::primitives::button::keyshortcut(&SelectLastResource, "Kitling", cx),
                None
            );
        });
    }
}
