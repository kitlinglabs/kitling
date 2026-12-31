//! The window at the verify runner's compact width (720 px) and regular width (1280 px): the
//! primary sidebar, the two-pane Prompts and Contexts routes, the Library toolbar, and the
//! Settings rows that hold a field and a button.

use crate::actions::{ShowContexts, ShowPrompts, ToggleSidebar};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    ShellFrame, TempLibrary, click, mount, open_library, redraw, settle, settle_library,
};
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

fn painted(id: impl Into<gpui::ElementId>, cx: &mut VisualTestContext) -> bool {
    let id = id.into();
    redraw(cx);
    cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &id).is_some_and(|node| node.visible())
    })
}

fn frame_rule_failures(cx: &mut VisualTestContext) -> Vec<String> {
    redraw(cx);
    cx.update(|window, _| {
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        rule_failures(&frame_nodes(window), viewport)
            .into_iter()
            .map(|failure| format!("{}: {}", failure.expectation, failure.actual))
            .collect()
    })
}

#[gpui::test]
fn a_narrow_window_hides_the_primary_sidebar_until_asked(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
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

#[gpui::test]
fn the_library_toolbar_is_one_row_at_720_px(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
    settle(cx);
    resize(cx, COMPACT);
    redraw(cx);
    let rows = cx.update(|window, _| {
        [
            "resource-page-title",
            "resource-search-control",
            "resource-filter",
            "resource-sort",
            "resource-new",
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

#[gpui::test]
fn the_selection_bar_never_overlaps_itself_at_720_px(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    for name in ["Alpha", "Beta", "Gamma"] {
        library
            .create_skill(name, "# Body\n")
            .unwrap_or_else(|error| panic!("skill: {error}"));
    }
    let (view, cx) = open_library(cx, &library);
    resize(cx, COMPACT);
    for index in [0, 1] {
        let check = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            crate::test_harness::nth_keyed("resource-row-check", index, window)
        });
        click(check, cx);
        settle_library(cx);
    }
    for sidebar in ["hidden", "shown"] {
        redraw(cx);
        let ids = [
            "resource-selection-summary",
            "resource-select-all",
            "resource-selection-tag",
            "resource-selection-turn-off",
            "resource-selection-delete",
            "resource-selection-done",
        ];
        let bounds = cx.update(|window, _| ids.map(|id| rendered_node(window, id).bounds()));
        for (pair, names) in bounds.windows(2).zip(ids.windows(2)) {
            assert!(
                pair[0].right() <= pair[1].left() || pair[0].bottom() <= pair[1].top(),
                "sidebar {sidebar}: {names:?} overlap: {pair:?}"
            );
        }
        assert!(
            bounds.iter().all(|each| each.right() <= COMPACT.width),
            "sidebar {sidebar}: the bar runs past the window: {bounds:?}"
        );
        if sidebar == "hidden" {
            toggle_sidebar(cx);
            assert!(!sidebar_collapsed(&view, cx));
        }
    }
}

/// Three Skills, one tagged, so Filter has a Tag section to offer: with no harness active and
/// nothing tagged its menu would be empty, and an empty Filter is disabled and out of the Tab
/// order.
fn mount_tagged_skills(cx: &mut gpui::TestAppContext) -> &mut VisualTestContext {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::cached);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            let request = route.page_request(cx);
            let request = route.start_initial_resource_page_request(request);
            let entries = (0..3)
                .map(|index| {
                    desktop_app::resource_test_support::test_list_entry(&format!("skill-{index}"))
                })
                .collect();
            let mut page =
                desktop_app::resource_test_support::test_resource_page(&request, entries);
            page.total_count = 3;
            page.on_count = 3;
            page.kind_counts = [3, 0, 0, 0];
            page.tag_counts = vec![("imported".into(), 1)];
            page.untagged_count = 2;
            assert_eq!(
                route.accept_library_page(std::sync::Arc::new(page)),
                crate::routes::library::library_route::ResourcePageAcceptance::Initial
            );
            cx.notify();
        });
    });
    settle(cx);
    cx
}

#[gpui::test]
fn tab_reaches_search_then_filter_then_sort(cx: &mut gpui::TestAppContext) {
    let cx = mount_tagged_skills(cx);
    let mut order = Vec::new();
    for _ in 0..32 {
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
        position("Search skills") < position("Filter"),
        "Tab order: {order:?}"
    );
    assert!(position("Filter") < position("Sort: Name"), "{order:?}");
    assert!(
        position("Sort: Name") < position("New skill"),
        "Tab order: {order:?}"
    );
}

#[gpui::test]
fn a_focused_sidebar_item_draws_its_ring_inside_itself(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
    settle(cx);
    redraw(cx);
    let item = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.role() == Some(gpui::Role::TreeItem) && node.label() == Some("Prompts")
            })
            .unwrap_or_else(|| panic!("the sidebar shows Prompts"))
    });
    for _ in 0..32 {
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
    redraw(cx);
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

#[gpui::test]
fn a_narrow_prompts_window_shows_the_list_or_the_editor(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_prompt("Review", "Review the change.")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    assert!(painted("prompt-list", cx), "the list shows first");
    assert!(!painted("back-to-prompts", cx));

    let first = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        crate::test_harness::nth_keyed("prompt-row-item", 0, window)
    });
    click(first, cx);
    settle_library(cx);
    assert!(!painted("prompt-list", cx), "the editor replaces the list");
    assert!(painted("back-to-prompts", cx));
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );

    click("back-to-prompts", cx);
    settle_library(cx);
    assert!(painted("prompt-list", cx), "Back shows the list");
}

