//! The Library's Resource collection as drawn: its list and grid, toolbar, filters and notices.

use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{ShellFrame, collection_pane, mount, rendered, select_resource, settle};
use crate::verify::mount::seed_resource_page_with;
use desktop_app::navigation::Route;
use desktop_app::preferences::LibraryLayout;
use gpui::prelude::*;
use gpui::{Context, Entity, FocusHandle, Window, div, px};

/// The Resource collection pane followed by one focusable element, to test leaving the pane.
struct ResourceCollectionHarness {
    view: Entity<KitlingDesktop>,
    after: FocusHandle,
}

impl ResourceCollectionHarness {
    fn new(view: Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
        Self {
            view,
            after: cx.focus_handle().tab_stop(true),
        }
    }
}

impl gpui::Render for ResourceCollectionHarness {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let list = collection_pane(self.view.read(cx), cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(list)
            .child(div().id("after-collection").track_focus(&self.after).h_4())
    }
}

/// One test per layout the collection can be drawn in (Settings › General, Library layout).
macro_rules! in_each_layout {
    ($($check:ident),+ $(,)?) => {
        $(
            mod $check {
                use super::LibraryLayout;

                #[gpui::test]
                fn list(cx: &mut gpui::TestAppContext) {
                    super::$check(LibraryLayout::List, cx);
                }

                #[gpui::test]
                fn compact(cx: &mut gpui::TestAppContext) {
                    super::$check(LibraryLayout::Compact, cx);
                }

                #[gpui::test]
                fn grid(cx: &mut gpui::TestAppContext) {
                    super::$check(LibraryLayout::Grid, cx);
                }
            }
        )+
    };
}

in_each_layout!(
    tab_leaves_the_resource_collection_after_one_stop,
    collection_items_keep_their_element_identity_when_the_page_shifts,
);

fn set_layout(
    view: &Entity<KitlingDesktop>,
    layout: LibraryLayout,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            route.set_collection_view(layout);
            cx.notify();
        });
    });
}

fn tab_leaves_the_resource_collection_after_one_stop(
    layout: LibraryLayout,
    cx: &mut gpui::TestAppContext,
) {
    let (view, harness, cx) = mount(cx, Route::Skills, 6, ResourceCollectionHarness::new);
    set_layout(&view, layout, cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        view.update(cx, |view, cx| view.focus_library_collection(window, cx));
        window.draw(cx).clear(cx);
        window.focus_next(cx);
        window.draw(cx).clear(cx);
        let after = harness.read(cx).after.clone();
        assert!(
            after.is_focused(window),
            "{layout:?}: one Tab must leave the collection"
        );
    });
}

#[gpui::test]
fn grid_card_activation_selects_the_card_and_scrolls_the_grid_to_its_row(
    cx: &mut gpui::TestAppContext,
) {
    let row = 18;
    let index = row * desktop_ui::tokens::RESOURCE_GRID_COLUMNS + 1;
    let (view, _, cx) = mount(
        cx,
        Route::Skills,
        20 * desktop_ui::tokens::RESOURCE_GRID_COLUMNS,
        ShellFrame::cached,
    );
    set_layout(&view, LibraryLayout::Grid, cx);
    settle(cx);
    let collection = cx.update(|_, cx| collection_pane(view.read(cx), cx));
    collection.update(cx, |collection, cx| {
        collection.activate_grid_card(desktop_app::test_id(format!("resource-{index}")), row, cx);
    });
    settle(cx);
    cx.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(
            view.resource_route
                .read(cx)
                .selected_id(cx)
                .map(domain::identifiers::ResourceId::as_str),
            Some(format!("resource-{index}").as_str())
        );
        let route = view.library_route.read(cx).model();
        assert!(
            route.resource_grid_scroll.logical_scroll_top_index() > 0,
            "the grid scrolls toward the activated card's row"
        );
        assert_eq!(route.resource_list_scroll.logical_scroll_top_index(), 0);
    });
}

#[gpui::test]
fn the_library_layout_setting_reaches_the_open_library(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
    settle(cx);
    cx.update(|_, cx| {
        drop(desktop_app::preference_writer::change_appearance(
            |appearance| appearance.library_layout = LibraryLayout::Grid,
            cx,
            |_| Ok(()),
        ));
    });
    settle(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.library_route
                .read(cx)
                .model()
                .preferred_collection_view,
            LibraryLayout::Grid
        );
    });
    let cards = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::GridCell))
            .count()
    });
    assert_eq!(cards, 3, "the Library draws its three Resources as cards");
}

