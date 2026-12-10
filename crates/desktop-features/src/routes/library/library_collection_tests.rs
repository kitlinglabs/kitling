//! The Library's Resource collection as drawn: its list and grid, toolbar, filters and notices.

use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_route::LibraryCollectionView;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{ShellFrame, collection_pane, mount, rendered, select_resource, settle};
use crate::verify::mount::seed_resource_page_with;
use desktop_app::navigation::Route;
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

/// One test per view the collection can be drawn in: the compact list is the list with shorter
/// rows.
macro_rules! in_each_view {
    ($($check:ident),+ $(,)?) => {
        $(
            mod $check {
                use super::LibraryCollectionView;

                #[gpui::test]
                fn list(cx: &mut gpui::TestAppContext) {
                    super::$check(LibraryCollectionView::List, cx);
                }

                #[gpui::test]
                fn grid(cx: &mut gpui::TestAppContext) {
                    super::$check(LibraryCollectionView::Grid, cx);
                }
            }
        )+
    };
}

in_each_view!(
    tab_leaves_the_resource_collection_after_one_stop,
    collection_items_keep_their_element_identity_when_the_page_shifts,
    resources_whose_every_copy_is_gone_show_a_not_installed_badge,
);

fn set_collection_view(
    view: &Entity<KitlingDesktop>,
    collection_view: LibraryCollectionView,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.library_route
            .update(cx, |route, _| route.set_collection_view(collection_view));
    });
}

fn tab_leaves_the_resource_collection_after_one_stop(
    collection_view: LibraryCollectionView,
    cx: &mut gpui::TestAppContext,
) {
    let (view, harness, cx) = mount(cx, Route::Resources, 6, ResourceCollectionHarness::new);
    set_collection_view(&view, collection_view, cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        view.update(cx, |view, cx| view.focus_library_collection(window, cx));
        window.draw(cx).clear(cx);
        window.focus_next(cx);
        window.draw(cx).clear(cx);
        let after = harness.read(cx).after.clone();
        assert!(
            after.is_focused(window),
            "{collection_view:?}: one Tab must leave the collection"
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
        Route::Resources,
        20 * desktop_ui::tokens::RESOURCE_GRID_COLUMNS,
        ShellFrame::cached,
    );
    set_collection_view(&view, LibraryCollectionView::Grid, cx);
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

/// A row's element identity belongs to its Resource, not its position: when the page shifts,
/// element state (pressed, hovered, tooltip) stays with the Resource it was created for.
fn collection_items_keep_their_element_identity_when_the_page_shifts(
    collection_view: LibraryCollectionView,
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

    let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    set_collection_view(&view, collection_view, cx);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |_, cx| cx.notify());
    });
    settle(cx);
    let role = match collection_view {
        LibraryCollectionView::Grid => Role::GridCell,
        _ => Role::ListBoxOption,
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
            "{collection_view:?}: {id:?} moved to {:?}",
            node.label()
        );
    });
}

/// The Library view switcher is a segmented tab bar: each icon-only tab is named, the current
/// view is selected, and choosing a tab switches the collection to that view.
#[gpui::test]
fn library_view_switcher_names_its_tabs_and_switches_the_view(cx: &mut gpui::TestAppContext) {
    use gpui::Role;
    fn tab(window: &Window, ix: usize) -> gpui_base::test_support::ElementSnapshot {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.path()
                    .contains(&gpui::ElementId::from("resource-layout-switcher"))
                    && node.path().last() == Some(&gpui::ElementId::from(ix))
                    && node.role() == Some(Role::Tab)
            })
            .unwrap_or_else(|| panic!("no layout tab {ix}"))
    }

    let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
    settle(cx);
    let compact = cx.update(|window, _| {
        let labels: Vec<_> = (0..3)
            .map(|ix| tab(window, ix).label().map(str::to_owned))
            .collect();
        assert_eq!(
            labels,
            [
                Some("List view".to_owned()),
                Some("Compact list view".to_owned()),
                Some("Grid view".to_owned()),
            ]
        );
        assert_eq!(tab(window, 0).selected(), Some(true));
        assert_eq!(tab(window, 1).selected(), Some(false));
        tab(window, 1).bounds().center()
    });
    cx.simulate_click(compact, gpui::Modifiers::default());
    settle(cx);
    cx.update(|window, cx| {
        assert_eq!(
            view.read(cx)
                .library_route
                .read(cx)
                .model()
                .preferred_collection_view,
            LibraryCollectionView::CompactList
        );
        assert_eq!(tab(window, 1).selected(), Some(true));
    });
}

