//! The window at the verify runner's compact width (720 px) and regular width (1280 px): the
//! primary sidebar, the two-pane Prompts and Contexts routes, the Library toolbar, and the
//! Settings rows that hold a field and a button.

use crate::actions::{ShowContexts, ShowPrompts, ShowSettings, ToggleSidebar};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::navigation::SettingsPage;
use crate::test_harness::{ShellFrame, TempLibrary, mount, open_library, settle, settle_library};
use desktop_app::navigation::Route;
use desktop_ui::rendered_node;
use domain::content_proposal::ContextSave;
use gpui::{Bounds, Entity, VisualTestContext, point, px, size};
use gpui_verify::execute::frame_nodes;
use gpui_verify::frame::{Focus, rule_failures};

const COMPACT: gpui::Size<gpui::Pixels> = size(px(720.), px(800.));
const REGULAR: gpui::Size<gpui::Pixels> = size(px(1280.), px(800.));

fn resize(cx: &mut VisualTestContext, to: gpui::Size<gpui::Pixels>) {
    cx.simulate_resize(to);
    settle_library(cx);
}

fn sidebar_collapsed(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
    view.read_with(cx, |view, cx| {
        view.shell_state().read(cx).sidebar_collapsed()
    })
}

fn toggle_sidebar(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx));
    settle_library(cx);
}

/// Whether the last frame painted an element with `id`.
fn painted(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) -> bool {
    let id = id.into();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::find(window, &[], &id).is_some_and(|node| node.visible())
    })
}

/// Clicks the centre of the painted element `id`.
fn click(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) {
    let id = id.into();
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        rendered_node(window, id.clone()).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle_library(cx);
}

/// The frame rules the verify runner checks: every control is named and lies in the window.
fn frame_rule_failures(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        rule_failures(&frame_nodes(window), viewport)
            .into_iter()
            .map(|failure| format!("{}: {}", failure.expectation, failure.actual))
            .collect()
    })
}

/// A 720 px window hides the primary sidebar, which would take over a third of it; the toggle
/// still shows it, and each width keeps the choice made at it.
#[gpui::test]
fn a_narrow_window_hides_the_primary_sidebar_until_asked(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    resize(cx, COMPACT);
    assert!(sidebar_collapsed(&view, cx), "720 px hides the sidebar");
    assert_eq!(
        cx.update(|window, _| rendered_node(window, "toggle-primary-sidebar")
            .label()
            .map(str::to_owned)),
        Some("Expand sidebar".to_owned())
    );
    toggle_sidebar(cx);
    assert!(!sidebar_collapsed(&view, cx), "the toggle shows it");
    resize(cx, REGULAR);
    assert!(!sidebar_collapsed(&view, cx), "a wide window shows it");
    toggle_sidebar(cx);
    assert!(sidebar_collapsed(&view, cx), "hidden at the wide width");
    resize(cx, COMPACT);
    assert!(
        !sidebar_collapsed(&view, cx),
        "the narrow width keeps the choice made at it"
    );
    resize(cx, REGULAR);
    assert!(
        sidebar_collapsed(&view, cx),
        "the wide width keeps the choice made at it"
    );
}

/// At 720 px the Library toolbar is one row: Filters, the search field, Sort, and the view
/// switcher sit side by side instead of wrapping onto a second row under the titlebar.
#[gpui::test]
fn the_library_toolbar_is_one_row_at_720_px(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    resize(cx, COMPACT);
    let rows = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        [
            "add-resource-filter",
            "resource-search-control",
            "resource-sort",
        ]
        .map(|id| rendered_node(window, id).bounds().center().y)
    });
    assert!(
        rows.iter().all(|y| (*y - rows[0]).abs() < px(1.)),
        "the toolbar wrapped: {rows:?}"
    );
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );
}