#[gpui::test]
fn each_layout_draws_its_own_rows(cx: &mut gpui::TestAppContext) {
    use gpui::Role;
    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
    let first = |role: Role, cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    node.role() == Some(role)
                        && node
                            .label()
                            .is_some_and(|label| label.starts_with("Resource 1"))
                })
        })
    };
    settle(cx);
    let list = first(Role::ListBoxOption, cx)
        .unwrap_or_else(|| panic!("the list draws its rows"))
        .bounds()
        .size
        .height;
    set_layout(&view, LibraryLayout::Compact, cx);
    settle(cx);
    let compact = first(Role::ListBoxOption, cx)
        .unwrap_or_else(|| panic!("the compact list draws its rows"))
        .bounds()
        .size
        .height;
    assert!(
        compact < list,
        "compact rows {compact:?} vs list rows {list:?}"
    );
    set_layout(&view, LibraryLayout::Grid, cx);
    settle(cx);
    assert!(first(Role::GridCell, cx).is_some(), "the grid draws cards");
    assert!(
        first(Role::ListBoxOption, cx).is_none(),
        "the grid draws no rows"
    );
}

fn collection_items_keep_their_element_identity_when_the_page_shifts(
    layout: LibraryLayout,
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Role;
    fn item_id(window: &Window, role: Role, name: &str) -> gpui::ElementId {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.role() == Some(role)
                    && node.label().is_some_and(|label| label.starts_with(name))
            })
            .and_then(|node| node.path().last().cloned())
            .unwrap_or_else(|| panic!("no rendered collection item for {name}"))
    }

    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::cached);
    set_layout(&view, layout, cx);
    settle(cx);
    let role = if layout == LibraryLayout::Grid {
        Role::GridCell
    } else {
        Role::ListBoxOption
    };
    let id = cx.update(|window, _| item_id(window, role, "Resource 1"));
    // Rotate the page so every Resource moves to a new position.
    view.update(cx, |view, cx| {
        seed_resource_page_with(
            view,
            3,
            |entry| {
                let index: usize = entry
                    .name
                    .trim_start_matches("Resource ")
                    .parse()
                    .unwrap_or_else(|_| panic!("seeded name"));
                let rotated = (index + 1) % 3;
                entry.id = desktop_app::test_id(format!("resource-{rotated}"));
                entry.name = format!("Resource {rotated}");
            },
            cx,
        )
        .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        view.library_route.update(cx, |_, cx| cx.notify());
    });
    settle(cx);
    cx.update(|window, _| {
        let node = desktop_ui::rendered_node(window, id.clone());
        assert!(
            node.label()
                .is_some_and(|label| label.starts_with("Resource 1")),
            "{layout:?}: {id:?} moved to {:?}",
            node.label()
        );
    });
}

#[gpui::test]
fn the_result_count_follows_the_harness_filter(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, _, cx) = mount(cx, Route::Skills, 0, ResourceCollectionHarness::new);
    let accept_page = |total: usize, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, cx| {
            seed_resource_page_with(
                view,
                total,
                |entry| entry.available_harnesses = vec![HarnessId::ClaudeCode],
                cx,
            )
            .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        });
        settle(cx);
    };
    let count = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"resource-result-summary".into())
                .and_then(|node| node.label().map(str::to_owned))
        })
    };
    accept_page(141, cx);
    assert_eq!(count(cx).as_deref(), Some("141 resources"));

    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.handle_collection_event(
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter(
                    Some(HarnessId::ClaudeCode),
                ),
                window,
                cx,
            );
        });
    });
    settle(cx);
    assert_ne!(
        count(cx).as_deref(),
        Some("141 resources"),
        "the unfiltered count is not shown for Claude Code"
    );
    accept_page(12, cx);
    assert_eq!(count(cx).as_deref(), Some("12 resources"));
}

#[gpui::test]
fn at_least_fifteen_rows_fit_at_the_default_window_size(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Skills, 40, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    settle(cx);
    let visible_rows = cx.update(|window, _| {
        let viewport = window.viewport_size();
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| {
                node.path()
                    .last()
                    .is_some_and(|id| format!("{id:?}").contains("resource-row"))
                    && node.visible()
                    && node.bounds().bottom() <= viewport.height
            })
            .count()
    });
    assert!(visible_rows >= 15, "only {visible_rows} rows are visible");
}