/// The result count belongs to the filter shown: choosing a harness never keeps the unfiltered
/// count, and the filtered page's count replaces it.
#[gpui::test]
fn the_result_count_follows_the_harness_filter(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, _, cx) = mount(cx, Route::Resources, 0, ResourceCollectionHarness::new);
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
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter {
                    harness: Some(HarnessId::ClaudeCode),
                    reset_kind: false,
                },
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

/// At the default window size with the details closed, the list shows at least 15 rows (12
/// with the previous 68 px rows).
#[gpui::test]
fn at_least_fifteen_rows_fit_at_the_default_window_size(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Resources, 40, ShellFrame::cached);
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

/// With every kind shown, no kind chip sits in the toolbar; a kind filter shows its chip.
#[gpui::test]
fn the_kind_chip_shows_only_while_a_kind_is_filtered(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 3, ResourceCollectionHarness::new);
    settle(cx);
    assert!(!rendered("resource-kind-filter", cx));
    assert!(
        rendered("add-resource-filter", cx),
        "Filters still adds a kind"
    );
    view.update(cx, |view, cx| {
        view.resource_route
            .update(cx, |route, cx| route.set_kind_filter(KindFilter::Skill, cx));
    });
    settle(cx);
    assert!(rendered("resource-kind-filter", cx));
}

/// An "is" harness filter reads as one short chip: the harness and a remove button.
/// "Is not" keeps the full chip.
#[gpui::test]
fn an_is_harness_filter_reads_as_one_short_chip(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, _, cx) = mount(cx, Route::Resources, 3, ResourceCollectionHarness::new);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.handle_collection_event(
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter {
                    harness: Some(HarnessId::ClaudeCode),
                    reset_kind: false,
                },
                window,
                cx,
            );
        });
    });
    settle(cx);
    assert!(!rendered("resource-harness-property", cx));
    assert!(!rendered("resource-harness-operator", cx));
    cx.update(|window, _| {
        let value = desktop_ui::rendered_node(window, "resource-harness-filter");
        assert_eq!(value.label(), Some("Available in: Claude Code"));
        let remove = desktop_ui::rendered_node(window, "remove-harness-filter");
        assert_eq!(remove.label(), Some("Remove Harness filter"));
    });
}

/// The activity period is chosen in the sort menu, and the sort control names it.
#[gpui::test]
fn the_activity_period_is_part_of_the_sort_control(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 3, ResourceCollectionHarness::new);
    view.update(cx, |view, cx| {
        collection_pane(view, cx).update(cx, |collection, cx| {
            collection.set_resource_sort(
                engine::insights::resource_ordering::ResourceSort::LastObservedNewest,
                cx,
            );
        });
    });
    settle(cx);
    assert!(!rendered("resource-activity-window", cx));
    cx.update(|window, _| {
        let sort = desktop_ui::rendered_node(window, "resource-sort");
        assert_eq!(sort.label(), Some("Sort by Recently used · 30 days"));
    });
}

/// Beside the details the toolbar is one row: no count or view switcher, and the filter field
/// collapses to an icon that opens it.
#[gpui::test]
fn the_toolbar_is_one_row_beside_the_details(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 3, ResourceCollectionHarness::new);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    settle(cx);
    assert!(rendered("resource-result-summary", cx));
    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    assert!(!rendered("resource-result-summary", cx));
    assert!(!rendered("resource-layout-switcher", cx));
    assert!(!rendered("resource-search-control", cx));
    let toggle = cx.update(|window, _| desktop_ui::rendered_node(window, "resource-search-toggle"));
    assert_eq!(toggle.label(), Some("Search resources"));
    cx.simulate_click(toggle.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert!(rendered("resource-search-control", cx));
}