/// Grid is a choice whenever the switcher shows: a 720 px window has no details panel open, so
/// it is neither disabled nor explained by one.
#[gpui::test]
fn grid_view_is_available_in_a_narrow_window(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    resize(cx, COMPACT);
    let grid = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.role() == Some(gpui::Role::Tab)
                    && node
                        .label()
                        .is_some_and(|label| label.starts_with("Grid view"))
            })
            .unwrap_or_else(|| panic!("the switcher shows Grid"))
    });
    assert_eq!(grid.label(), Some("Grid view"));
    assert_ne!(grid.disabled(), Some(true), "Grid is not disabled");
}

/// Tab reaches the Library toolbar in the order it is drawn: Filters, then the search field.
#[gpui::test]
fn tab_reaches_filters_before_the_search_field(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    let mut order = Vec::new();
    for _ in 0..32 {
        // Tab moves focus to the next stop in the window's tab order.
        cx.update(gpui::Window::focus_next);
        settle(cx);
        let focused = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            frame_nodes(window)
                .into_iter()
                .find(|node| node.focus == Focus::Focused)
                .and_then(|node| node.label)
        });
        if let Some(label) = focused {
            if order.contains(&label) {
                break;
            }
            order.push(label);
        }
    }
    let position = |name: &str| {
        order
            .iter()
            .position(|label| label == name)
            .unwrap_or_else(|| panic!("Tab never reached {name}: {order:?}"))
    };
    assert!(
        position("Filters") < position("Search resources"),
        "Tab order: {order:?}"
    );
    assert!(
        position("Search resources") < position("List view"),
        "{order:?}"
    );
}

/// A keyboard-focused sidebar item draws the focus ring inside its own bounds, where nothing
/// clips it.
#[gpui::test]
fn a_focused_sidebar_item_draws_its_ring_inside_itself(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    let item = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.role() == Some(gpui::Role::Button) && node.label() == Some("Prompts"))
            .unwrap_or_else(|| panic!("the sidebar shows Prompts"))
    });
    for _ in 0..32 {
        // Tab moves focus to the next stop in the window's tab order.
        cx.update(gpui::Window::focus_next);
        settle(cx);
        let focused = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            frame_nodes(window).into_iter().any(|node| {
                node.focus == Focus::Focused && node.label.as_deref() == Some("Prompts")
            })
        });
        if focused {
            break;
        }
    }
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    let ring = cx
        .debug_bounds("sidebar-item-focus-ring")
        .unwrap_or_else(|| panic!("the focused item draws no ring"));
    let bounds = item.bounds();
    assert!(
        ring.origin.x >= bounds.origin.x
            && ring.origin.y >= bounds.origin.y
            && ring.right() <= bounds.right()
            && ring.bottom() <= bounds.bottom(),
        "the ring {ring:?} lies outside the item {bounds:?}, which clips it"
    );
}

/// Without a Library, Prompts and Contexts offer the File menu's Choose Library as a button.
#[gpui::test]
fn choose_a_library_offers_the_action_as_a_button(cx: &mut gpui::TestAppContext) {
    for (route, id) in [
        (Route::Prompts, "choose-library-for-prompts"),
        (Route::Contexts, "choose-library-for-contexts"),
    ] {
        let (_, _, cx) = mount(cx, route, 0, ShellFrame::cached);
        settle(cx);
        assert!(painted(id, cx), "{route:?} shows {id}");
        click(id, cx);
        assert!(
            cx.did_prompt_for_paths(),
            "{route:?}'s button chooses a Library"
        );
        cx.update(|window, _| window.remove_window());
    }
}

/// The Harnesses page's plugin-name field and Save fit a 720 px window.
#[gpui::test]
fn the_plugin_name_save_button_fits_a_narrow_window(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
        view.set_settings_page(SettingsPage::Harnesses, window, cx);
    });
    settle(cx);
    resize(cx, COMPACT);
    let (save, viewport) = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        (
            rendered_node(window, "plugin-name-save").bounds(),
            window.viewport_size(),
        )
    });
    assert!(
        save.right() <= viewport.width,
        "Save {save:?} runs past the {viewport:?} window"
    );
}