#[gpui::test]
fn a_kind_page_names_itself_and_offers_one_flat_filter(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-filter").label(),
            Some("Filter")
        );
        assert!(
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| node.label() == Some("Search skills")),
            "the search field names the page's kind"
        );
    });
    for gone in [
        "resource-kind-filter",
        "add-resource-filter",
        "resource-select-many",
        "resource-layout-switcher",
        "resource-filter-chips",
    ] {
        assert!(!rendered(gone, cx), "{gone} is drawn");
    }
}

#[gpui::test]
fn a_harness_filter_reads_as_one_chip_with_clear_all(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.handle_collection_event(
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter(
                    Some(HarnessId::ClaudeCode),
                ),
                window,
                cx,
            );
        });
    });
    settle(cx);
    cx.update(|window, _| {
        let chip = desktop_ui::rendered_node(window, "resource-harness-filter-chip");
        assert_eq!(chip.label(), Some("Available in: Claude Code filter"));
        let remove = desktop_ui::rendered_node(window, "remove-harness-filter");
        assert_eq!(remove.label(), Some("Remove Harness filter"));
        assert_eq!(
            desktop_ui::rendered_node(window, "clear-resource-filters").label(),
            Some("Clear all filters")
        );
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-filter").label(),
            Some("Filter"),
            "the chip alone says what is filtered"
        );
    });
    click_rendered_id("clear-resource-filters", cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.library_route.read(cx).model().harness_filter, None);
    });
}

fn click_rendered_id(id: &'static str, cx: &mut gpui::VisualTestContext) {
    let center = cx.update(|window, _| desktop_ui::rendered_node(window, id).bounds().center());
    cx.simulate_click(center, gpui::Modifiers::none());
    settle(cx);
}

#[gpui::test]
fn the_activity_period_is_part_of_the_sort_control(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    // The seeded page stays: sorting here asks for no other page.
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            route.set_resource_sort(
                engine::insights::resource_ordering::ResourceSort::LastObservedNewest,
            );
            cx.notify();
        });
    });
    settle(cx);
    assert!(!rendered("resource-activity-window", cx));
    cx.update(|window, _| {
        let sort = desktop_ui::rendered_node(window, "resource-sort");
        assert_eq!(sort.label(), Some("Sort: Recently used (30 days)"));
    });
}

#[gpui::test]
fn the_toolbar_is_one_row_beside_the_details(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    settle(cx);
    assert!(rendered("resource-result-summary", cx));
    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    assert!(!rendered("resource-status-on", cx));
    assert!(!rendered("resource-search-control", cx));
    let toggle = cx.update(|window, _| desktop_ui::rendered_node(window, "resource-search-toggle"));
    assert_eq!(toggle.label(), Some("Search skills"));
    cx.simulate_click(toggle.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert!(rendered("resource-search-control", cx));
}

#[gpui::test]
fn a_usage_sort_drops_its_period_beside_the_details(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    // The seeded page stays: sorting here asks for no other page.
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            route.set_resource_sort(
                engine::insights::resource_ordering::ResourceSort::LastObservedNewest,
            );
            cx.notify();
        });
    });
    settle(cx);
    let sort_width = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, "resource-sort")
                .bounds()
                .size
                .width
        })
    };
    let full = sort_width(cx);
    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    let beside = sort_width(cx);
    assert!(
        beside < full,
        "Sort keeps its period beside the details ({beside:?}, {full:?} on the full page)"
    );
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-sort").label(),
            Some("Sort: Recently used (30 days)"),
            "its name still gives the period"
        );
    });
}