#[gpui::test]
fn a_narrow_window_fits_a_new_prompt(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    click("create-first-prompt", cx);
    settle_library(cx);
    assert!(
        frame_rule_failures(cx).is_empty(),
        "{:?}",
        frame_rule_failures(cx)
    );
}

#[gpui::test]
fn a_narrow_prompt_editor_goes_back_from_the_keyboard(cx: &mut gpui::TestAppContext) {
    use gpui_verify::query::{Query, RoleName};
    use gpui_verify::scenario::Act;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    click("create-first-prompt", cx);
    settle_library(cx);
    let activated = gpui_verify::execute::apply(
        &Act::Activate(Query::role(RoleName::Button).named("Back to Prompts")),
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

#[gpui::test]
fn a_new_prompt_is_the_lists_selected_row(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = narrow_prompts(cx, &library);
    resize(cx, REGULAR);
    click("create-first-prompt", cx);
    settle_library(cx);
    let row = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| {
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
    settle_library(cx);
    assert_eq!(
        row(cx),
        (
            Some("Daily standup, unsaved changes".to_owned()),
            Some(true)
        )
    );
}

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

    let first = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        crate::test_harness::nth_keyed("context-row-item", 0, window)
    });
    click(first, cx);
    settle_library(cx);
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

    toggle_sidebar(cx);
    assert!(!sidebar_collapsed(&view, cx));
    assert!(
        !painted("context-list", cx),
        "still one pane beside the sidebar"
    );
    let actions = cx.update(|window, _| {
        ["copy-context", "context-more-actions"]
            .map(|id| rendered_node(window, id).bounds().right())
    });
    assert!(
        actions.iter().all(|right| *right <= COMPACT.width),
        "the actions run past the window: {actions:?}"
    );
    toggle_sidebar(cx);

    click("back-to-contexts", cx);
    settle_library(cx);
    assert!(painted("context-list", cx), "Back shows the list");
}

#[gpui::test]
fn collection_toolbars_take_the_top_row(cx: &mut gpui::TestAppContext) {
    use crate::actions::{ShowDiscover, ShowSkills};
    use desktop_ui::tokens::WINDOW_TOOLBAR_HEIGHT;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    // An empty page has no search.
    library
        .create_skill("review", "# Review")
        .unwrap_or_else(|error| panic!("skill: {error}"));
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
    // Beside its details a list is too narrow for its search on the name's row: New is there.
    let routes: [(Box<dyn gpui::Action>, &str, &str); 4] = [
        (Box::new(ShowSkills), "Search skills", "Search skills"),
        (Box::new(ShowPrompts), "New prompt", "Search prompts"),
        (Box::new(ShowContexts), "New context", "Search contexts"),
        (Box::new(ShowDiscover), "Search Discover", "Search Discover"),
    ];
    let row = px(WINDOW_TOOLBAR_HEIGHT);
    for (width, expected_row) in [(REGULAR, 0.), (COMPACT, 1.)] {
        resize(cx, width);
        for (action, split, stacked) in &routes {
            let control = if width == REGULAR { split } else { stacked };
            cx.update(|window, cx| window.dispatch_action(action.boxed_clone(), cx));
            settle_library(cx);
            redraw(cx);
            let bounds = cx.update(|window, _| {
                gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .find(|node| node.visible() && node.label() == Some(*control))
                    .unwrap_or_else(|| panic!("no painted control {control:?}"))
                    .bounds()
            });
            let top = row * expected_row;
            assert!(
                bounds.top() >= top && bounds.bottom() <= top + row,
                "at {width:?} {control} {bounds:?} is not in toolbar row {expected_row}"
            );
        }
    }
}

#[gpui::test]
fn modal_dialogs_share_one_placement(cx: &mut gpui::TestAppContext) {
    use crate::actions::{NewContext, NewResource};
    use gpui::AppContext as _;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    let (_, cx) = open_library(cx, &library);
    let parent = gpui::VisualContext::window_handle(cx);
    for width in [REGULAR, COMPACT] {
        resize(cx, width);
        for (route, action) in [
            (
                Box::new(crate::actions::ShowSkills) as Box<dyn gpui::Action>,
                Box::new(NewResource) as Box<dyn gpui::Action>,
            ),
            (Box::new(ShowContexts), Box::new(NewContext)),
        ] {
            cx.update(|window, cx| window.dispatch_action(route, cx));
            settle_library(cx);
            let name = format!("{action:?}");
            cx.update(|window, cx| window.dispatch_action(action, cx));
            settle_library(cx);
            let sheet = cx
                .cx
                .update(|app| app.attached_sheet(parent))
                .unwrap_or_else(|| panic!("{name} opened no native sheet"));
            let sheet_size = cx
                .cx
                .update_window(sheet, |_, window, _| window.viewport_size())
                .unwrap_or_else(|error| panic!("read sheet viewport: {error}"));
            assert!(
                sheet_size.width <= width.width,
                "at {width:?} {name}'s sheet width {:?} exceeds host width {:?}",
                sheet_size.width,
                width.width
            );
            assert!(
                sheet_size.height <= width.height,
                "at {width:?} {name}'s sheet height {:?} exceeds host height {:?}",
                sheet_size.height,
                width.height
            );
            // Cancel closes the sheet cleanly through its owner.
            let _ = cx.cx.update_window(sheet, |_, window, cx| {
                window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
            });
            settle_library(cx);
            assert_eq!(
                cx.cx.update(|app| app.attached_sheet(parent)),
                None,
                "at {width:?} {name}'s sheet stayed open after Cancel"
            );
        }
    }
}