/// Opens `library` on Prompts at 720 px.
fn narrow_prompts<'a>(
    cx: &'a mut gpui::TestAppContext,
    library: &TempLibrary,
) -> (Entity<KitlingDesktop>, &'a mut VisualTestContext) {
    let (view, cx) = open_library(cx, library);
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    settle_library(cx);
    resize(cx, COMPACT);
    (view, cx)
}

/// A 720 px window shows the prompt list or the open prompt, never both squeezed side by side:
/// a new prompt's editor fits the window and Back returns to the list.
#[gpui::test]
fn a_narrow_prompts_window_shows_the_list_or_the_editor(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_prompt("Review", "Review the change.")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    assert!(painted("prompt-list", cx), "the list shows first");
    assert!(!painted("back-to-prompts", cx));

    click(("prompt-row-item", 0_usize), cx);
    assert!(!painted("prompt-list", cx), "the editor replaces the list");
    assert!(painted("back-to-prompts", cx));
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );

    click("back-to-prompts", cx);
    assert!(painted("prompt-list", cx), "Back shows the list");
}

/// The audit's repro: the first prompt of an empty Library opens in an editor that fits.
#[gpui::test]
fn a_narrow_window_fits_a_new_prompt(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    click("create-first-prompt", cx);
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );
}

/// At 720 px the new prompt's "Back to prompts" is reached with Tab from the name field (Tab
/// passes through the instructions rather than indenting them) and Return presses it.
#[gpui::test]
fn a_narrow_prompt_editor_goes_back_from_the_keyboard(cx: &mut gpui::TestAppContext) {
    use gpui_verify::query::{Query, RoleName};
    use gpui_verify::scenario::Act;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    click("create-first-prompt", cx);
    let activated = gpui_verify::execute::apply(
        &Act::Activate(Query::role(RoleName::Button).named("Back to prompts")),
        |input| {
            cx.update(|window, cx| input(window, cx))?;
            settle_library(cx);
            cx.update(|window, cx| window.draw(cx).clear(cx));
            Ok(())
        },
    );
    assert_eq!(activated, Ok(()));
    assert!(painted("prompt-list", cx), "Back shows the list");
    assert!(!painted("back-to-prompts", cx));
}

/// A new prompt is the list's selected first row while it is written: "New prompt" until it
/// has a name, then its typed name, marked unsaved. Beside the editor at 1280 px, and in the
/// list Back shows at 720 px.
#[gpui::test]
fn a_new_prompt_is_the_lists_selected_row(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    resize(cx, REGULAR);
    click("create-first-prompt", cx);
    let row = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let row = rendered_node(window, "prompt-draft-row");
            (row.label().map(str::to_owned), row.selected())
        })
    };
    assert_eq!(row(cx), (Some("New prompt".to_owned()), Some(true)));
    cx.simulate_input("Daily standup");
    settle_library(cx);
    assert_eq!(
        row(cx),
        (
            Some("Daily standup, unsaved changes".to_owned()),
            Some(true)
        )
    );
    resize(cx, COMPACT);
    click("back-to-prompts", cx);
    assert_eq!(
        row(cx),
        (
            Some("Daily standup, unsaved changes".to_owned()),
            Some(true)
        )
    );
}

/// A 720 px window shows the Context list or the open Context, with Back to the list.
#[gpui::test]
fn a_narrow_contexts_window_shows_the_list_or_the_context(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Onboarding".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("context: {error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.show_contexts(&ShowContexts, window, cx);
    });
    settle_library(cx);
    resize(cx, COMPACT);
    assert!(painted("context-list", cx), "the list shows first");
    assert!(!painted("back-to-contexts", cx));

    click(("context-row-item", 0_usize), cx);
    assert!(
        !painted("context-list", cx),
        "the context replaces the list"
    );
    assert!(painted("back-to-contexts", cx));
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );

    click("back-to-contexts", cx);
    assert!(painted("context-list", cx), "Back shows the list");
}