#[gpui::test]
fn a_failed_library_refresh_retries_once(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_collection_view::ResourceCollectionEvent;
    use std::{cell::Cell, rc::Rc};
    let (view, _, cx) = mount(cx, Route::Skills, 3, ResourceCollectionHarness::new);
    let collection = cx.update(|_, cx| collection_pane(view.read(cx), cx));
    let reloads = Rc::new(Cell::new(0_usize));
    cx.update(|_, cx| {
        let reloads = reloads.clone();
        cx.subscribe(&collection, move |_, event, _| {
            if matches!(event, ResourceCollectionEvent::Reload) {
                reloads.set(reloads.get() + 1);
            }
        })
        .detach();
    });
    // A refresh failed after the first page loaded, so the status sits above the items.
    let library = view.read_with(cx, |view, _| view.library.clone());
    library.update(cx, |library, cx| {
        library
            .session()
            .update(cx, |session, _| session.open_mut().attached());
        library
            .session()
            .update(cx, |session, _| session.finish_initial_resource_page());
        library.set_status(
            desktop_app::library_session::LibraryWatchStatus::Error(
                desktop_app::library_session::LibraryWatchStatusError::RefreshFailed,
            ),
            cx,
        );
    });
    settle(cx);
    cx.update(|window, _| {
        let status = desktop_ui::rendered_node(window, "resources-refresh-failed");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(
            status.label(),
            Some(crate::routes::paged_query_collection::REFRESH_FAILED)
        );
    });

    let center = cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resources-refresh-retry")
            .bounds()
            .center()
    });
    for _ in 0..2 {
        cx.simulate_click(center, gpui::Modifiers::none());
        settle(cx);
    }
    assert_eq!(
        reloads.get(),
        1,
        "a retry in flight cannot be started twice"
    );
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "resources-updating").label(),
            Some("Updating")
        );
    });
}

#[gpui::test]
fn home_and_end_jump_to_either_end_of_the_resource_list(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 4, ShellFrame::uncached);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    settle(cx);
    let press = |keys: &str, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        settle(cx);
        cx.simulate_keystrokes(keys);
        settle(cx);
        view.read_with(cx, |view, cx| {
            view.resource_route
                .read(cx)
                .selected_id(cx)
                .map(ToString::to_string)
        })
    };
    assert_eq!(press("end", cx).as_deref(), Some("resource-3"));
    assert_eq!(press("home", cx).as_deref(), Some("resource-0"));
}

#[gpui::test]
fn the_library_selection_bar_moves_focus_with_the_arrow_keys(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::uncached);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    settle(cx);
    view.update_in(cx, |view, window, cx| {
        view.focus_library_collection(window, cx);
    });
    settle(cx);
    cx.simulate_keystrokes("down shift-down");
    settle(cx);
    let in_bar = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .iter()
                .filter(|node| node.focused() == Some(true))
                .max_by_key(|node| node.path().len())
                .map(|node| {
                    (
                        node.path().last().cloned(),
                        node.path()
                            .contains(&gpui::ElementId::from("resource-selection-bar")),
                    )
                })
        })
    };
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-selection-bar").role(),
            Some(gpui::Role::Toolbar)
        );
    });
    for _ in 0..200 {
        if in_bar(cx).is_some_and(|(_, inside)| inside) {
            break;
        }
        cx.update(gpui::Window::focus_next);
    }
    let (first, inside) = in_bar(cx).unwrap_or_else(|| panic!("nothing is focused"));
    assert!(inside, "Tab reaches the selection bar");
    cx.simulate_keystrokes("right");
    let (second, inside) = in_bar(cx).unwrap_or_else(|| panic!("nothing is focused"));
    assert!(inside, "Right stays in the bar");
    assert_ne!(first, second, "Right moves to the next control");
    cx.simulate_keystrokes("left");
    assert_eq!(in_bar(cx).map(|(id, _)| id), Some(first), "Left moves back");
}

/// Puts the page as the store would answer it: `on` and `off` match, and the side listed counts
/// as the total.
fn accept_counts(
    view: &gpui::Entity<crate::shell::desktop_shell::KitlingDesktop>,
    (on, off): (usize, usize),
    cx: &mut gpui::VisualTestContext,
) {
    let total = view.update(cx, |view, cx| {
        let off_filter = view.library_route.read(cx).page_request(cx).off_filter;
        let total = match off_filter {
            engine::queries::ResourceOffFilter::All => on + off,
            engine::queries::ResourceOffFilter::OnlyOn => on,
            engine::queries::ResourceOffFilter::OnlyOff => off,
        };
        seed_resource_page_with(view, total, |_| {}, cx)
            .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        total
    });
    settle(cx);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            let mut page = route
                .model()
                .library_resource_page
                .as_deref()
                .cloned()
                .unwrap_or_else(|| panic!("the page is seeded"));
            page.on_count = on;
            page.off_count = off;
            page.total_count = total;
            let request = route.page_request(cx);
            let _ = route.start_initial_resource_page_request(request);
            route.accept_library_page(std::sync::Arc::new(page));
            cx.notify();
        });
    });
    settle(cx);
}