/// A Library refresh that fails above items already shown: a quiet "Couldn’t refresh" status
/// whose "Try again" emits one reload and then gives way to "Updating" while its retry runs.
/// When the failure shows and when its retry does is covered by the `LibraryDataErrorBanner`
/// tests.
#[gpui::test]
fn a_failed_library_refresh_retries_once(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_collection_view::ResourceCollectionEvent;
    use std::{cell::Cell, rc::Rc};
    let (view, _, cx) = mount(cx, Route::Resources, 3, ResourceCollectionHarness::new);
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
        library.session_mut().open_mut().attached();
        library.session_mut().finish_initial_resource_page();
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

fn resources_whose_every_copy_is_gone_show_a_not_installed_badge(
    collection_view: LibraryCollectionView,
    cx: &mut gpui::TestAppContext,
) {
    let (view, _, cx) = mount(cx, Route::Resources, 0, ResourceCollectionHarness::new);
    view.update(cx, |view, cx| {
        seed_resource_page_with(
            view,
            1,
            |entry| {
                entry.source_count = 1;
                entry.available_harnesses.clear();
            },
            cx,
        )
        .unwrap_or_else(|error| panic!("seeding failed: {error}"));
    });
    set_collection_view(&view, collection_view, cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let badge = desktop_ui::rendered_node(window, "resource-not-installed-anywhere");
        assert_eq!(badge.role(), Some(gpui::Role::Label));
        assert_eq!(
            badge.label(),
            Some(crate::routes::resources::resource_presenters::NOT_INSTALLED_ANYWHERE_LABEL)
        );
    });
}

/// Home and End jump to the first and last Resource, as they do in the Prompts and Contexts
/// lists.
#[gpui::test]
fn home_and_end_jump_to_either_end_of_the_resource_list(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 4, ShellFrame::uncached);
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

/// The Library's selection bar is a toolbar: once two Resources are selected, Left and Right
/// move focus between its controls and stay inside it.
#[gpui::test]
fn the_library_selection_bar_moves_focus_with_the_arrow_keys(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::uncached);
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

#[gpui::test]
fn toolbar_off_count_button_opens_off_filter_and_hides_when_empty_or_off_active(
    cx: &mut gpui::TestAppContext,
) {
    let (view, _, cx) = mount(cx, Route::Resources, 2, ShellFrame::uncached);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            if let Some(page) = route.model().library_resource_page.clone() {
                let mut updated = (*page).clone();
                updated.off_count = 3;
                let request = route.page_request(cx);
                let _ = route.start_initial_resource_page_request(request);
                route.accept_library_page(std::sync::Arc::new(updated));
            }
            cx.notify();
        });
    });
    settle(cx);
    let center = cx.update(|window, _| {
        let button = desktop_ui::rendered_node(window, "resource-off-count");
        assert_eq!(button.role(), Some(gpui::Role::Button));
        assert_eq!(button.label(), Some("Show 3 off resources"));
        button.bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::none());
    settle(cx);
    assert!(
        view.read_with(cx, |view, cx| view.library_route.read(cx).model().only_off),
        "clicking the toolbar N off button enables the Off filter"
    );
    cx.update(|window, _| {
        let snapshots = gpui_base::test_support::snapshots(window);
        assert!(
            !snapshots.iter().any(
                |node| node.path().last() == Some(&gpui::ElementId::from("resource-off-count"))
            ),
            "the N off button hides while the Off filter is active"
        );
    });
}

#[gpui::test]
fn all_off_empty_state_offers_show_off_instead_of_empty_library(cx: &mut gpui::TestAppContext) {
    let (view, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::uncached);
    view.update(cx, |view, cx| {
        view.library_route.update(cx, |route, cx| {
            let request = route.page_request(cx);
            let request = route.start_initial_resource_page_request(request);
            let mut page = engine::read_models::ResourcePage::empty(
                engine::ids::LibraryId::from_u128(1),
                engine::ids::Generation::default(),
                &request,
            );
            page.off_count = 2;
            route.accept_library_page(std::sync::Arc::new(page));
            cx.notify();
        });
    });
    settle(cx);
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
fn off_view_shows_banner_and_turn_on_row_button_while_mixed_view_shows_off_pill(
    cx: &mut gpui::TestAppContext,
) {
    let (view, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::uncached);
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

    // 2. Filters -> Off view shows the banner + row Turn on button and omits the inline Off pill.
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
            snapshots.iter().any(|node| {
                node.role() == Some(gpui::Role::Button)
                    && node.label() == Some("Turn on Resource 0")
            }),
            "Off view rows should offer an inline Turn on button"
        );
        assert!(
            !snapshots
                .iter()
                .any(|node| node.role() == Some(gpui::Role::Label) && node.label() == Some("Off")),
            "Off view rows must not repeat the inline Off pill"
        );
    });
}