/// Resources, Prompts, Contexts, and Discover put their toolbar in the window's top row: beside
/// the sidebar's titlebar controls at 1280 px, with no empty band above it, and directly under
/// the titlebar controls once a 720 px window hides the sidebar.
#[gpui::test]
fn collection_toolbars_take_the_top_row(cx: &mut gpui::TestAppContext) {
    use crate::actions::{ShowDiscover, ShowResources};
    use desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_prompt("Review", "Review the change.")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    library
        .save_context(ContextSave {
            title: Some("Onboarding".into()),
            ..ContextSave::default()
        })
        .unwrap_or_else(|error| panic!("context: {error}"));
    let (_, cx) = open_library(cx, &library);
    let routes: [(Box<dyn gpui::Action>, &str); 4] = [
        (Box::new(ShowResources), "Search resources"),
        (Box::new(ShowPrompts), "Search prompts"),
        (Box::new(ShowContexts), "Search contexts"),
        (Box::new(ShowDiscover), "Search"),
    ];
    let row = px(WINDOW_TOOLBAR_HEIGHT);
    for (width, expected_row) in [(REGULAR, 0.), (COMPACT, 1.)] {
        resize(cx, width);
        for (action, search) in &routes {
            cx.update(|window, cx| window.dispatch_action(action.boxed_clone(), cx));
            settle_library(cx);
            let bounds = cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .find(|node| node.visible() && node.label() == Some(*search))
                    .unwrap_or_else(|| panic!("no painted search field {search:?}"))
                    .bounds()
            });
            let top = row * expected_row;
            assert!(
                bounds.top() >= top && bounds.bottom() <= top + row,
                "at {width:?} {search} {bounds:?} is not in toolbar row {expected_row}"
            );
        }
    }
}

/// Every modal dialog follows the dialog layer's one placement rule: centred across the window,
/// its top edge a tenth of the window's height down, below the toolbar row rather than over it.
/// "New resource" (the tallest) and "New context" (the smallest) are both checked at each width.
#[gpui::test]
fn modal_dialogs_share_one_placement(cx: &mut gpui::TestAppContext) {
    use crate::actions::{NewContext, NewResource};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = open_library(cx, &library);
    for width in [REGULAR, COMPACT] {
        resize(cx, width);
        for (route, action) in [
            (
                Box::new(crate::actions::ShowResources) as Box<dyn gpui::Action>,
                Box::new(NewResource) as Box<dyn gpui::Action>,
            ),
            (Box::new(ShowContexts), Box::new(NewContext)),
        ] {
            cx.update(|window, cx| window.dispatch_action(route, cx));
            settle_library(cx);
            let name = format!("{action:?}");
            cx.update(|window, cx| window.dispatch_action(action, cx));
            settle_library(cx);
            // Past the dialog's slide-in.
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(1));
            settle_library(cx);
            let dialog = cx
                .debug_bounds("dialog-0")
                .unwrap_or_else(|| panic!("{name} opened no dialog"));
            let expected = width.height / 10.;
            assert!(
                (dialog.top() - expected).abs() < px(1.),
                "at {width:?} {name}'s dialog {dialog:?} does not start at {expected:?}"
            );
            assert!(
                ((dialog.left() + dialog.right()) / 2. - width.width / 2.).abs() < px(1.),
                "at {width:?} {name}'s dialog {dialog:?} is not centred"
            );
            // Cancel closes the dialog through its owner, so the next one can open.
            cx.update(|window, cx| {
                window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
            });
            settle_library(cx);
            cx.update(gpui_component::WindowExt::close_all_dialogs);
            settle_library(cx);
        }
    }
}