fn status_side(id: &'static str, cx: &mut gpui::VisualTestContext) -> (String, bool) {
    cx.update(|window, _| {
        let side = desktop_ui::rendered_node(window, id);
        assert_eq!(side.role(), Some(gpui::Role::RadioButton));
        (
            side.label().unwrap_or_default().to_owned(),
            side.selected() == Some(true),
        )
    })
}

#[gpui::test]
fn the_status_choice_counts_both_sides_and_lists_the_one_chosen(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    let only_off = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| view.library_route.read(cx).model().only_off)
    };
    accept_counts(&view, (128, 46), cx);
    assert_eq!(
        status_side("resource-status-on", cx),
        ("On, 128 skills".to_owned(), true)
    );
    assert_eq!(
        status_side("resource-status-off", cx),
        ("Off, 46 skills".to_owned(), false)
    );
    assert_eq!(listed_count(cx).as_deref(), Some("128 resources"));

    click_rendered_id("resource-status-off", cx);
    assert!(only_off(cx));
    accept_counts(&view, (128, 46), cx);
    assert_eq!(
        status_side("resource-status-on", cx),
        ("On, 128 skills".to_owned(), false)
    );
    assert_eq!(
        status_side("resource-status-off", cx),
        ("Off, 46 skills".to_owned(), true)
    );
    assert_eq!(listed_count(cx).as_deref(), Some("46 resources"));

    click_rendered_id("resource-status-on", cx);
    assert!(!only_off(cx));
}

fn listed_count(cx: &mut gpui::VisualTestContext) -> Option<String> {
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, "resource-result-summary")
            .label()
            .map(str::to_owned)
    })
}

#[gpui::test]
fn the_status_choice_shows_only_while_there_is_something_to_choose(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    accept_counts(&view, (3, 0), cx);
    assert!(!rendered("resource-status-on", cx));
    assert_eq!(listed_count(cx).as_deref(), Some("3 resources"));

    view.update(cx, |view, cx| {
        view.resource_route
            .update(cx, |route, cx| route.set_only_off(true, cx));
    });
    accept_counts(&view, (3, 0), cx);
    assert_eq!(
        status_side("resource-status-off", cx),
        ("Off, 0 skills".to_owned(), true)
    );
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "clear-library-filters").label(),
            Some("Show on")
        );
    });
    click_rendered_id("clear-library-filters", cx);
    assert!(!view.read_with(cx, |view, cx| view.library_route.read(cx).model().only_off));
}

#[gpui::test]
fn off_is_a_side_of_the_page_not_a_filter(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    view.update_in(cx, |view, window, cx| {
        let search = view.library_route.read(cx).model().search.clone();
        search.update(cx, |state, cx| state.set_value("review", window, cx));
        assert_eq!(
            view.library_route.read(cx).page_request(cx).off_filter,
            engine::queries::ResourceOffFilter::OnlyOn
        );
        view.resource_route
            .update(cx, |route, cx| route.set_only_off(true, cx));
    });
    accept_counts(&view, (1, 2), cx);
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-filter").label(),
            Some("Filter")
        );
    });
}

#[gpui::test]
fn the_status_choice_sits_centred_and_clips_nothing(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Commands, 0, ShellFrame::uncached);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            route.set_resource_sort(
                engine::insights::resource_ordering::ResourceSort::LastObservedNewest,
            );
            cx.notify();
        });
    });
    let off_centre = |id: &'static str, cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            let centre = |id| desktop_ui::rendered_node(window, id).bounds().center().y;
            f32::from(centre(id) - centre("resource-page-name")).abs()
        })
    };
    accept_counts(&view, (128, 0), cx);
    assert!(off_centre("resource-result-summary", cx) <= 0.5);
    for width in [720., 760., 800., 900., 1440.] {
        cx.simulate_resize(gpui::size(px(width), px(900.)));
        settle(cx);
        accept_counts(&view, (128, 46), cx);
        for id in ["resource-status-on", "resource-status-off"] {
            let offset = off_centre(id, cx);
            assert!(offset <= 0.5, "{id} sits {offset}px off the page name");
        }
        cx.update(|window, _| {
            let bounds = |id| desktop_ui::rendered_node(window, id).bounds();
            // The page's own 1px border, then the gutter.
            assert_eq!(
                bounds("resource-new").right(),
                px(width - 1. - desktop_ui::tokens::PAGE_GUTTER),
                "New ends at the gutter at {width}"
            );
            assert!(
                bounds("resource-sort").right() <= bounds("resource-new").left(),
                "Sort overlaps New at {width}"
            );
            assert!(
                bounds("resource-status-off").right() <= bounds("resource-search-control").left(),
                "the choice overlaps search at {width}"
            );
        });
    }
}

/// Accepts an empty page with `off` resources turned off.
fn accept_empty_page_with_off(
    view: &Entity<KitlingDesktop>,
    off: usize,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            let request = route.page_request(cx);
            let request = route.start_initial_resource_page_request(request);
            let mut page = engine::read_models::ResourcePage::empty(
                engine::ids::LibraryId::from_u128(1),
                engine::ids::Generation::default(),
                &request,
            );
            page.off_count = off;
            route.accept_library_page(std::sync::Arc::new(page));
            cx.notify();
        });
    });
    settle(cx);
}

#[gpui::test]
fn all_off_empty_state_offers_show_off_instead_of_empty_library(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    accept_empty_page_with_off(&view, 2, cx);
    cx.update(|window, _| {
        let empty = desktop_ui::rendered_node(window, "resource-empty-state");
        assert!(
            empty
                .label()
                .is_some_and(|label| label.contains("Everything is turned off")),
            "expected Everything is turned off, got {:?}",
            empty.label()
        );
        let show_off = desktop_ui::rendered_node(window, "show-off-resources");
        assert_eq!(show_off.role(), Some(gpui::Role::Button));
        assert_eq!(show_off.label(), Some("Show off"));
    });
}

#[gpui::test]
fn a_search_matching_only_off_ones_offers_show_off_and_clear_search(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    let search = view.read_with(cx, |view, cx| {
        view.library_route.read(cx).model().search.clone()
    });
    cx.update(|window, cx| search.update(cx, |state, cx| state.set_value("zzz", window, cx)));
    accept_empty_page_with_off(&view, 2, cx);
    cx.update(|window, _| {
        assert_eq!(
            desktop_ui::rendered_node(window, "show-off-resources").label(),
            Some("Show off")
        );
        let clear = desktop_ui::rendered_node(window, "clear-library-filters");
        assert_eq!(clear.role(), Some(gpui::Role::Button));
        assert_eq!(clear.label(), Some("Clear search"));
    });
    click_rendered_id("clear-library-filters", cx);
    assert_eq!(cx.read(|cx| search.read(cx).value().to_string()), "");
}

#[gpui::test]
fn off_rows_carry_only_a_quiet_off_badge(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    // 1. Mixed search view shows the neutral inline Off pill and no Off banner or row Turn on.
    view.update_in(cx, |view, window, cx| {
        let search = view.library_route.read(cx).model().search.clone();
        search.update(cx, |state, cx| state.set_value("resource", window, cx));
        seed_resource_page_with(view, 1, |entry| entry.off = true, cx)
            .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        view.library_route.update(cx, |_, cx| cx.notify());
    });
    settle(cx);
    cx.update(|window, _| {
        let snapshots = gpui_base::test_support::snapshots(window);
        assert!(
            snapshots
                .iter()
                .any(|node| node.role() == Some(gpui::Role::Label) && node.label() == Some("Off")),
            "mixed search list should render an inline Off pill"
        );
        assert!(
            !snapshots
                .iter()
                .any(|node| node.path().last()
                    == Some(&gpui::ElementId::from("resource-off-banner"))),
            "mixed view must not show the Off-only banner"
        );
    });

    // 2. The off ones alone: the banner, and each row still only its quiet Off badge.
    view.update_in(cx, |view, window, cx| {
        let search = view.library_route.read(cx).model().search.clone();
        search.update(cx, |state, cx| state.set_value("", window, cx));
        view.library_route
            .update(cx, |route, _| route.set_only_off(true));
        seed_resource_page_with(view, 1, |entry| entry.off = true, cx)
            .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        view.library_route.update(cx, |_, cx| cx.notify());
    });
    settle(cx);
    cx.update(|window, _| {
        let banner = desktop_ui::rendered_node(window, "resource-off-banner");
        assert_eq!(banner.role(), Some(gpui::Role::Status));
        assert_eq!(
            banner.label(),
            Some("Stored in your Library with history, evals, and tags. Not delivered to any AI harness.")
        );
        let snapshots = gpui_base::test_support::snapshots(window);
        assert!(
            !snapshots.iter().any(|node| {
                node.role() == Some(gpui::Role::Button)
                    && node.label() == Some("Turn on Resource 0")
            }),
            "rows keep their right side clear: Turn on is in the menu and the details"
        );
        assert!(
            snapshots
                .iter()
                .any(|node| node.role() == Some(gpui::Role::Label) && node.label() == Some("Off")),
            "each off row keeps its quiet Off badge"
        );
    });
}

fn a_resource_item_is_highlighted_only_while_its_details_are_open(
    layout: LibraryLayout,
    cx: &mut gpui::TestAppContext,
) {
    let (view, _, cx) = mount(cx, Route::Skills, 3, ShellFrame::uncached);
    set_layout(&view, layout, cx);
    settle(cx);
    let first_selected = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .into_iter()
                .find(|node| {
                    matches!(
                        node.role(),
                        Some(gpui::Role::ListBoxOption | gpui::Role::GridCell)
                    ) && node
                        .label()
                        .is_some_and(|label| label.starts_with("Resource 0"))
                })
                .unwrap_or_else(|| panic!("Resource 0 row/card was not rendered"))
                .selected()
        })
    };

    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    assert_eq!(
        first_selected(cx),
        Some(true),
        "item is highlighted while its details are open"
    );

    view.update(cx, |view, cx| {
        view.resource_route
            .update(cx, |route, cx| route.set_inspector_visible(false, cx));
    });
    settle(cx);
    assert_eq!(
        first_selected(cx),
        Some(false),
        "item is not highlighted once details are closed"
    );
}

in_each_layout!(a_resource_item_is_highlighted_only_while_its_details_are_open);

/// Installs a supervisor that detects, and so makes active, only `active` harnesses.
fn install_supervisor_with_active(
    active: &'static [domain::harness::HarnessId],
    cx: &gpui::TestAppContext,
) {
    use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
    cx.update(|cx| {
        desktop_app::supervisor::ApplicationSupervisor::install_for_test(cx);
        let handle = cx
            .global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle();
        handle.set_harness_detector_for_test(move |host| {
            let configuration = host.snapshot();
            HarnessConfigurationReadModel {
                confirmed: configuration.confirmed,
                harnesses: runtime::harness_catalog::harnesses()
                    .into_iter()
                    .map(|harness| {
                        let detected = active.contains(&harness);
                        let enabled = configuration.is_enabled_for_detection(harness, detected);
                        DeviceHarnessState {
                            harness,
                            detected,
                            enabled,
                            active: detected && enabled,
                            folder: None,
                            folder_from_env: None,
                        }
                    })
                    .collect(),
            }
        });
        handle.configure_harnesses(cx, true, active.iter().copied());
    });
}

/// Library-wide status with larger cross-kind tag totals, while the Skills page holds only the
/// counts scoped to Skills: 12 skills, 4 tagged `imported`, 8 untagged.
fn seed_tag_counts_wider_than_the_page(
    view: &Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) {
    use engine::read_models::{LibraryStatusReadModel, TagSummary};
    let tag = |name: &str, resource_count| TagSummary {
        name: name.into(),
        resource_count,
    };
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
            status.tags = vec![tag("agent-only", 9), tag("imported", 74)];
            status.untagged_count = 149;
            route.accept_status(status);

            let request = route.page_request(cx);
            let request = route.start_initial_resource_page_request(request);
            let entries: Vec<_> = (0..12)
                .map(|i| desktop_app::resource_test_support::test_list_entry(&format!("skill-{i}")))
                .collect();
            let mut page =
                desktop_app::resource_test_support::test_resource_page(&request, entries);
            page.total_count = 12;
            page.on_count = 12;
            page.kind_counts = [12, 0, 0, 0];
            page.tag_counts = vec![("imported".into(), 4)];
            page.untagged_count = 8;
            assert_eq!(
                route.accept_library_page(std::sync::Arc::new(page)),
                crate::routes::library::library_route::ResourcePageAcceptance::Initial
            );
            cx.notify();
        });
    });
    settle(cx);
}

#[gpui::test]
fn filter_menu_shows_only_active_harnesses_and_page_scoped_tag_counts(
    cx: &mut gpui::TestAppContext,
) {
    use domain::harness::HarnessId;
    install_supervisor_with_active(&[HarnessId::ClaudeCode, HarnessId::Codex], cx);
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    settle(cx);
    seed_tag_counts_wider_than_the_page(&view, cx);

    click_rendered_id("resource-filter", cx);
    let menu_labels: Vec<String> = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.role() == Some(gpui::Role::MenuItem))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect()
    });
    assert!(
        menu_labels.iter().any(|label| label == "Claude Code"),
        "active harness Claude Code missing: {menu_labels:?}"
    );
    assert!(
        menu_labels.iter().any(|label| label == "Codex"),
        "active harness Codex missing: {menu_labels:?}"
    );
    for inactive in ["Cursor", "OpenCode", "DeepSeek", "Pi", "Gemini CLI", "Amp"] {
        assert!(
            !menu_labels.iter().any(|label| label == inactive),
            "inactive harness {inactive} must not appear in Filter menu: {menu_labels:?}"
        );
    }
    assert!(
        menu_labels
            .iter()
            .any(|label| label == "imported, 4 resources"),
        "tag count must be scoped to the current page (4), not library-wide (74): {menu_labels:?}"
    );
    assert!(
        menu_labels
            .iter()
            .any(|label| label == "Untagged, 8 resources"),
        "Untagged count must be scoped to the current page (8), not library-wide (149): {menu_labels:?}"
    );
    assert!(
        !menu_labels
            .iter()
            .any(|label| label.starts_with("agent-only")),
        "tags with zero matches on Skills must not appear: {menu_labels:?}"
    );
}

/// The Filter menu's items as announced.
fn menu_labels(cx: &mut gpui::VisualTestContext) -> Vec<String> {
    cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.role() == Some(gpui::Role::MenuItem))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect()
    })
}

#[gpui::test]
fn what_needs_a_decision_is_counted_above_the_list_and_listed_alone(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_presenters::{NEEDS_DECISION, resource_count_label};
    let (view, _, cx) = mount(cx, Route::Agents, 0, ShellFrame::uncached);
    let accept = |not_synced: usize, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, cx| {
            view.library_route.update(cx, |route, cx| {
                let request = route.start_initial_resource_page_request(route.page_request(cx));
                let entry = desktop_app::resource_test_support::test_list_entry("reviewer");
                let mut page =
                    desktop_app::resource_test_support::test_resource_page(&request, vec![entry]);
                (page.total_count, page.on_count) = (1, 1);
                page.not_synced_count = not_synced;
                page.tag_counts = vec![("imported".into(), 1)];
                route.accept_library_page(std::sync::Arc::new(page));
                cx.notify();
            });
        });
        settle(cx);
    };
    let not_synced = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.library_route.read(cx).page_request(cx).not_synced
        })
    };
    accept(0, cx);
    click_rendered_id("resource-filter", cx);
    let labels = menu_labels(cx);
    assert!(
        !labels.iter().any(|label| label.starts_with(NEEDS_DECISION)),
        "{labels:?}"
    );
    cx.simulate_keystrokes("escape");
    settle(cx);

    accept(3, cx);
    click_rendered_id("resource-filter", cx);
    let item = format!("{NEEDS_DECISION}, {}", resource_count_label(3));
    let center = cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.label() == Some(item.as_str()))
            .unwrap_or_else(|| panic!("no {item}"))
            .bounds()
            .center()
    });
    cx.simulate_click(center, gpui::Modifiers::none());
    settle(cx);
    assert!(not_synced(cx), "the page is asked for only those");
    assert!(crate::test_harness::drawn(
        "resource-not-synced-filter-chip",
        cx
    ));
    click_rendered_id("remove-not-synced-filter", cx);
    assert!(!not_synced(cx));

    accept(0, cx);
    assert!(!crate::test_harness::drawn("resource-decisions", cx));
    accept(3, cx);
    assert_eq!(
        crate::test_harness::label_of("resource-decisions", cx).as_deref(),
        Some("3 agents need a decision")
    );
    click_rendered_id("resource-show-decisions", cx);
    assert!(not_synced(cx));
    assert!(
        !crate::test_harness::drawn("resource-decisions", cx),
        "the page already lists them"
    );
}

#[gpui::test]
fn a_kinds_page_is_headed_by_its_own_name(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_projection::KindFilter;
    let (view, _, cx) = mount(cx, Route::Skills, 0, ShellFrame::uncached);
    for (kind, name) in [
        (KindFilter::Skill, "Skills"),
        (KindFilter::Agent, "Agents"),
        (KindFilter::Command, "Commands"),
    ] {
        view.update_in(cx, |view, window, cx| {
            view.activate_filter(kind, window, cx);
        });
        settle(cx);
        assert_eq!(
            crate::test_harness::label_of("resources-page-heading", cx).as_deref(),
            Some(name)
        );
    }
}
