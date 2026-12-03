//! Presentation tests for the desktop shell and its pane views.

use super::*;
use crate::actions::{
    ClearLibraryFilters, NewPrompt, ShowAbout, ShowPrompts, ShowResources, ShowSettings, ToggleFps,
};
use crate::routes::library::library_projection::KindFilter;
use crate::shell::navigation::SettingsPage;
use crate::shell::primary_sidebar::PrimarySidebarEvent;
use crate::test_harness::{
    ShellFrame, collection_pane, frame_harness, inspector, mount, notification_counter,
    select_resource, settle, shell_window,
};
use crate::verify::mount::{seed_resource_page, seed_resource_page_with};
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::setup::SetupSession;
use gpui::div;
use gpui::px;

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

const COLLECTION_VIEWS: [crate::routes::library::library_route::LibraryCollectionView; 2] = [
    crate::routes::library::library_route::LibraryCollectionView::List,
    crate::routes::library::library_route::LibraryCollectionView::Grid,
];

fn set_collection_view(
    view: &Entity<KitlingDesktop>,
    collection_view: crate::routes::library::library_route::LibraryCollectionView,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.library_route
            .update(cx, |route, _| route.set_collection_view(collection_view));
    });
}

#[gpui::test]
fn tab_leaves_the_resource_collection_after_one_stop(cx: &mut gpui::TestAppContext) {
    for collection_view in COLLECTION_VIEWS {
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
    set_collection_view(
        &view,
        crate::routes::library::library_route::LibraryCollectionView::Grid,
        cx,
    );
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
#[gpui::test]
fn collection_items_keep_their_element_identity_when_the_page_shifts(
    cx: &mut gpui::TestAppContext,
) {
    use gpui::Role;
    // Windows in one test App share gpui-base's registry, so the role picks this view's items.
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

    for collection_view in COLLECTION_VIEWS {
        let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::cached);
        set_collection_view(&view, collection_view, cx);
        view.update(cx, |view, cx| {
            view.library_route.update(cx, |_, cx| cx.notify());
        });
        settle(cx);
        let role = match collection_view {
            crate::routes::library::library_route::LibraryCollectionView::Grid => Role::GridCell,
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
}

/// The Library view switcher is a segmented tab bar: each icon-only tab is named, the current
/// view is selected, and choosing a tab switches the collection to that view.
#[gpui::test]
fn library_view_switcher_names_its_tabs_and_switches_the_view(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_route::LibraryCollectionView;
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

fn begin_mutation(
    view: &Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) -> MutationTicket {
    view.update(cx, |view, cx| {
        view.mutation_state.update(cx, MutationState::begin)
    })
}

fn finish_mutation(
    view: &Entity<KitlingDesktop>,
    ticket: MutationTicket,
    cx: &mut gpui::VisualTestContext,
) {
    view.update(cx, |view, cx| {
        view.mutation_state
            .update(cx, |state, cx| state.finish(ticket, cx));
    });
}

/// Counts the notifications `MutationState` sends observers such as the progress bar.
fn observe_mutation_notifications(
    view: &Entity<KitlingDesktop>,
    cx: &mut gpui::VisualTestContext,
) -> (Subscription, std::rc::Rc<std::cell::Cell<usize>>) {
    let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
    let counter = std::rc::Rc::clone(&notifications);
    let mutation_state = view.read_with(cx, |view, _| view.mutation_state.clone());
    let subscription =
        cx.update(|_, cx| cx.observe(&mutation_state, move |_, _| counter.set(counter.get() + 1)));
    (subscription, notifications)
}

/// Whichever overlapping mutation finishes first, the state stays busy until the last, and
/// observers hear only the two changes of the flag.
#[gpui::test]
fn overlapping_mutations_keep_the_shell_busy_until_the_last_finishes(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    let (_subscription, notifications) = observe_mutation_notifications(&view, cx);
    let restore = begin_mutation(&view, cx);
    let delete = begin_mutation(&view, cx);
    assert_eq!(
        notifications.get(),
        1,
        "only the first begin changes the flag"
    );
    finish_mutation(&view, restore, cx);
    assert!(view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 1, "the flag has not changed");
    finish_mutation(&view, delete, cx);
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 2);
}

/// A Library switch forgets outstanding mutations. One that answers afterwards belongs to the
/// Library that was left, and cannot end a mutation that began since.
#[gpui::test]
fn a_mutation_forgotten_by_a_library_switch_cannot_end_a_newer_one(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let forgotten = begin_mutation(&view, cx);
    view.update(cx, |view, cx| {
        view.mutation_state
            .update(cx, MutationState::forget_outstanding);
    });
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
    let newer = begin_mutation(&view, cx);
    let (_subscription, notifications) = observe_mutation_notifications(&view, cx);
    finish_mutation(&view, forgotten, cx);
    assert!(view.read_with(cx, KitlingDesktop::mutation_busy));
    assert_eq!(notifications.get(), 0, "a late finish changes nothing");
    finish_mutation(&view, newer, cx);
    assert!(!view.read_with(cx, KitlingDesktop::mutation_busy));
}

#[gpui::test]
fn editor_transition_resumes_when_saving_finishes_without_polling(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};
    let (view, cx) = shell_window(cx);
    let save = begin_mutation(&view, cx);
    let allowed = Rc::new(Cell::new(None));
    cx.update(|window, cx| {
        let guard = view.update(cx, |view, cx| view.confirm_editor_transition(window, cx));
        let allowed = Rc::clone(&allowed);
        cx.spawn(async move |_| allowed.set(Some(guard.await)))
            .detach();
    });
    cx.run_until_parked();
    assert_eq!(
        allowed.get(),
        None,
        "the transition waits while a save is in flight"
    );
    finish_mutation(&view, save, cx);
    // No clock advance: completion must be observed, not discovered by a timer.
    cx.run_until_parked();
    assert_eq!(allowed.get(), Some(true));
}

/// The Library route notifies on every query and page change; Settings shows only its status
/// read model, so it re-renders when that changes and not for the rest.
#[gpui::test]
fn settings_rerenders_only_when_the_library_status_it_shows_changes(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let (library_route, settings_view) = view.update_in(cx, |view, window, cx| {
        (view.library_route.clone(), view.settings_view(window, cx))
    });
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let _counter = cx.update({
        let notified = notified.clone();
        move |_, cx| cx.observe(&settings_view, move |_, _| notified.set(notified.get() + 1))
    });
    settle(cx);
    notified.set(0);
    library_route.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "nothing Settings shows changed");
    library_route.update(cx, |route, cx| {
        route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
            engine::ids::LibraryId::from_u128(1),
        ));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(notified.get(), 1, "the status changed");
}

/// The Library session, Setup, mutation and Resources state notify for far more than Settings
/// shows; Settings re-renders only when what it shows from them changed.
#[gpui::test]
fn settings_ignores_notifications_that_change_nothing_it_shows(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let (settings_view, library, setup_route, mutation_state, resource_route) =
        view.update_in(cx, |view, window, cx| {
            let settings_view = view.settings_view(window, cx);
            let library = view.library.read(cx);
            (
                settings_view,
                view.library.clone(),
                library.setup_route().clone(),
                library.mutation_state().clone(),
                view.resource_route.clone(),
            )
        });
    let (notified, _subscription) = notification_counter(&settings_view, cx);
    settle(cx);
    notified.set(0);
    library.update(cx, |_, cx| cx.notify());
    setup_route.update(cx, |_, cx| cx.notify());
    mutation_state.update(cx, |_, cx| cx.notify());
    resource_route.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "nothing Settings shows changed");

    let ticket = mutation_state.update(cx, MutationState::begin);
    cx.run_until_parked();
    assert_eq!(
        notified.get(),
        1,
        "Clear history is disabled while a change saves"
    );
    mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
    cx.run_until_parked();
    assert_eq!(notified.get(), 2);
}

/// The Settings view shows a harness's instruction page in place of the Harnesses list, with
/// the inline editor, and its Back button reaches the shell.
#[gpui::test]
fn settings_view_shows_the_harness_instruction_page(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        let draft = crate::routes::resource_editor::state::EditorDraft {
            name: "Codex instructions".into(),
            content: "Explain changes plainly.".into(),
            ..crate::routes::resource_editor::state::EditorDraft::empty(
                domain::resource::ResourceKind::Instruction,
            )
        };
        let editor = view.resource_editor(window, cx).read(cx).state().clone();
        assert!(editor.update(cx, |state, cx| {
            state.start_editor(ResourceAuthoringIntent::Create, &draft, window, cx)
        }));
        editor.update(cx, |state, cx| {
            state.instruction_context = Some(
                crate::routes::resource_editor::state::InstructionEditorContext {
                    harness: domain::harness::HarnessId::Codex,
                    shared_with: Vec::new(),
                    file_name: None,
                },
            );
            cx.notify();
        });
        view.settings_route.update(cx, |route, cx| {
            route.set_page(SettingsPage::Harnesses, cx);
            route.start_new_instruction(domain::harness::HarnessId::Codex, cx);
        });
        view.set_route(Route::Settings, window, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        let back = rendered_node(window, "back-to-harnesses");
        assert_eq!(back.role(), Some(gpui::Role::Button));
        assert_eq!(back.label(), Some("Harnesses"));
    });
    click_rendered(&["back-to-harnesses"], cx);
    view.read_with(cx, |view, cx| {
        assert!(
            view.resource_editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent(cx).is_none()),
            "Back settles the open instruction editor"
        );
    });
}

#[gpui::test]
fn reopening_same_resource_after_settings_restores_preview(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let content = "# Reading survives navigation\n\nThe resource is still here.";
    let detail = desktop_app::resource_test_support::test_resource_detail(
        "resource:reading",
        "revision:reading",
        content,
    );
    let preview_reads = |view: &KitlingDesktop, cx: &mut App| {
        let preview = inspector(view, cx).read(cx).content_text().clone();
        preview.update(cx, |preview, cx| {
            preview.select_all(cx);
            preview
                .selected_text()
                .contains("Reading survives navigation")
        })
    };
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            select_resource(view, detail.resource.id.as_str(), Some(true), cx);
            view.resource_route.update(cx, |route, cx| {
                route.replace_detail(detail.clone(), window, cx);
            });
            assert!(preview_reads(view, cx));

            // Settings clears the document while retaining the selection and edit session.
            view.set_route(Route::Settings, window, cx);
            view.set_route(Route::Resources, window, cx);
            view.resource_route.update(cx, |route, cx| {
                route.set_inspector_visible(true, cx);
                route.replace_detail(detail, window, cx);
            });

            assert_eq!(
                inspector(view, cx)
                    .read(cx)
                    .content()
                    .read(cx)
                    .value()
                    .as_ref(),
                content
            );
            assert!(
                preview_reads(view, cx),
                "reopening the unchanged resource must restore its rendered document"
            );
        });
    });
}

#[gpui::test]
fn resource_type_switching_preserves_authored_fields(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorDraft;
    use domain::resource::ResourceKind;
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            let expected = EditorDraft {
                kind: ResourceKind::Command,
                name: "Review changes".into(),
                description: "Preserve this description".into(),
                tags: "review, desktop".into(),
                content: "# Instructions\n\nPreserve this content.".into(),
            };
            let initial = EditorDraft {
                kind: ResourceKind::Agent,
                ..expected.clone()
            };
            let editor = view.resource_editor(window, cx);
            let state = editor.read(cx).state().clone();
            assert!(state.update(cx, |state, cx| {
                state.start_editor(ResourceAuthoringIntent::Create, &initial, window, cx)
            }));
            editor.update(cx, |editor, cx| {
                editor.creation_mut().begin_creation(
                    crate::routes::resource_editor::controller::CreateResourceContext {
                        kind: ResourceKind::Agent,
                        return_scope: KindFilter::All,
                        workspace:
                            desktop_app::workspace_selection::WorkspaceSelection::GlobalVault,
                        model_invocation: false,
                    },
                );
                editor.set_editor_kind(ResourceKind::Command, cx);
            });
            assert_eq!(state.read(cx).current_draft(cx), expected);
            assert_eq!(
                editor
                    .read(cx)
                    .creation()
                    .creation_context()
                    .map(|context| context.kind),
                Some(ResourceKind::Command)
            );
        });
    });
}

#[gpui::test]
fn kind_filter_changes_restore_with_back_and_forward(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.activate_filter(KindFilter::Skill, window, cx);
            view.activate_filter(KindFilter::Agent, window, cx);
            assert!(view.shell_state().read(cx).history().can_go_back());
            view.navigate_back(&crate::actions::NavigateBack, window, cx);
            assert_eq!(
                view.library_route.read(cx).model().kind_filter,
                KindFilter::Skill
            );
            view.navigate_forward(&crate::actions::NavigateForward, window, cx);
            assert_eq!(
                view.library_route.read(cx).model().kind_filter,
                KindFilter::Agent
            );
            let index = view.shell_state().read(cx).history().current_index();
            view.activate_filter(KindFilter::Agent, window, cx);
            assert_eq!(view.shell_state().read(cx).history().current_index(), index);
            view.activate_filter(KindFilter::All, window, cx);
            view.navigate_back(&crate::actions::NavigateBack, window, cx);
            assert_eq!(
                view.library_route.read(cx).model().kind_filter,
                KindFilter::Agent
            );
        });
    });
}

/// "All resources" is a place, not a filter reset: a harness filter chosen in Filters stays, as
/// a kind filter does.
#[gpui::test]
fn all_resources_keeps_the_harness_filter(cx: &mut gpui::TestAppContext) {
    use domain::harness::HarnessId;
    let (view, cx) = shell_window(cx);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.handle_collection_event(
                &crate::routes::library::library_collection_view::ResourceCollectionEvent::HarnessFilter {
                    harness: Some(HarnessId::Cursor),
                    reset_kind: false,
                },
                window,
                cx,
            );
            view.show_resources(&ShowResources, window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .library_route
            .read(cx)
            .model()
            .harness_filter),
        Some(HarnessId::Cursor)
    );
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

/// Whether the last frame rendered an element with `id`.
fn rendered(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, _| gpui_base::test_support::find(window, &[], &id.into()).is_some())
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

/// Whether the sidebar item `id` is rendered as the selected item.
fn sidebar_item_selected(id: &'static str, cx: &mut gpui::VisualTestContext) -> Option<bool> {
    let path = [
        gpui::ElementId::from(id),
        gpui::ElementId::from("sidebar-item"),
    ];
    cx.update(|window, _| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&path))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
            .selected()
    })
}

/// The shell places each route's cached view and chrome: the detail pane opens beside the
/// collection for a listed selection, every Settings page shows with its sidebar item selected,
/// and each route's titlebar offers its own create action.
#[gpui::test]
fn full_shell_renders_every_route_with_cached_panes(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    view.update(cx, |view, cx| {
        seed_resource_page(view, 4, cx).unwrap_or_else(|error| panic!("seeding failed: {error}"));
        select_resource(view, "resource-0", None, cx);
    });
    settle(cx);
    let detail_shown = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"close-resource-details-loading".into())
                .is_some()
        })
    };
    assert!(!detail_shown(cx), "a selection alone keeps the collection");
    view.update(cx, |view, cx| {
        view.resource_route
            .update(cx, |route, cx| route.set_inspector_visible(true, cx));
    });
    settle(cx);
    assert!(
        detail_shown(cx),
        "showing the details of a listed selection opens the detail pane"
    );
    view.update_in(cx, |view, window, cx| {
        let detail = desktop_app::resource_test_support::test_resource_detail(
            "resource-0",
            "revision",
            "Body",
        );
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    settle(cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"resource-more-actions".into()).is_some(),
            "the detail pane shows the loaded detail"
        );
    });
    for page in SettingsPage::ALL {
        view.update_in(cx, |view, window, cx| {
            view.settings_route
                .update(cx, |route, cx| route.set_page(page, cx));
            view.set_route(Route::Settings, window, cx);
        });
        settle(cx);
        let id = match page {
            SettingsPage::General => "settings-nav-general",
            SettingsPage::Harnesses => "settings-nav-harnesses",
            SettingsPage::Agents => "settings-nav-agents",
            SettingsPage::Evals => "settings-nav-evals",
            SettingsPage::Sources => "settings-nav-sources",
            SettingsPage::Appearance => "settings-nav-appearance",
            SettingsPage::Account => "settings-nav-account",
            SettingsPage::About => "settings-nav-about",
        };
        assert_eq!(sidebar_item_selected(id, cx), Some(true), "{page:?}");
    }
    for (route, create) in [
        (Route::Setup, None),
        (Route::Prompts, Some("New prompt")),
        (Route::Contexts, Some("New context")),
        (Route::Resources, Some("New resource")),
    ] {
        view.update_in(cx, |view, window, cx| view.set_route(route, window, cx));
        settle(cx);
        cx.update(|window, _| {
            let shown =
                gpui_base::test_support::find(window, &[], &"titlebar-create-resource".into())
                    .map(|node| node.label().map(str::to_owned));
            assert_eq!(
                shown,
                create.map(|label| Some(label.to_owned())),
                "{route:?}"
            );
        });
    }
    assert_eq!(
        view.read_with(cx, |view, cx| view
            .resource_route
            .read(cx)
            .selected_id(cx)
            .map(ToString::to_string)),
        Some("resource-0".to_owned()),
        "the selection survives the round trip"
    );
}

/// Every menu item and shortcut reaches the shell: each app action is handled with the main
/// window focused, the navigation actions land on their route, and the shipped keybindings
/// resolve to the same handlers.
#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of actions per dispatch mode"
)]
fn every_app_action_dispatches_to_the_shell(cx: &mut gpui::TestAppContext) {
    use crate::actions::{
        CancelEditor, ChooseProjectFolder, CloseResourceDetails, CloseWindow, DeleteResource,
        EditResource, FocusSearch, ImportResource, MinimizeWindow, NavigateBack, NavigateForward,
        NewAgent, NewCommand, NewContext, NewResource, OpenGlobalSearch, RefreshStatus, RetrySetup,
        ReturnToLibrary, SaveResource, ShowSetup, SkipSetup, ToggleSidebar, ZoomWindow,
    };
    let (view, cx) = crate::test_harness::root_shell_window(cx);
    settle(cx);
    cx.update(|window, cx| {
        let focus = view.focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);

    // Registered on the focused shell. Actions that open native pickers, component dialogs, or
    // window chrome, or that persist Setup preferences, are checked for availability only. Save
    // and Cancel Editing are handled only while an editor is open (checked at the end).
    let registered: Vec<Box<dyn gpui::Action>> = vec![
        Box::new(ShowResources),
        Box::new(ShowPrompts),
        Box::new(crate::actions::ShowContexts),
        Box::new(crate::actions::ShowUsage),
        Box::new(ShowSettings),
        Box::new(ShowAbout),
        Box::new(crate::actions::StartNewLibrary),
        Box::new(ChooseProjectFolder),
        Box::new(ShowSetup),
        Box::new(SkipSetup),
        Box::new(RetrySetup),
        Box::new(ReturnToLibrary),
        Box::new(RefreshStatus),
        Box::new(NewResource),
        Box::new(NewAgent),
        Box::new(NewCommand),
        Box::new(NewPrompt),
        Box::new(NewContext),
        Box::new(OpenGlobalSearch),
        Box::new(ImportResource),
        Box::new(EditResource),
        Box::new(DeleteResource),
        Box::new(FocusSearch),
        Box::new(ClearLibraryFilters),
        Box::new(CloseResourceDetails),
        Box::new(NavigateBack),
        Box::new(NavigateForward),
        Box::new(ToggleSidebar),
        Box::new(ToggleFps),
        Box::new(MinimizeWindow),
        Box::new(ZoomWindow),
        Box::new(CloseWindow),
    ];
    cx.update(|window, cx| {
        for action in &registered {
            assert!(
                window.is_action_available(action.as_ref(), cx),
                "{} is not handled by the focused shell",
                action.name()
            );
        }
    });
    cx.update(|window, cx| {
        for action in [&SaveResource as &dyn gpui::Action, &CancelEditor] {
            assert!(
                !window.is_action_available(action, cx),
                "{} is available without an editor",
                action.name()
            );
        }
    });

    let route = |cx: &mut gpui::VisualTestContext| view.read_with(cx, KitlingDesktop::route);
    let expectations: [(Box<dyn gpui::Action>, Route); 7] = [
        (Box::new(ShowPrompts), Route::Prompts),
        (Box::new(crate::actions::ShowContexts), Route::Contexts),
        (Box::new(ShowSettings), Route::Settings),
        (Box::new(ShowResources), Route::Resources),
        (Box::new(NavigateBack), Route::Settings),
        (Box::new(NavigateForward), Route::Resources),
        (Box::new(ShowAbout), Route::Settings),
    ];
    for (action, expected) in expectations {
        let name = action.name();
        cx.update(|window, cx| window.dispatch_action(action, cx));
        settle(cx);
        assert_eq!(route(cx), expected, "{name} landed on the wrong route");
    }
    view.read_with(cx, |view, cx| {
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::About);
    });

    // State-only actions run without a Library and leave the shell consistent.
    let collapsed = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.shell_state().read(cx).sidebar_collapsed()
        })
    };
    let collapsed_before = collapsed(cx);
    for action in [
        Box::new(ToggleSidebar) as Box<dyn gpui::Action>,
        Box::new(ToggleFps),
        Box::new(RefreshStatus),
        Box::new(RetrySetup),
        Box::new(ClearLibraryFilters),
        Box::new(CloseResourceDetails),
    ] {
        cx.update(|window, cx| window.dispatch_action(action, cx));
        settle(cx);
    }
    assert_ne!(collapsed(cx), collapsed_before);

    // The shipped shortcuts resolve to the same handlers.
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    for (keystroke, expected) in [
        ("cmd-1", Route::Resources),
        ("cmd-2", Route::Prompts),
        ("cmd-3", Route::Contexts),
        ("cmd-4", Route::Discover),
        ("cmd-5", Route::Usage),
        ("cmd-,", Route::Settings),
        ("cmd-[", Route::Usage),
        ("cmd-]", Route::Settings),
    ] {
        cx.simulate_keystrokes(keystroke);
        settle(cx);
        assert_eq!(route(cx), expected, "{keystroke} landed on the wrong route");
    }

    // With an editor open, Save and Cancel Editing reach it; cancelling closes it again.
    let editing = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| {
            (
                window.is_action_available(&SaveResource, cx),
                window.is_action_available(&CancelEditor, cx),
            )
        })
    };
    cx.update(|window, cx| window.dispatch_action(Box::new(NewResource), cx));
    settle(cx);
    assert_eq!(editing(cx), (true, true), "the New resource editor is open");
    cx.update(|window, cx| window.dispatch_action(Box::new(CancelEditor), cx));
    settle(cx);
    assert_eq!(
        editing(cx),
        (false, false),
        "Cancel Editing closed the editor"
    );
}

/// The sidebar is gpui-component's `SidebarMenuItem`: each item is a Tab stop that Enter
/// activates, and the current route is its selected item.
#[gpui::test]
fn primary_sidebar_items_are_keyboard_reachable_and_announce_the_route(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    settle(cx);
    let item_path = |id: &'static str| {
        [
            gpui::ElementId::from(id),
            gpui::ElementId::from("sidebar-item"),
        ]
    };
    let item = |window: &Window, id: &'static str| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&item_path(id)))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
    };
    cx.update(|window, _| {
        let contexts = item(window, "primary-nav-contexts");
        assert_eq!(contexts.role(), Some(gpui::Role::TreeItem));
        assert_eq!(contexts.label(), Some("Contexts"));
        assert_eq!(contexts.selected(), Some(false));
        let resources = item(window, "primary-nav-resources");
        assert_eq!(resources.label(), Some("All resources"));
        assert_eq!(resources.selected(), Some(true));
    });

    // Tab until the Contexts item has focus, then activate it from the keyboard.
    for _ in 0..40 {
        if cx.update(|window, _| item(window, "primary-nav-contexts").focused()) == Some(true) {
            break;
        }
        cx.update(Window::focus_next);
        settle(cx);
    }
    assert_eq!(
        cx.update(|window, _| item(window, "primary-nav-contexts").focused()),
        Some(true),
        "the Contexts item is reachable with Tab"
    );
    desktop_ui::press(cx, "enter");
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);
}

/// Draws the window and clicks the centre of the gpui-component control whose element path ends
/// with `path_suffix` (sidebar items render as `[<id>, "sidebar-item"]`). The draw is a full refresh
/// because cached panes that reuse their last paint do not record their controls.
fn click_rendered(path_suffix: &[&'static str], cx: &mut gpui::VisualTestContext) {
    let suffix: Vec<gpui::ElementId> = path_suffix.iter().map(|id| (*id).into()).collect();
    cx.run_until_parked();
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&suffix))
            .unwrap_or_else(|| panic!("{path_suffix:?} is not rendered"))
            .bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle(cx);
}

/// Draws the window and clicks the centre of the element tagged `selector`. The draw is a full
/// refresh because cached panes that reuse their last paint do not record debug bounds.
fn click_debug_element(selector: &'static str, cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not rendered"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle(cx);
}

/// Wraps the full shell and records Setup actions in the capture phase, before the shell's own
/// handlers persist Setup preferences to the user's home directory.
struct SetupActionProbe {
    shell: Entity<KitlingDesktop>,
    seen: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
}

impl SetupActionProbe {
    fn new(shell: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            shell,
            seen: std::rc::Rc::default(),
        }
    }
}

impl gpui::Render for SetupActionProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let show = std::rc::Rc::clone(&self.seen);
        let skip = std::rc::Rc::clone(&self.seen);
        div()
            .size_full()
            .flex()
            .capture_action(move |_: &crate::actions::ShowSetup, _, cx| {
                show.borrow_mut().push("ShowSetup");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::SkipSetup, _, cx| {
                skip.borrow_mut().push("SkipSetup");
                cx.stop_propagation();
            })
            .child(self.shell.clone())
    }
}

#[gpui::test]
fn settings_general_run_setup_again_dispatches_show_setup(cx: &mut gpui::TestAppContext) {
    let (shell, probe, cx) = mount(cx, Route::Resources, 0, SetupActionProbe::new);
    shell.update_in(cx, |view, window, cx| {
        view.settings_route
            .update(cx, |route, cx| route.set_page(SettingsPage::General, cx));
        view.set_route(Route::Settings, window, cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        let focus = shell.focus_handle(cx);
        focus.focus(window, cx);
    });
    click_rendered(&["settings-run-setup-again"], cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(*probe.read(cx).seen.borrow(), vec!["ShowSetup"]);
    });
}

#[gpui::test]
fn setup_set_up_later_dispatches_skip_setup(cx: &mut gpui::TestAppContext) {
    let (shell, probe, cx) = mount(cx, Route::Resources, 0, SetupActionProbe::new);
    shell.update_in(cx, |view, window, cx| {
        // A first run: its first step, still waiting for the choices.
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.restart_steps(cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    click_debug_element("setup-skip", cx);
    cx.run_until_parked();
    cx.update(|_, cx| {
        assert_eq!(*probe.read(cx).seen.borrow(), vec!["SkipSetup"]);
    });
}

/// The Setup page, which showing Setup built.
fn shown_setup(view: &KitlingDesktop) -> &Entity<crate::routes::setup::setup_view::SetupView> {
    view.setup_view
        .as_ref()
        .unwrap_or_else(|| panic!("showing Setup builds its page"))
}

/// A window opened on the Library builds neither the Settings nor the Setup page; each is built
/// when its route first shows.
#[gpui::test]
fn settings_and_setup_pages_are_built_on_their_first_visit(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let built = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, _| {
            (view.settings_view.is_some(), view.setup_view.is_some())
        })
    };
    assert_eq!(built(cx), (false, false), "only the Library's views exist");
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Settings, window, cx);
    });
    assert_eq!(
        built(cx),
        (true, false),
        "visiting Settings builds only its page"
    );
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Setup, window, cx);
    });
    assert_eq!(built(cx), (true, true), "showing Setup builds its page");
}

/// The instruction page's editor reaches a Settings page built after the Resource editor.
#[gpui::test]
fn settings_built_after_the_resource_editor_still_gets_its_instruction_editor(
    cx: &mut gpui::TestAppContext,
) {
    let (view, cx) = shell_window(cx);
    let settings = view.update_in(cx, |view, window, cx| {
        view.resource_editor(window, cx);
        assert!(view.settings_view.is_none(), "Settings is not built yet");
        view.set_route(Route::Settings, window, cx);
        view.settings_view(window, cx)
    });
    settings.read_with(cx, |settings, _| {
        assert!(
            settings.has_instruction_editor(),
            "the late Settings page took the editor"
        );
    });
}

/// Arriving at the harnesses step puts focus on the first harness, so Space chooses it and Tab
/// walks the others; the step never leaves focus nowhere.
#[gpui::test]
fn the_tools_step_focuses_the_first_harness(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::supervisor::ApplicationSupervisor;
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        engine::harness_catalog::HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![engine::harness_catalog::DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: true,
                enabled: true,
                active: true,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    // Detection lands when the harnesses are first configured.
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        assert!(
            shown_setup(view).read(cx).first_tool_focused(window),
            "the harnesses step focuses its first harness"
        );
    });
}

/// A first run walks its steps: plain Return (and ⌘Return) or Continue moves on, leaving Tools
/// saves the choices and moves straight to Sources (skipping `PluginName`), and Back returns to
/// Tools.
#[gpui::test]
fn setup_steps_continue_and_leaving_tools_confirms_the_choices(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_app::supervisor::ApplicationSupervisor;
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        engine::harness_catalog::HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![engine::harness_catalog::DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: true,
                enabled: true,
                active: true,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.restart_steps(cx);
        });
        view.set_route(Route::Setup, window, cx);
        let focus = view.setup_route.focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);
    let step = |cx: &mut gpui::VisualTestContext| {
        shell.read_with(cx, |view, cx| view.setup_route.read(cx).step())
    };
    assert_eq!(step(cx), SetupStep::Tools);

    // Plain Return advances Tools (skipping PluginName) and confirms choices.
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(
        step(cx),
        SetupStep::Sources,
        "Sources follows Tools directly when a harness is detected"
    );
    // The address field has focus: plain Return submits the field rather than advancing Setup.
    cx.simulate_input("not an address");
    cx.simulate_keystrokes("enter");
    settle(cx);
    shell.read_with(cx, |view, cx| {
        assert!(
            shown_setup(view).read(cx).source_field_error(cx),
            "a non-address shows the field's error"
        );
    });
    assert_eq!(
        step(cx),
        SetupStep::Sources,
        "plain Return in the address field stays on Sources"
    );
    cx.simulate_keystrokes("cmd-a backspace");
    cx.simulate_input("github.com/acme/tools");
    cx.simulate_keystrokes("enter");
    settle(cx);
    shell.read_with(cx, |view, cx| {
        let names = shown_setup(view).read(cx).source_names(cx);
        assert_eq!(
            names.first().map(String::as_str),
            Some("acme/tools"),
            "the typed address is listed first"
        );
    });
    shell.read_with(cx, |view, cx| {
        assert!(!view.setup_route.read(cx).session().awaiting_choices());
    });

    click_rendered(&["setup-back"], cx);
    assert_eq!(step(cx), SetupStep::Tools);

    // ⌘Return still advances too.
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
    settle(cx);
    assert_eq!(step(cx), SetupStep::Sources);
}

/// While Setup's last step is still finding resources, its progress bar spans the step's
/// content, the same width as the heading row above it and the card that follows.
#[gpui::test]
fn the_ready_steps_progress_bar_spans_the_step(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.set_step(SetupStep::Ready, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let content = desktop_ui::rendered_node(window, "setup-step-content").bounds();
        let bar = desktop_ui::rendered_node(window, "setup-progress-bar").bounds();
        assert_eq!(
            (bar.left(), bar.right()),
            (content.left(), content.right()),
            "the bar spans the step's content"
        );
    });
}

/// Browsing Contexts never starts a new collection. Creating one opens the "New context" name
/// dialog on the app's `Root` layer, which test windows lack, so a navigation that creates a
/// collection panics here.
#[gpui::test]
fn show_contexts_browses_without_creating_a_collection(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    settle(cx);
    cx.update(|window, cx| {
        let focus = view.focus_handle(cx);
        focus.focus(window, cx);
    });
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    cx.simulate_keystrokes("cmd-3");
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);

    cx.simulate_keystrokes("cmd-1");
    settle(cx);
    cx.update(|window, cx| {
        window.dispatch_action(Box::new(crate::actions::ShowContexts), cx);
    });
    settle(cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);
}

#[gpui::test]
fn primary_sidebar_opens_prompts_and_contexts(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    click_rendered(&["primary-nav-prompts", "sidebar-item"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Prompts);
    click_rendered(&["primary-nav-contexts", "sidebar-item"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Contexts);
    click_rendered(&["primary-nav-resources", "sidebar-item"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Resources);
}

/// An open editor session holds Library keyboard navigation, and typing into the editor does
/// not notify the shell.
#[gpui::test]
fn typing_in_the_resource_editor_does_not_notify_the_shell(cx: &mut gpui::TestAppContext) {
    use crate::routes::resource_editor::state::EditorDraft;
    use domain::resource::ResourceKind;

    let (view, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::uncached);
    cx.update(|_, cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    settle(cx);
    let selected = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route
                .read(cx)
                .selected_id(cx)
                .map(ToString::to_string)
        })
    };
    let press_down = |cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.focus_library_collection(window, cx);
        });
        settle(cx);
        cx.simulate_keystrokes("down");
        settle(cx);
    };
    press_down(cx);
    assert_eq!(selected(cx).as_deref(), Some("resource-0"));

    let editor = view.update_in(cx, |view, window, cx| {
        view.resource_editor(window, cx).read(cx).state().clone()
    });
    let (notifications, _subscription) = notification_counter(&view, cx);
    cx.update(|window, cx| {
        editor.update(cx, |state, cx| {
            assert!(state.start_editor(
                ResourceAuthoringIntent::Create,
                &EditorDraft::empty(ResourceKind::Skill),
                window,
                cx,
            ));
        });
    });
    cx.run_until_parked();
    let before_typing = notifications.get();
    for name in ["D", "Dr", "Dra", "Draf", "Draft"] {
        cx.update(|window, cx| {
            editor.update(cx, |state, cx| {
                let draft = EditorDraft {
                    name: name.into(),
                    ..EditorDraft::empty(ResourceKind::Skill)
                };
                state.set_values(&draft, window, cx);
                state.input_changed(cx);
            });
        });
        cx.run_until_parked();
    }
    assert_eq!(notifications.get(), before_typing);

    press_down(cx);
    assert_eq!(
        selected(cx).as_deref(),
        Some("resource-0"),
        "an open editor session disables Library navigation"
    );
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
        assert_eq!(status.label(), Some("Couldn’t refresh"));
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

/// A detail pane over the shell's Resources route, outside the shell, so its events reach only
/// the test.
struct ResourceDetailHarness {
    desktop: Entity<KitlingDesktop>,
    /// Built over the route's inspector, which exists once a selection has opened it.
    detail:
        Option<Entity<crate::routes::resources::resource_route::detail_view::ResourceDetailView>>,
}

impl ResourceDetailHarness {
    const fn new(desktop: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            desktop,
            detail: None,
        }
    }

    /// The detail pane over the route's inspector; build it after a selection opened the
    /// inspector.
    fn detail(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<crate::routes::resources::resource_route::detail_view::ResourceDetailView> {
        if let Some(detail) = &self.detail {
            return detail.clone();
        }
        let inspector = inspector(self.desktop.read(cx), cx);
        let (route, library_route) = {
            let desktop = self.desktop.read(cx);
            (
                desktop.resource_route.clone(),
                desktop.library_route.clone(),
            )
        };
        let selection = route.read(cx).selection().clone();
        let version_history = route.read(cx).version_history().clone();
        let library = self.desktop.read(cx).library.clone();
        let detail = cx.new(|cx| {
            crate::routes::resources::resource_route::detail_view::ResourceDetailView::new(
                inspector,
                &route,
                &selection,
                &library_route,
                version_history,
                &library,
                cx,
            )
        });
        self.detail = Some(detail.clone());
        cx.notify();
        detail
    }
}

impl gpui::Render for ResourceDetailHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().children(self.detail.clone())
    }
}

/// A Resource detail whose native sources have the given statuses.
fn detail_with_sources(
    statuses: &[domain::resource::SourceStatus],
) -> engine::read_models::ResourceDetail {
    let mut detail = desktop_app::resource_test_support::test_resource_detail(
        "resource-1",
        "revision",
        "Read me",
    );
    let mut fields = (*detail.resource).clone();
    fields.sources = statuses
        .iter()
        .enumerate()
        .map(|(index, status)| domain::resource::NativeSourceRef {
            id: format!("source-{index}"),
            harness: domain::harness::HarnessId::ClaudeCode,
            scope: domain::resource::Scope::User,
            project_id: None,
            logical_path: format!("/native/{index}/SKILL.md"),
            real_path: format!("/native/{index}/SKILL.md"),
            format: domain::resource::RepresentationFormat::AgentSkill,
            adopted_digest: "bundle".into(),
            delivered_bundle_digest: None,
            status: *status,
            ownership: domain::resource::SourceOwnership::Uncommitted,
            approved_digest: None,
            observed_digest: None,
        })
        .collect();
    detail.resource = domain::resource::Resource::try_from_fields(fields)
        .unwrap_or_else(|error| panic!("test resource should be valid: {error}"));
    detail
}

#[gpui::test]
fn installed_nowhere_detail_offers_delete_from_library(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    use domain::resource::SourceStatus;
    use std::{cell::Cell, rc::Rc};
    let (view, harness, cx) = mount(cx, Route::Resources, 0, ResourceDetailHarness::new);
    let show = |statuses: &[SourceStatus], cx: &mut gpui::VisualTestContext| {
        let detail = detail_with_sources(statuses);
        view.update_in(cx, |view, window, cx| {
            select_resource(view, "resource-1", Some(true), cx);
            view.resource_route
                .update(cx, |route, cx| route.replace_detail(detail, window, cx));
        });
        settle(cx);
    };
    let delete_offered = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"delete-installed-nowhere-resource".into())
                .is_some()
        })
    };

    // The route builds the inspector the harness's pane shows when a selection first opens it.
    show(&[SourceStatus::Missing, SourceStatus::InSync], cx);
    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    let deletes = Rc::new(Cell::new(0_usize));
    cx.update(|_, cx| {
        let deletes = deletes.clone();
        cx.subscribe(&detail_view, move |_, event, _| {
            if *event == ResourceDetailEvent::Delete {
                deletes.set(deletes.get() + 1);
            }
        })
        .detach();
    });
    settle(cx);
    assert!(!delete_offered(cx), "a present copy remains");

    show(&[SourceStatus::Missing, SourceStatus::Missing], cx);
    let center = cx.update(|window, _| {
        let delete = desktop_ui::rendered_node(window, "delete-installed-nowhere-resource");
        assert_eq!(delete.role(), Some(gpui::Role::Button));
        assert_eq!(delete.label(), Some("Delete from Library"));
        delete.bounds().center()
    });
    cx.simulate_click(center, gpui::Modifiers::none());
    assert_eq!(
        deletes.get(),
        1,
        "Delete from Library uses the existing delete flow"
    );
}

/// Mounts the detail pane showing `detail` and draws it; returns the pane.
fn show_detail_pane(
    detail: engine::read_models::ResourceDetail,
    cx: &mut gpui::TestAppContext,
) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
    let (view, harness, cx) = mount(cx, Route::Resources, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    (view, cx)
}

/// Every enabled harness has every Resource, so a Resource installed as usual shows no harness
/// marks and no identity row under its title; usage lives in the list's activity bars.
#[gpui::test]
fn an_installed_resource_shows_no_harness_marks(cx: &mut gpui::TestAppContext) {
    let (_, cx) = show_detail_pane(
        detail_with_sources(&[domain::resource::SourceStatus::InSync]),
        cx,
    );
    cx.update(|window, _| {
        for id in [
            "resource-availability-claude-code",
            "resource-identity-row",
            "resource-fact-usage",
        ] {
            assert!(
                gpui_base::test_support::find(window, &[], &id.into()).is_none(),
                "{id} is not drawn"
            );
        }
        desktop_ui::rendered_node(window, "resource-description");
    });
}

/// A detail whose Claude Code user Target the plugin acme-tools provides, every adopted copy
/// gone, with Kitling's copy there in `copy` (none when `None`), removable on its own when
/// `removable`.
fn provided_detail(
    copy: Option<domain::installation::InstallationStatus>,
    removable: bool,
) -> engine::read_models::ResourceDetail {
    let mut detail = detail_with_sources(&[domain::resource::SourceStatus::Missing]);
    detail.targets = vec![domain::installation::HarnessTarget {
        id: desktop_app::test_id("target-cc"),
        harness: domain::harness::HarnessId::ClaudeCode,
        scope: domain::resource::Scope::User,
        label: "User".into(),
        root_path: "/installed".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }];
    detail.installation_receipts = copy
        .map(|status| domain::installation::InstallationReceipt {
            id: desktop_app::test_id("installation-cc"),
            resource_id: desktop_app::test_id("resource-1"),
            target_id: desktop_app::test_id("target-cc"),
            harness: domain::harness::HarnessId::ClaudeCode,
            scope: domain::resource::Scope::User,
            target_label: "User".into(),
            absolute_path: "/installed/.claude/skills/review".into(),
            artifact_root: "/installed/.claude/skills/review".into(),
            digest: "digest".into(),
            files: Vec::new(),
            installed_at: "2026-09-10T00:00:00.000Z".into(),
            status,
            shared_skill_harnesses: Vec::new(),
            linked_alias: None,
        })
        .into_iter()
        .collect();
    detail.plugin_provided = vec![engine::read_models::PluginProvidedTarget {
        target_id: "target-cc".into(),
        plugin: "acme-tools".into(),
        marketplace_repository: None,
    }];
    if removable {
        detail.removable_copies = vec!["target-cc".into()];
    }
    detail
}

fn is_rendered(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, _| gpui_base::test_support::find(window, &[], &id.into()).is_some())
}

/// A detail whose Claude Code user Target's `CLAUDE.md` holds content Kitling did not write
/// for this Instruction, when `taken`.
fn taken_file_detail(taken: bool) -> engine::read_models::ResourceDetail {
    let mut detail = provided_detail(None, false);
    detail.plugin_provided.clear();
    if taken {
        detail.taken_instruction_files = vec![engine::read_models::TakenInstructionFile {
            target_id: "target-cc".into(),
            file_name: "CLAUDE.md".into(),
        }];
    }
    detail
}

/// Swaps the detail an already mounted [`show_detail_pane`] shows, so one mount checks a line
/// both present and absent.
fn replace_shown_detail(
    view: &Entity<KitlingDesktop>,
    detail: engine::read_models::ResourceDetail,
    cx: &mut gpui::VisualTestContext,
) {
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    settle(cx);
}

fn has_line(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &(id, 0_usize).into()).is_some()
    })
}

/// A taken instruction file shows one line, "Claude Code already has a CLAUDE.md", with
/// Replace and Keep; a free one shows none.
#[gpui::test]
fn a_taken_instruction_file_shows_one_line_with_replace_and_keep(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(taken_file_detail(true), cx);
    cx.update(|window, _| {
        let node = |id: (&'static str, usize)| desktop_ui::rendered_node(window, id);
        let line = node(("resource-taken-file", 0));
        assert_eq!(line.role(), Some(gpui::Role::Group));
        assert_eq!(line.label(), Some("Claude Code already has a CLAUDE.md"));
        assert_eq!(
            node(("resource-taken-file-replace", 0)).label(),
            Some("Replace")
        );
        assert_eq!(node(("resource-taken-file-keep", 0)).label(), Some("Keep"));
    });

    replace_shown_detail(&view, taken_file_detail(false), cx);
    assert!(
        !has_line("resource-taken-file", cx),
        "a free instruction file shows no taken line"
    );
}

/// A Codex user Target that reads `AGENTS.override.md` instead shows one status line, "Codex is
/// using AGENTS.override.md instead"; none without the override.
#[gpui::test]
fn an_instruction_override_shows_one_status_line(cx: &mut gpui::TestAppContext) {
    let mut detail = taken_file_detail(false);
    detail.targets[0].harness = domain::harness::HarnessId::Codex;
    let mut overridden = detail.clone();
    overridden.instruction_overrides = vec![engine::read_models::InstructionOverride {
        target_id: "target-cc".into(),
        file_name: "AGENTS.override.md".into(),
    }];
    let (view, cx) = show_detail_pane(overridden, cx);
    cx.update(|window, _| {
        let line = desktop_ui::rendered_node(window, ("resource-instruction-override", 0_usize));
        assert_eq!(line.role(), Some(gpui::Role::Status));
        assert_eq!(
            line.label(),
            Some("Codex is using AGENTS.override.md instead")
        );
    });

    replace_shown_detail(&view, detail, cx);
    assert!(
        !has_line("resource-instruction-override", cx),
        "no override shows no line"
    );
}

/// Replace and Keep each send their own intent for the line they sit on.
#[gpui::test]
fn replace_and_keep_send_their_own_intent(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::TakenFileChoice;
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let (view, harness, cx) = mount(cx, Route::Resources, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(taken_file_detail(true), window, cx);
        });
    });
    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        |_, cx| {
            cx.subscribe(&detail_view, move |_, event: &ResourceDetailEvent, _| {
                events.borrow_mut().push(event.clone());
            })
            .detach();
        }
    });
    for id in ["resource-taken-file-replace", "resource-taken-file-keep"] {
        cx.run_until_parked();
        let bounds = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, (id, 0_usize)).bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle(cx);
    }
    assert_eq!(
        *events.borrow(),
        [
            ResourceDetailEvent::TakenFile(0, TakenFileChoice::Replace),
            ResourceDetailEvent::TakenFile(0, TakenFileChoice::Keep),
        ]
    );
}

/// The own copies banner's Use Kitling's version and Keep theirs each send their intent for
/// every copy it gathers, and announce which copies they act on.
#[gpui::test]
fn own_copies_banner_sends_its_bulk_intents(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::TakenFileChoice;
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let (view, harness, cx) = mount(cx, Route::Resources, 0, ResourceDetailHarness::new);
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(
                with_edited_copy(provided_detail(
                    Some(domain::installation::InstallationStatus::Modified),
                    false,
                )),
                window,
                cx,
            );
        });
    });
    let detail_view = harness.update_in(cx, ResourceDetailHarness::detail);
    settle(cx);
    let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    cx.update({
        let events = events.clone();
        |_, cx| {
            cx.subscribe(&detail_view, move |_, event: &ResourceDetailEvent, _| {
                events.borrow_mut().push(event.clone());
            })
            .detach();
        }
    });
    for (id, label) in [
        (
            "resource-own-copies-use",
            "Use Kitling's version in Claude Code",
        ),
        ("resource-own-copies-keep", "Keep theirs in Claude Code"),
    ] {
        cx.run_until_parked();
        let bounds = cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            let button = desktop_ui::rendered_node(window, id);
            assert_eq!(button.label(), Some(label));
            button.bounds()
        });
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        settle(cx);
    }
    assert_eq!(
        *events.borrow(),
        [
            ResourceDetailEvent::AllOwnCopies(TakenFileChoice::Replace),
            ResourceDetailEvent::AllOwnCopies(TakenFileChoice::Keep),
        ]
    );
}

/// A Target a plugin provides reads as installed there (S4b): the Source row names the harness's
/// plugin once, the reason is its own focusable ⓘ (announced once, not also in the line's
/// name), and nothing says "Not installed" while the plugin provides it.
#[gpui::test]
fn a_provided_target_reads_as_installed_with_its_reason_once(cx: &mut gpui::TestAppContext) {
    let (_, cx) = show_detail_pane(provided_detail(None, false), cx);
    cx.update(|window, _| {
        let line = desktop_ui::rendered_node(window, ("resource-plugin-provided", 0_usize));
        assert_eq!(line.role(), Some(gpui::Role::Group));
        assert_eq!(line.label(), Some("Claude Code plugin"));
        assert!(
            desktop_ui::rendered_node(window, "resource-source-fact-value")
                .bounds()
                .contains(&line.bounds().center()),
            "it sits in the Source row"
        );
        let reason =
            desktop_ui::rendered_node(window, ("resource-plugin-provided-reason", 0_usize));
        assert_eq!(
            reason.label(),
            Some("Loaded from its own plugin, acme-tools.")
        );
    });
    assert!(
        !is_rendered("resource-installed-in-none", cx),
        "a plugin provides it, so it is installed somewhere"
    );
    assert!(
        !is_rendered("resource-installed-nowhere-badge", cx),
        "no Not installed anywhere badge while a plugin provides it"
    );
    assert!(
        !cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &("resource-plugin-provided-remove", 0_usize).into(),
            )
            .is_some()
        }),
        "no copy of Kitling's, nothing to remove"
    );
}

/// Remove copy is a link beside the reason. Each step replaces it in place, never a toast:
/// busy while it runs, then "Copy removed" with focus on the line's reason, or why nothing was
/// removed with Try again.
#[gpui::test]
fn remove_copy_steps_replace_the_action_and_keep_focus(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{
        COPY_NOT_REMOVED, PluginCopyPhase, PluginCopyRemoval,
    };
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    let node = |id: (&'static str, usize), cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| desktop_ui::rendered_node(window, id))
    };
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some("Remove copy")
    );
    let removal = PluginCopyRemoval {
        resource_id: desktop_app::test_id("resource-1"),
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.set_plugin_copy_removal(Some(removal.clone()), cx);
        });
    });
    settle(cx);
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some("Removing"),
        "Remove copy has its own busy state"
    );

    let finish = |phase, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.resource_route.update(cx, |route, cx| {
                route.finish_plugin_copy_removal(removal.clone(), phase, window, cx);
            });
        });
        settle(cx);
    };
    finish(PluginCopyPhase::Failed(COPY_NOT_REMOVED), cx);
    let status = node(("resource-plugin-provided-status", 0_usize), cx);
    assert_eq!(status.role(), Some(gpui::Role::Status));
    assert_eq!(status.label(), Some("Couldn't remove copy"));
    assert_eq!(
        node(("resource-plugin-provided-remove", 0_usize), cx).label(),
        Some("Try again"),
        "one recovery, on the line"
    );
    assert_eq!(
        node(("resource-plugin-provided-reason", 0_usize), cx).focused(),
        Some(true),
        "focus lands on the line's reason"
    );

    finish(PluginCopyPhase::Removed, cx);
    assert_eq!(
        node(("resource-plugin-provided-status", 0_usize), cx).label(),
        Some("Copy removed")
    );
    assert!(!cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &("resource-plugin-provided-remove", 0_usize).into(),
        )
        .is_some()
    }));
    assert_eq!(
        node(("resource-plugin-provided-reason", 0_usize), cx).focused(),
        Some(true)
    );

    // The refreshed detail has no copy of Kitling's left: still installed, by the plugin.
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(provided_detail(None, false), window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        node(("resource-plugin-provided-status", 0_usize), cx).label(),
        Some("Copy removed")
    );
    assert!(!is_rendered("resource-installed-in-none", cx));
    assert!(!is_rendered("resource-installed-nowhere-badge", cx));
}

/// Remove copy finds its Target among the provided ones and, when no Library can take the
/// removal, says so on that line with its recovery instead of a toast.
#[gpui::test]
fn remove_copy_without_a_library_says_why_on_its_line(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_route::detail_view::ResourceDetailEvent;
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.handle_detail_event(ResourceDetailEvent::RemovePluginCopy(0), window, cx);
        });
    });
    settle(cx);
    assert!(
        !cx.has_pending_prompt(),
        "with no Library open, it does not ask about a removal it cannot do"
    );
    cx.update(|window, _| {
        let status =
            desktop_ui::rendered_node(window, ("resource-plugin-provided-status", 0_usize));
        assert_eq!(status.label(), Some("Couldn't remove copy"));
        assert_eq!(
            desktop_ui::rendered_node(window, ("resource-plugin-provided-remove", 0_usize)).label(),
            Some("Try again")
        );
    });
}

/// `detail` with the copy at `provided_detail`'s Target listed as the user's own, as the read
/// model lists a delivered copy edited in its harness.
fn with_edited_copy(
    mut detail: engine::read_models::ResourceDetail,
) -> engine::read_models::ResourceDetail {
    detail.taken_copies = vec![engine::read_models::TakenCopy {
        target_ids: vec!["target-cc".into()],
        path: "/installed/.claude/skills/review".into(),
        reason: engine::read_models::TakenCopyReason::OwnEdits,
    }];
    detail
}

/// An edited copy is named on its taken copy line, but a Missing copy at another Target is
/// not, so the strip still says it needs attention.
#[gpui::test]
fn an_edited_copy_does_not_hide_a_missing_copy_elsewhere(cx: &mut gpui::TestAppContext) {
    let mut detail = with_edited_copy(provided_detail(
        Some(domain::installation::InstallationStatus::Modified),
        false,
    ));
    let mut codex = detail.targets[0].clone();
    codex.id = desktop_app::test_id("target-codex");
    codex.harness = domain::harness::HarnessId::Codex;
    detail.targets.push(codex);
    let mut missing = detail.installation_receipts[0].clone();
    missing.id = desktop_app::test_id("installation-codex");
    missing.target_id = desktop_app::test_id("target-codex");
    missing.harness = domain::harness::HarnessId::Codex;
    missing.absolute_path = "/installed/.agents/skills/review".into();
    missing.artifact_root = "/installed/.agents/skills/review".into();
    missing.status = domain::installation::InstallationStatus::Missing;
    detail.installation_receipts.push(missing);
    let (_, cx) = show_detail_pane(detail, cx);
    assert!(
        is_rendered("resource-attention", cx),
        "the Missing Codex copy still needs attention"
    );
}

/// Opens the own copies banner's Details, where each copy's line offers its own choices.
fn open_own_copies(cx: &mut gpui::VisualTestContext) {
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        desktop_ui::rendered_node(window, "resource-own-copies-details").bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

/// An edited copy at a provided Target: its plugin line only says "Has its own edits", with no
/// action and no Remove copy. The own copies banner names Claude Code once and keeps the copy's
/// line behind Details, which offers Use Claude Code's version, Use Kitling's version, and Keep
/// theirs, in that order. Nothing on the page offers Review, and the strip neither repeats the
/// edit nor counts it.
#[gpui::test]
fn an_edited_provided_copy_offers_its_choices_and_never_review(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{KEEP_THEIRS, USE_KITLINGS_VERSION};
    let (_, cx) = show_detail_pane(
        with_edited_copy(provided_detail(
            Some(domain::installation::InstallationStatus::Modified),
            false,
        )),
        cx,
    );
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        assert_eq!(
            desktop_ui::rendered_node(window, "resource-own-copies").label(),
            Some("Claude Code already has its own copy")
        );
        assert!(
            gpui_base::test_support::find(window, &[], &("resource-taken-copy", 0_usize).into())
                .is_none(),
            "Details is closed"
        );
    });
    open_own_copies(cx);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let node = |id: &'static str| desktop_ui::rendered_node(window, (id, 0_usize));
        let status = node("resource-plugin-provided-status");
        assert_eq!(status.role(), Some(gpui::Role::Status));
        assert_eq!(status.label(), Some("Has its own edits"));
        assert!(
            gpui_base::test_support::find(
                window,
                &[],
                &("resource-plugin-provided-remove", 0_usize).into()
            )
            .is_none()
        );
        assert_eq!(
            node("resource-taken-copy").label(),
            Some("Claude Code has its own copy")
        );
        let choices = [
            "resource-taken-copy-use-copy",
            "resource-taken-copy-use",
            "resource-taken-copy-keep",
        ]
        .map(node);
        assert_eq!(
            choices.each_ref().map(|choice| choice.label()),
            [
                Some("Use Claude Code's version"),
                Some(USE_KITLINGS_VERSION),
                Some(KEEP_THEIRS),
            ]
        );
        assert!(
            choices
                .windows(2)
                .all(|pair| pair[0].bounds().origin.x < pair[1].bounds().origin.x),
            "Use Claude Code's version · Use Kitling's version · Keep theirs"
        );
        assert!(
            choices
                .iter()
                .all(|choice| choice.role() == Some(gpui::Role::Button)),
            "each choice is a button, not a link"
        );
        assert!(
            gpui_base::test_support::snapshots(window)
                .iter()
                .all(|node| node.label() != Some("Review")),
            "nothing offers Review for a copy"
        );
    });
    assert!(
        !is_rendered("resource-delivery-exception", cx),
        "said once, on the copy's own lines"
    );
    assert!(
        !is_rendered("resource-attention", cx),
        "nor counted as needing attention"
    );
}

/// Use Cursor's version submits the copy's version for the copy its line names: the Library,
/// whose own read lists no such copy, refuses it, and the window says so as that choice.
#[gpui::test]
fn use_cursors_version_submits_the_copys_version(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let resource_id = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let collection = view.read_with(cx, crate::test_harness::collection_pane);
    collection.update(cx, |_, cx| {
        cx.emit(
            crate::routes::library::library_collection_view::ResourceCollectionEvent::Select {
                resource_id: resource_id.clone(),
            },
        );
    });
    settle_library(cx);
    let mut detail = view
        .read_with(cx, |view, cx| {
            view.resource_route.read(cx).selected_detail().cloned()
        })
        .unwrap_or_else(|| panic!("the Skill's detail is read"));
    detail.targets = vec![domain::installation::HarnessTarget {
        id: desktop_app::test_id("target-cursor"),
        harness: domain::harness::HarnessId::Cursor,
        scope: domain::resource::Scope::User,
        label: "User".into(),
        root_path: "/installed".into(),
        install_roots: domain::installation::ResourceInstallRoots::default(),
        project_id: None,
        available: true,
    }];
    detail.installation_receipts = vec![domain::installation::InstallationReceipt {
        id: desktop_app::test_id("installation-cursor"),
        resource_id: resource_id.clone(),
        target_id: desktop_app::test_id("target-cursor"),
        harness: domain::harness::HarnessId::Cursor,
        scope: domain::resource::Scope::User,
        target_label: "User".into(),
        absolute_path: "/installed/.cursor/skills/review".into(),
        artifact_root: "/installed/.cursor/skills/review".into(),
        digest: "digest".into(),
        files: Vec::new(),
        installed_at: "2026-09-10T00:00:00.000Z".into(),
        status: domain::installation::InstallationStatus::Modified,
        shared_skill_harnesses: Vec::new(),
        linked_alias: None,
    }];
    detail.taken_copies = vec![engine::read_models::TakenCopy {
        target_ids: vec!["target-cursor".into()],
        path: "/installed/.cursor/skills/review".into(),
        reason: engine::read_models::TakenCopyReason::OwnEdits,
    }];
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.replace_detail(detail, window, cx));
    });
    cx.run_until_parked();
    open_own_copies(cx);
    let bounds = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let use_copy = desktop_ui::rendered_node(window, ("resource-taken-copy-use-copy", 0_usize));
        assert_eq!(use_copy.label(), Some("Use Cursor's version"));
        use_copy.bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle_library(cx);
    let alerts = cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.role() == Some(gpui::Role::Alert))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        alerts,
        ["Couldn’t use their version: the copy is no longer the user's own."]
    );
}

/// The file list moved from the facts strip into More actions → Show files.
#[gpui::test]
fn show_files_lists_the_locations(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(
        detail_with_sources(&[domain::resource::SourceStatus::InSync]),
        cx,
    );
    let has_locations = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"resource-locations".into()).is_some()
        })
    };
    assert!(!has_locations(cx));
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"resource-locations-toggle".into())
                .is_none(),
            "the strip has no locations disclosure"
        );
    });
    view.update(cx, |view, cx| {
        inspector(view, cx).update(cx, |inspector, cx| {
            inspector.set_locations_expanded(true, cx);
        });
    });
    settle(cx);
    assert!(has_locations(cx));
}

/// The inspector says nothing about a Harness's copy: an edit made there is the user's.
#[gpui::test]
fn a_harness_copy_shows_no_exception_line(cx: &mut gpui::TestAppContext) {
    use domain::resource::SourceStatus;
    let (_, cx) = show_detail_pane(detail_with_sources(&[SourceStatus::InSync]), cx);
    assert!(cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &"resource-delivery-exception".into()).is_none()
    }));
}

/// The header's Edit button shows the source; while editing the header offers Cancel and Save
/// in its place, and Cancel, with nothing changed, returns to Preview.
#[gpui::test]
fn the_header_edit_button_becomes_cancel_and_save_while_editing(cx: &mut gpui::TestAppContext) {
    let (view, cx) = show_detail_pane(detail_with_sources(&[]), cx);
    let toggle = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| desktop_ui::rendered_node(window, "resource-edit-toggle"))
    };
    let source_mode = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| inspector(view, cx).read(cx).editing())
    };
    let edit = toggle(cx);
    assert_eq!(edit.role(), Some(gpui::Role::Button));
    assert_eq!(edit.label(), Some("Edit"));
    assert!(!source_mode(cx));
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &"resource-content-mode-selector".into()
        )
        .is_none()),
        "no Preview and Edit tabs"
    );

    cx.simulate_click(edit.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert!(source_mode(cx));
    let (cancel, save) = cx.update(|window, _| {
        (
            desktop_ui::rendered_node(window, "cancel-resource-edit"),
            desktop_ui::rendered_node(window, "save-resource-edit"),
        )
    });
    assert_eq!(cancel.label(), Some("Cancel"));
    assert_eq!(save.label(), Some("Save"));
    assert_eq!(
        save.disabled(),
        Some(true),
        "nothing changed, nothing to save"
    );
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &"resource-edit-toggle".into()
        )
        .is_none()),
        "no Done"
    );

    // This pane is not the route's own, so Cancel's report is applied here as the route does;
    // the Library tests click it end to end.
    view.update_in(cx, |view, window, cx| {
        view.resource_route
            .update(cx, |route, cx| route.discard_and_finish_editing(window, cx));
    });
    settle(cx);
    assert!(!source_mode(cx));
    assert_eq!(toggle(cx).label(), Some("Edit"));
}

#[gpui::test]
fn resources_whose_every_copy_is_gone_show_a_not_installed_badge(cx: &mut gpui::TestAppContext) {
    for collection_view in COLLECTION_VIEWS {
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
            assert_eq!(badge.label(), Some("Not installed anywhere"));
        });
    }
}

/// Setup renders register no next-frame callback, which would force an extra frame and platform
/// wake per render; its milestones are recorded when Setup completes, not when it renders.
#[gpui::test]
fn setup_renders_schedule_no_next_frame_callbacks(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Setup, cx);
    cx.update(Window::simulate_next_frame);

    let setup_route = view.read_with(cx, |view, _| view.setup_route.clone());
    for _ in 0..3 {
        setup_route.update(cx, |_, cx| cx.notify());
        settle(cx);
        assert_eq!(cx.update(Window::simulate_next_frame), 0);
    }
}

/// Whether the shell's mutation progress bar is in the last drawn frame.
fn mutation_progress_shown(cx: &mut gpui::VisualTestContext) -> bool {
    cx.debug_bounds("mutation-progress").is_some()
}

/// A mutation's busy flag shows and hides the progress bar the frame hosts beside the shell, and
/// Setup, which has no progress bar, hides it.
#[gpui::test]
fn mutation_progress_bar_tracks_busy_and_hides_on_setup(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Resources, cx);
    assert!(!mutation_progress_shown(cx));
    // The same path every mutation (import, delete, project add) takes.
    let mutation = begin_mutation(&view, cx);
    settle(cx);
    assert!(mutation_progress_shown(cx), "a mutation shows the bar");
    finish_mutation(&view, mutation, cx);
    settle(cx);
    assert!(!mutation_progress_shown(cx), "its end hides the bar");
    let _mutation = begin_mutation(&view, cx);
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    assert!(!mutation_progress_shown(cx), "Setup shows no progress bar");
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Resources, window, cx);
    });
    settle(cx);
    assert!(mutation_progress_shown(cx), "leaving Setup shows it again");
}

/// The updater notifies the Settings route on every download progress step; the shell does not
/// observe Settings, so those notifications never notify it. A page change shows in the Settings
/// view without the shell.
#[gpui::test]
fn updater_notifications_do_not_notify_the_shell(cx: &mut gpui::TestAppContext) {
    for route in [Route::Resources, Route::Settings] {
        let (view, cx) = frame_harness(route, cx);
        let updater = view.read_with(cx, |view, cx| view.settings_route.read(cx).updater());
        let (notifications, _subscription) = notification_counter(&view, cx);
        for _ in 0..3 {
            updater.update(cx, |_, cx| cx.notify());
            settle(cx);
        }
        view.update(cx, |view, cx| {
            view.settings_route
                .update(cx, |route, cx| route.set_page(SettingsPage::About, cx));
        });
        settle(cx);
        assert_eq!(
            notifications.get(),
            0,
            "{route:?}: shell notifications for updater and page changes"
        );
        if route == Route::Settings {
            assert_eq!(sidebar_item_selected("settings-nav-about", cx), Some(true));
        }
    }
}

/// Wraps the full shell and records chrome actions in the capture phase: the global search
/// palette and the create flow need the app's `Root` layer, which test windows lack, and choosing
/// a Library opens a native folder picker.
struct ChromeActionProbe {
    shell: Entity<KitlingDesktop>,
    seen: std::rc::Rc<std::cell::RefCell<Vec<&'static str>>>,
}

impl ChromeActionProbe {
    fn new(shell: Entity<KitlingDesktop>, _: &mut Context<Self>) -> Self {
        Self {
            shell,
            seen: std::rc::Rc::default(),
        }
    }
}

impl gpui::Render for ChromeActionProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let search = std::rc::Rc::clone(&self.seen);
        let create = std::rc::Rc::clone(&self.seen);
        let start_over = std::rc::Rc::clone(&self.seen);
        let retry = std::rc::Rc::clone(&self.seen);
        div()
            .size_full()
            .flex()
            .capture_action(move |_: &crate::actions::OpenGlobalSearch, _, cx| {
                search.borrow_mut().push("OpenGlobalSearch");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::NewResource, _, cx| {
                create.borrow_mut().push("NewResource");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::StartNewLibrary, _, cx| {
                start_over.borrow_mut().push("StartNewLibrary");
                cx.stop_propagation();
            })
            .capture_action(move |_: &crate::actions::RefreshStatus, _, cx| {
                retry.borrow_mut().push("RefreshStatus");
                cx.stop_propagation();
            })
            .child(self.shell.clone())
    }
}

/// Each titlebar control reaches the shell with nothing focused: the buttons dispatch the
/// shell's actions on its root focus handle, as their shortcuts reach its handlers.
#[gpui::test]
fn titlebar_controls_reach_the_shell(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, probe, cx) = mount(cx, Route::Resources, 0, ChromeActionProbe::new);
    settle(cx);
    cx.update(Window::blur);
    let collapsed = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.shell_state().read(cx).sidebar_collapsed()
        })
    };

    // Losing focus returns it to the route, so the click is measured against that.
    let before = cx.update(|window, cx| window.focused(cx));
    click_rendered(&["toggle-primary-sidebar"], cx);
    assert!(collapsed(cx));
    assert_eq!(
        cx.update(|window, cx| window.focused(cx)),
        before,
        "the click reached the shell without moving focus"
    );
    cx.update(|window, _| {
        let toggle = rendered_node(window, "toggle-primary-sidebar");
        assert_eq!(toggle.role(), Some(gpui::Role::Button));
        assert_eq!(toggle.label(), Some("Expand sidebar"));
    });
    click_rendered(&["toggle-primary-sidebar"], cx);
    assert!(!collapsed(cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "toggle-primary-sidebar").label(),
            Some("Collapse sidebar")
        );
    });

    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    settle(cx);
    click_rendered(&["navigate-back"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Resources);
    click_rendered(&["navigate-forward"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Prompts);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "titlebar-create-resource").label(),
            Some("New prompt")
        );
    });

    click_rendered(&["titlebar-search"], cx);
    click_rendered(&["titlebar-create-resource"], cx);
    cx.update(|_, cx| {
        assert_eq!(
            *probe.read(cx).seen.borrow(),
            vec!["OpenGlobalSearch", "NewResource"]
        );
    });
}

/// Every titlebar control sits in one row beside the traffic lights, in reading order: over the
/// sidebar while it shows, at the start of the content titlebar once it is hidden.
#[gpui::test]
fn titlebar_groups_every_control_beside_the_traffic_lights(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, _, cx) = mount(cx, Route::Resources, 0, ChromeActionProbe::new);
    settle(cx);
    let sidebar_width = desktop_ui::tokens::SIDEBAR_MEASUREMENTS.width(false);
    let row = |window: &Window| {
        [
            "toggle-primary-sidebar",
            "navigate-back",
            "navigate-forward",
            "titlebar-create-resource",
            "titlebar-search",
        ]
        .map(|id| rendered_node(window, id).bounds())
    };
    let assert_in_order = |bounds: &[gpui::Bounds<gpui::Pixels>; 5]| {
        for pair in bounds.windows(2) {
            assert!(pair[0].right() <= pair[1].left(), "{bounds:?}");
        }
    };

    cx.update(|window, _| {
        let bounds = row(window);
        assert_in_order(&bounds);
        assert!(
            bounds[4].right() < sidebar_width,
            "the row fits over the sidebar: {bounds:?}"
        );
    });

    view.update(cx, |view, cx| {
        view.shell_state().update(cx, ShellState::toggle_sidebar);
    });
    settle(cx);
    cx.update(|window, _| {
        let bounds = row(window);
        assert_in_order(&bounds);
        assert!(
            bounds[4].right() < sidebar_width,
            "the row stays where it was"
        );
    });
}

/// Start a new Library, once confirmed, moves the Library that couldn't open aside with every
/// file in it, and opens an empty one in the same folder on Setup.
#[gpui::test]
fn start_a_new_library_sets_the_old_one_aside_and_opens_setup(cx: &mut gpui::TestAppContext) {
    use crate::features::library_unavailable::UnavailableScreen;
    use crate::test_harness::{open_library_at, settle_library};
    let parent = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"));
    let root = parent.path().join("Library");
    std::fs::create_dir_all(&root).unwrap_or_else(|error| panic!("Library folder: {error}"));
    std::fs::write(root.join("workspace.db"), "not a database")
        .unwrap_or_else(|error| panic!("damaged database: {error}"));
    let (view, cx) = open_library_at(cx, &root, |_| {});
    let screen = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| view.library.read(cx).unavailable_screen())
    };
    assert_eq!(screen(cx), Some(UnavailableScreen::CouldNotOpen));

    view.update_in(cx, |view, window, cx| {
        view.start_new_library(&crate::actions::StartNewLibrary, window, cx);
    });
    settle_library(cx);
    assert!(
        std::fs::read(root.join("workspace.db")).is_ok_and(|bytes| bytes == b"not a database"),
        "nothing moves before the person confirms"
    );
    cx.simulate_prompt_answer("Start a new Library");
    settle_library(cx);

    let date = chrono::Local::now().format("%Y-%m-%d");
    let aside = parent
        .path()
        .join(format!("Library (couldn't open {date})"));
    assert_eq!(
        std::fs::read_to_string(aside.join("workspace.db"))
            .ok()
            .as_deref(),
        Some("not a database"),
        "the old Library keeps its files beside the new one"
    );
    assert_eq!(screen(cx), None, "the new Library opened");
    assert!(view.read_with(cx, |view, cx| {
        view.library.read(cx).request_handle().is_some()
    }));
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Setup);
}

/// A Library that can't be opened replaces the sidebar and every page but Settings with its
/// screen, whose Try again and Start a new Library reach the shell with nothing focused.
#[gpui::test]
fn a_library_that_cannot_open_replaces_every_page_but_settings(cx: &mut gpui::TestAppContext) {
    use desktop_ui::rendered_node;
    let (view, probe, cx) = mount(cx, Route::Resources, 0, ChromeActionProbe::new);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.switch_library("/nonexistent/Kitling/Library".into(), window, cx);
            let open = library.session_mut().open_mut();
            open.begin_registration();
            open.registration_failed(runtime::errors::SupervisorError::LibraryUnavailable(
                "database disk image is malformed".into(),
            ));
            cx.notify();
        });
    });
    settle(cx);
    let sidebar_item = [
        gpui::ElementId::from("primary-nav-contexts"),
        gpui::ElementId::from("sidebar-item"),
    ];
    let drawn = |cx: &mut gpui::VisualTestContext, id: &'static str| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::find(window, &[], &id.into()).is_some()
        })
    };
    for route in [Route::Resources, Route::Prompts, Route::Setup] {
        view.update_in(cx, |view, window, cx| view.set_route(route, window, cx));
        settle(cx);
        assert!(drawn(cx, "library-unavailable-heading"), "{route:?}");
        cx.update(|window, _| {
            assert_eq!(
                rendered_node(window, "library-unavailable-heading").label(),
                Some("Kitling couldn’t open your Library"),
                "{route:?}"
            );
            assert!(
                !gpui_base::test_support::snapshots(window)
                    .into_iter()
                    .any(|node| node.path().ends_with(&sidebar_item)),
                "{route:?} still shows the sidebar"
            );
        });
    }
    cx.update(Window::blur);
    click_rendered(&["retry-library-open"], cx);
    click_rendered(&["start-new-library"], cx);
    cx.update(|_, cx| {
        assert_eq!(
            *probe.read(cx).seen.borrow(),
            vec!["RefreshStatus", "StartNewLibrary"]
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.set_route(Route::Settings, window, cx);
    });
    settle(cx);
    assert!(
        !drawn(cx, "library-unavailable-heading"),
        "Settings shows over the screen"
    );
}

/// The sidebar's choices that coordinate several routes reach the shell as events.
#[gpui::test]
fn primary_sidebar_events_reach_the_shell(cx: &mut gpui::TestAppContext) {
    use desktop_app::workspace_selection::WorkspaceSelection;
    let (view, cx) = shell_window(cx);
    settle(cx);
    let sidebar = view.read_with(cx, |view, _| view.primary_sidebar.clone());
    let emit = |event: PrimarySidebarEvent, cx: &mut gpui::VisualTestContext| {
        sidebar.update(cx, |_, cx| cx.emit(event));
        settle(cx);
    };

    let project = "project-1".to_owned();
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    emit(PrimarySidebarEvent::ShowProject(project.clone()), cx);
    let shown = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            (
                view.route(cx),
                view.library_route
                    .read(cx)
                    .model()
                    .workspace_selection
                    .clone(),
            )
        })
    };
    assert_eq!(
        shown(cx),
        (Route::Resources, WorkspaceSelection::Project(project)),
        "a Project's item opens its page"
    );
    // A Project is a page, not a mode: leaving it shows the whole Library everywhere else.
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
    });
    assert_eq!(
        shown(cx),
        (Route::Prompts, WorkspaceSelection::GlobalVault),
        "another destination kept the Project's scope"
    );
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    settle(cx);
    assert_eq!(
        shown(cx).1,
        WorkspaceSelection::Project("project-1".into()),
        "Back returns to the Project's page"
    );

    emit(PrimarySidebarEvent::OpenAccount, cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.route(cx), Route::Settings);
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::Account);
    });
}

/// The Settings sidebar is a cached child of the Settings view: it marks the current page, and
/// choosing a page or Back reaches the shell.
#[gpui::test]
fn settings_sidebar_shows_the_page_and_navigates(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
    });
    settle(cx);
    let item_path = |id: &'static str| {
        [
            gpui::ElementId::from(id),
            gpui::ElementId::from("sidebar-item"),
        ]
    };
    let item = |window: &Window, id: &'static str| {
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.path().ends_with(&item_path(id)))
            .unwrap_or_else(|| panic!("{id} is not rendered"))
    };
    cx.update(|window, _| {
        assert_eq!(item(window, "settings-nav-general").selected(), Some(true));
        assert_eq!(item(window, "settings-nav-about").selected(), Some(false));
        assert_eq!(
            item(window, "leave-settings").label(),
            Some("Back to Library from Settings")
        );
    });

    click_rendered(&["settings-nav-about", "sidebar-item"], cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.settings_route.read(cx).page(), SettingsPage::About);
    });
    cx.update(|window, _| {
        assert_eq!(item(window, "settings-nav-about").selected(), Some(true));
        assert_eq!(item(window, "settings-nav-general").selected(), Some(false));
    });

    click_rendered(&["leave-settings", "sidebar-item"], cx);
    assert_eq!(view.read_with(cx, KitlingDesktop::route), Route::Resources);
}

/// The General Settings page reads the Library session directly: a watch failure shows as a
/// status line under the Library row and offers a retry.
#[gpui::test]
fn settings_general_page_shows_the_library_watch_status(cx: &mut gpui::TestAppContext) {
    use desktop_app::library_session::{LibraryWatchStatus, LibraryWatchStatusError};
    use desktop_ui::rendered_node;
    let (view, cx) = shell_window(cx);
    view.update_in(cx, |view, window, cx| {
        view.show_settings(&ShowSettings, window, cx);
    });
    settle(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    library.update(cx, |library, cx| {
        library.set_status(
            LibraryWatchStatus::Error(LibraryWatchStatusError::RegistrationFailed),
            cx,
        );
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "library-status").label(),
            Some("Couldn’t refresh right now. Your existing Library is still available.")
        );
        assert_eq!(
            rendered_node(window, "settings-retry-refresh").role(),
            Some(gpui::Role::Button)
        );
    });
}

/// A Settings page taller than the window scrolls, and its column is centred in the area beside
/// the Settings navigation.
#[gpui::test]
fn settings_page_scrolls_and_centres_its_column(cx: &mut gpui::TestAppContext) {
    let (_, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(600.)));
    settle(cx);
    let library_bounds = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, "settings-section-Library").bounds()
        })
    };
    let before = library_bounds(cx);
    let sidebar_width = desktop_ui::tokens::SIDEBAR_MEASUREMENTS.width(false);
    let content_centre = (sidebar_width + px(1440.)) / 2.;
    assert!(
        (before.center().x - content_centre).abs() <= px(1.),
        "the column is centred: {:?} vs {content_centre:?}",
        before.center().x
    );

    // The scroll region handles the wheel only while the pointer is over it.
    cx.simulate_mouse_move(before.center(), None, gpui::Modifiers::default());
    settle(cx);
    cx.simulate_event(gpui::ScrollEvent {
        position: before.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-300.))),
        ..Default::default()
    });
    settle(cx);
    let after = library_bounds(cx);
    assert!(
        after.top() < before.top(),
        "the page scrolls: {:?} then {:?}",
        before.top(),
        after.top()
    );
}

/// Every row's controls stay inside their group on Settings > General, so no button overflows
/// the panel at the default window width.
#[gpui::test]
fn settings_agents_controls_stay_inside_their_groups(cx: &mut gpui::TestAppContext) {
    let (shell, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    shell.update(cx, |view, cx| {
        view.settings_route
            .update(cx, |route, cx| route.set_page(SettingsPage::Agents, cx));
    });
    settle(cx);
    cx.update(|window, _| {
        let group =
            desktop_ui::rendered_node(window, "settings-section-Connect AI harnesses").bounds();
        // Check again always shows; the snippet's copy button only when this build can
        // connect harnesses (a build without the command-line tool hides the command).
        let check_again = desktop_ui::rendered_node(window, "mcp-check-again");
        let copy = gpui_base::test_support::find(window, &[], &"mcp-snippet-copy".into());
        for (button, node) in [
            ("mcp-check-again", Some(check_again)),
            ("mcp-snippet-copy", copy),
        ]
        .into_iter()
        .filter_map(|(button, node)| node.map(|node| (button, node)))
        {
            let bounds = node.bounds();
            assert!(
                bounds.right() <= group.right(),
                "{button} ends at {:?}, past the group's edge at {:?}",
                bounds.right(),
                group.right()
            );
        }
    });
}

/// The eval budget's token and dollar fields stay inside the "Eval budget" group at the default
/// window width, beside each row's description.
#[gpui::test]
fn eval_budget_fields_stay_inside_their_group(cx: &mut gpui::TestAppContext) {
    let (shell, _, cx) = mount(cx, Route::Settings, 0, ShellFrame::cached);
    cx.simulate_resize(gpui::size(px(1440.), px(900.)));
    shell.update(cx, |view, cx| {
        view.settings_route.update(cx, |route, cx| {
            let evals = route.preferences().agent_evals;
            route.set_agent_evals(
                runtime::preferences::AgentEvalSettings {
                    evals: runtime::preferences::AgentEvalPolicy::On,
                    ..evals
                },
                cx,
            );
            route.set_page(SettingsPage::Agents, cx);
        });
    });
    settle(cx);
    cx.update(|window, _| {
        let group = desktop_ui::rendered_node(window, "settings-section-Eval budget").bounds();
        for row in [
            "agent-eval-budget-run-fields",
            "agent-eval-budget-day-fields",
        ] {
            let fields = desktop_ui::rendered_node(window, row).bounds();
            assert!(
                fields.right() <= group.right(),
                "{row} ends at {:?}, past the group's edge at {:?}",
                fields.right(),
                group.right()
            );
        }
    });
}

/// Selects `resource-1`, loads its detail into the inspector, shows its source, and focuses the
/// source input.
fn open_inspector_source(view: &Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext) {
    view.update_in(cx, |view, window, cx| {
        select_resource(view, "resource-1", Some(true), cx);
        view.resource_route.update(cx, |route, cx| {
            route.replace_detail(
                desktop_app::resource_test_support::test_resource_detail(
                    "resource-1",
                    "revision:one",
                    "# Base",
                ),
                window,
                cx,
            );
            route
                .inspector_view()
                .cloned()
                .unwrap_or_else(|| panic!("a loaded detail builds the inspector"))
                .update(cx, |inspector, cx| inspector.start_editing(window, cx));
        });
    });
    settle(cx);
    view.update_in(cx, |view, window, cx| {
        let focus = inspector(view, cx)
            .read(cx)
            .content()
            .read(cx)
            .focus_handle(cx);
        focus.focus(window, cx);
    });
    settle(cx);
}

/// With the inspector inside the shell, GPUI re-renders the shell as the ancestor of the typed
/// input, but typing edits only the Resources route's session: the shell is not notified.
#[gpui::test]
fn inspector_typing_inside_the_shell_does_not_notify_it(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Resources, cx);
    open_inspector_source(&view, cx);
    // The first keystroke switches the window to keyboard input modality, which GPUI answers
    // with one whole-window refresh, so it is typed before measuring.
    cx.simulate_input("a");
    settle(cx);
    let (notifications, _subscription) = notification_counter(&view, cx);
    for text in ["b", "c", "d"] {
        cx.simulate_input(text);
        settle(cx);
    }
    view.read_with(cx, |view, cx| {
        let content = inspector(view, cx).read(cx).content().read(cx).value();
        assert_eq!(
            content.as_ref(),
            "abcd# Base",
            "the keystrokes reach the inspector"
        );
        assert_eq!(
            view.resource_route
                .read(cx)
                .edit_session()
                .map(desktop_app::resource_edit_session::ResourceEditSession::status),
            Some(desktop_app::resource_edit_session::ResourceEditStatus::Dirty),
            "the Resources route's edit session takes the edit"
        );
    });
    assert_eq!(
        notifications.get(),
        0,
        "shell notifications for three keystrokes"
    );
}

/// What a route or surface needs is built when it is first shown or opened, not before first
/// paint: a window that opens on Resources builds neither the Prompts and Contexts views, the
/// Resource editor, the inspector, nor the search palette, so the Library search is its only
/// text input. Each is built on the first visit or opening.
#[gpui::test]
fn routes_and_surfaces_are_built_on_first_use(cx: &mut gpui::TestAppContext) {
    let (view, cx) = frame_harness(Route::Resources, cx);
    let built = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            [
                view.prompt_view.is_some(),
                view.context_view.is_some(),
                view.resource_editor.is_some(),
                view.resource_route.read(cx).inspector_view().is_some(),
                view.global_search_route.read(cx).palette_built(),
            ]
        })
    };
    assert_eq!(
        built(cx),
        [false; 5],
        "the first paint of Resources builds only what Resources shows"
    );

    view.update(cx, |view, cx| {
        select_resource(view, "resource-0", Some(true), cx);
    });
    settle(cx);
    assert_eq!(
        built(cx),
        [false, false, false, true, false],
        "opening a selection's details builds the inspector"
    );

    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&ShowPrompts, window, cx);
        view.show_contexts(&crate::actions::ShowContexts, window, cx);
    });
    settle(cx);
    assert_eq!(
        built(cx),
        [true, true, false, true, false],
        "visiting Prompts and Contexts builds their views"
    );
}

/// Switching Library leaves a marketplace Open marketplace scoped Discover to, and a
/// marketplace read started for the old Library lands on nothing.
#[gpui::test]
fn switching_library_leaves_the_marketplace_and_drops_its_read(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_some()));
    let started = library.read_with(cx, |library, _| library.session().begin_operation());
    assert!(library.read_with(cx, |library, _| library.session().same_library(started)));
    let scratch = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    library.update_in(cx, |library, window, cx| {
        library.switch_library(scratch.path().to_path_buf(), window, cx);
    });
    assert!(
        picks.read_with(cx, |picks, _| picks.marketplace().is_none()),
        "the old Library's marketplace scope is gone"
    );
    assert!(
        !library.read_with(cx, |library, _| library.session().same_library(started)),
        "a read for the old Library is dropped"
    );
}

/// `provided_detail` with a second provided Target, Codex for the user, holding a removable
/// copy of Kitling's too.
fn two_provided_detail() -> engine::read_models::ResourceDetail {
    let mut detail = provided_detail(Some(domain::installation::InstallationStatus::InSync), true);
    let mut codex = detail.targets[0].clone();
    codex.id = desktop_app::test_id("target-codex");
    codex.harness = domain::harness::HarnessId::Codex;
    detail.targets.push(codex);
    let mut receipt = detail.installation_receipts[0].clone();
    receipt.id = desktop_app::test_id("installation-codex");
    receipt.target_id = desktop_app::test_id("target-codex");
    receipt.harness = domain::harness::HarnessId::Codex;
    receipt.absolute_path = "/installed/.agents/skills/review".into();
    receipt.artifact_root = "/installed/.agents/skills/review".into();
    detail.installation_receipts.push(receipt);
    detail
        .plugin_provided
        .push(engine::read_models::PluginProvidedTarget {
            target_id: "target-codex".into(),
            plugin: "acme-tools".into(),
            marketplace_repository: None,
        });
    detail.removable_copies.push("target-codex".into());
    detail
}

/// A Remove copy refused while another runs on the same Resource never started: it leaves the
/// running one on "Removing" and Delete held.
#[gpui::test]
fn a_refused_remove_copy_keeps_the_running_one_and_delete_held(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::resource_presenters::{PluginCopyPhase, PluginCopyRemoval};
    let (view, cx) = show_detail_pane(two_provided_detail(), cx);
    let resource_id = desktop_app::test_id::<domain::identifiers::ResourceId>("resource-1");
    let pending = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .library_route()
                .read(cx)
                .resource_mutation_pending(&resource_id)
        })
    };
    let removing = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route.read(cx).plugin_copy_removal().cloned()
        })
    };
    let first = PluginCopyRemoval {
        resource_id: resource_id.clone(),
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(first.clone(), cx);
        });
    });
    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.request_plugin_copy_removal(1, window, cx);
        });
    });
    settle(cx);
    assert_eq!(
        removing(cx),
        Some(first.clone()),
        "the running one stays Removing"
    );
    assert!(pending(cx), "Delete stays held");
    assert_eq!(
        cx.update(|window, _| desktop_ui::rendered_node(
            window,
            ("resource-plugin-provided-remove", 0_usize)
        ))
        .label(),
        Some("Removing")
    );

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.finish_plugin_copy_removal(first.clone(), PluginCopyPhase::Removed, window, cx);
        });
    });
    assert!(!pending(cx), "Delete is offered once the running one ended");
}

/// A running Remove copy holds Delete of the Resource, as a running Delete holds Remove copy;
/// a Library session change before the reply ends it, so the line never stays on "Removing".
#[gpui::test]
fn remove_copy_holds_delete_until_it_ends_or_the_library_switches(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_session_controller::LibrarySessionEvent;
    use crate::routes::resources::resource_presenters::{PluginCopyPhase, PluginCopyRemoval};
    let (view, cx) = show_detail_pane(
        provided_detail(Some(domain::installation::InstallationStatus::InSync), true),
        cx,
    );
    let resource_id = desktop_app::test_id::<domain::identifiers::ResourceId>("resource-1");
    let pending = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.library
                .read(cx)
                .library_route()
                .read(cx)
                .resource_mutation_pending(&resource_id)
        })
    };
    let removing = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.resource_route.read(cx).plugin_copy_removal().cloned()
        })
    };
    let removal = PluginCopyRemoval {
        resource_id: resource_id.clone(),
        target_id: "target-cc".into(),
        phase: PluginCopyPhase::Removing,
    };
    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(removal.clone(), cx);
        });
    });
    assert!(pending(cx), "Delete cannot start while the copy is removed");

    view.update_in(cx, |view, window, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.finish_plugin_copy_removal(removal.clone(), PluginCopyPhase::Removed, window, cx);
        });
    });
    assert!(!pending(cx), "Delete is offered again once it ended");

    view.update(cx, |view, cx| {
        view.resource_route.update(cx, |route, cx| {
            route.start_plugin_copy_removal(removal.clone(), cx);
        });
    });
    let library = view.read_with(cx, |view, _| view.library.clone());
    library.update(cx, |_, cx| cx.emit(LibrarySessionEvent::Detached));
    settle(cx);
    assert_eq!(
        removing(cx),
        Some(removal.clone()),
        "a re-open does not end a removal whose answer is still coming"
    );
    assert!(pending(cx), "Delete still waits for it");

    view.update(cx, |view, cx| {
        view.resource_route.update(
            cx,
            crate::routes::resources::resource_route::ResourceRoute::reset_for_library_switch,
        );
    });
    assert_eq!(removing(cx), None, "the line does not stay on Removing");
    assert!(!pending(cx));
}

/// The title bar's Back steps out of a marketplace or a detail on Discover before it leaves the
/// page, so it never strands someone there with the marketplace still open when they return.
#[gpui::test]
fn back_and_forward_move_through_discover_like_any_page(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&crate::actions::ShowPrompts, window, cx);
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    picks.update(cx, |picks, cx| picks.open_detail("tool-0".to_owned(), cx));
    let back = |view: &gpui::Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.navigate_back(&crate::actions::NavigateBack, window, cx);
        });
    };
    let forward = |view: &gpui::Entity<KitlingDesktop>, cx: &mut gpui::VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.navigate_forward(&crate::actions::NavigateForward, window, cx);
        });
    };
    back(&view, cx);
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_some() && picks.selected_key().is_none());
    });
    back(&view, cx);
    picks.read_with(cx, |picks, _| assert!(picks.marketplace().is_none()));
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Discover);
    });
    back(&view, cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Prompts);
    });
    // Forward retraces them all, which no in-page Back could offer.
    forward(&view, cx);
    forward(&view, cx);
    forward(&view, cx);
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_some());
        assert_eq!(picks.selected_key(), Some("tool-0"));
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Discover);
        assert!(!view.shell_state().read(cx).history().can_go_forward());
    });
}

/// Typing a search adds no steps: Back from it leaves the page, and a detail opened from it goes
/// back to the same words.
#[gpui::test]
fn a_search_adds_no_history_steps_per_keystroke(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_prompts(&crate::actions::ShowPrompts, window, cx);
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    for query in ["r", "re", "rel"] {
        picks.update(cx, |picks, cx| picks.set_query(query, cx));
    }
    picks.update(cx, |picks, cx| picks.open_detail("pick-x".to_owned(), cx));
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    picks.read_with(cx, |picks, _| {
        assert_eq!(picks.query(), "rel");
        assert!(picks.selected_key().is_none());
    });
    view.update_in(cx, |view, window, cx| {
        view.navigate_back(&crate::actions::NavigateBack, window, cx);
    });
    view.read_with(cx, |view, cx| {
        assert_eq!(view.shell_state().read(cx).route(), Route::Prompts);
    });
}

/// Choosing Discover again while on it returns to its list, from a marketplace or a detail.
#[gpui::test]
fn choosing_discover_again_returns_to_its_list(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
        picks.open_detail("tool-0".to_owned(), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.read_with(cx, |picks, _| {
        assert!(picks.marketplace().is_none() && !picks.detail_shown());
    });
}

/// The app showing Discover because it just opened a marketplace on it leaves that marketplace
/// open; only the person choosing the page returns to the list.
#[gpui::test]
fn revealing_discover_keeps_the_marketplace_it_opened(cx: &mut gpui::TestAppContext) {
    let (view, cx) = shell_window(cx);
    let library = view.read_with(cx, |view, _| view.library.clone());
    let picks = library.read_with(cx, |library, _| library.discover_picks().clone());
    view.update_in(cx, |view, window, cx| {
        view.show_discover(&crate::actions::ShowDiscover, window, cx);
    });
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(
            crate::routes::discover::discover_picks::tests::marketplace(1),
            Vec::new(),
            cx,
        );
    });
    view.update_in(cx, |view, window, cx| {
        view.reveal_discover(&crate::actions::RevealDiscover, window, cx);
    });
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_some()));
}

/// A change in a Project's git is announced once, in plain words; what already waited when the
/// Library's first status arrived is not announced at all.
#[gpui::test]
fn a_change_to_commit_is_announced_once(cx: &mut gpui::TestAppContext) {
    use domain::library::{ProjectChange, ProjectChangeKind};
    use engine::read_models::{LibraryStatusReadModel, ProjectSummary};
    let (view, cx) = shell_window(cx);
    settle(cx);
    let status = |changes: Vec<ProjectChange>| {
        let mut status = LibraryStatusReadModel::empty(engine::ids::LibraryId::from_u128(1));
        status.projects = vec![ProjectSummary {
            id: "project".into(),
            name: "comfy-app".into(),
            path: "/comfy-app".into(),
            folder: engine::read_models::ProjectFolder::Present,
            needs_trust: false,
            trusted: true,
            changes_to_commit: changes,
        }];
        status
    };
    let change = |path: &str, kind| ProjectChange {
        path: path.into(),
        kind,
    };
    let take = |changes: Vec<ProjectChange>, cx: &mut gpui::VisualTestContext| {
        view.update(cx, |view, cx| {
            view.library_route
                .update(cx, |route, _| route.accept_status(status(changes)));
            view.library
                .update(cx, |library, cx| library.take_new_changes(cx))
        })
    };
    let waiting = change(".claude/skills/review/SKILL.md", ProjectChangeKind::Changed);
    assert!(
        take(vec![waiting.clone()], cx).is_empty(),
        "what already waited"
    );
    let deleted = change(".claude/skills/deploy/SKILL.md", ProjectChangeKind::Deleted);
    let new = take(vec![waiting.clone(), deleted.clone()], cx);
    assert_eq!(new.len(), 1);
    assert_eq!(
        super::changes_to_commit_notice("comfy-app", &new),
        "deploy deleted in comfy-app. Commit it in git when you're ready."
    );
    assert!(
        take(vec![waiting, deleted], cx).is_empty(),
        "announced once"
    );
}

/// Edit on user-wide instructions in Usage opens their editor over Usage, named by the file and
/// the harnesses that read it, instead of leaving for the Library, which never lists them.
#[gpui::test]
fn usage_edits_global_instructions_in_place(cx: &mut gpui::TestAppContext) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let id = library
        .create_harness_instruction(
            domain::harness::HarnessId::Codex,
            "Explain changes plainly.",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(crate::routes::usage::usage_view::UsageViewEvent::EditResource(id.clone()));
    });
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), Route::Usage, "Usage stays where it was");
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
            .read(cx);
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref resource_id, .. }) if *resource_id == id
            ),
            "{:?}",
            editor.intent(cx)
        );
        let context = editor
            .state()
            .read(cx)
            .instruction_context
            .clone()
            .unwrap_or_else(|| panic!("the instruction editor, without the Resource fields"));
        let listed = crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            shell.library_route.read(cx).model().library_status_read_model.as_deref(),
            None,
        );
        assert_eq!(
            context.file_name,
            listed.into_iter().find(|entry| entry.id == id).map(|entry| entry.filename),
            "named as Settings lists it"
        );
        assert_eq!(context.harness, domain::harness::HarnessId::Codex);
    });
}

/// Editing user-wide instructions from Usage leaves the Library's selection alone, while the
/// editor is open and after it closes: the Library never lists them, so they must not take its
/// place.
#[gpui::test]
fn usage_instruction_edit_keeps_the_library_selection(cx: &mut gpui::TestAppContext) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let instruction = library
        .create_harness_instruction(
            domain::harness::HarnessId::Codex,
            "Explain changes plainly.",
        )
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.select(Some(skill.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(
            crate::routes::usage::usage_view::UsageViewEvent::EditResource(instruction.clone()),
        );
    });
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        let editor = shell
            .resource_editor
            .as_ref()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
            .read(cx);
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref resource_id, .. }) if *resource_id == instruction
            ),
            "{:?}",
            editor.intent(cx)
        );
        assert_eq!(
            shell.resource_route.read(cx).selected_id(cx),
            Some(&skill),
            "the open editor leaves the Library's selection alone"
        );
    });
    let editor = shell.read_with(cx, |shell, _| {
        shell
            .resource_editor
            .clone()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
    });
    editor.update_in(
        cx,
        crate::routes::resource_editor::editor_controller::ResourceEditorController::cancel_editor,
    );
    crate::test_harness::settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert!(
            shell
                .resource_editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent(cx).is_none()),
            "Cancel closes the unchanged editor"
        );
        assert_eq!(
            shell.resource_route.read(cx).selected_id(cx),
            Some(&skill),
            "closing the editor leaves the Library's selection alone"
        );
    });
}

/// Codex's user-wide instructions with one version per entry of `versions`, oldest first, and a
/// selected skill; the editor opened on them from Usage. Returns the Library, the instructions'
/// id, the skill's id, the shell, and the editor.
fn instruction_editor_over_usage<'a>(
    cx: &'a mut gpui::TestAppContext,
    versions: &[&str],
) -> (
    crate::test_harness::TempLibrary,
    domain::identifiers::ResourceId,
    domain::identifiers::ResourceId,
    Entity<KitlingDesktop>,
    Entity<crate::routes::resource_editor::editor_controller::ResourceEditorController>,
    &'a mut gpui::VisualTestContext,
) {
    let library = crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (first, later) = versions
        .split_first()
        .unwrap_or_else(|| panic!("at least one version"));
    let instruction = library
        .create_harness_instruction(domain::harness::HarnessId::Codex, first)
        .unwrap_or_else(|error| panic!("{error}"));
    for content in later {
        let head = library
            .head(&instruction)
            .unwrap_or_else(|error| panic!("{error}"));
        library
            .update_skill(&instruction, "Codex instructions", content, &head)
            .unwrap_or_else(|error| panic!("{error}"));
    }
    let (shell, cx) = crate::test_harness::open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.select(Some(skill.clone()), cx);
            route.request_detail(window, cx);
        });
    });
    crate::test_harness::settle_library(cx);
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&crate::actions::ShowUsage, window, cx);
    });
    crate::test_harness::settle_library(cx);
    let usage = shell.update_in(cx, |shell, window, cx| shell.usage_view(window, cx));
    usage.update(cx, |_, cx| {
        cx.emit(
            crate::routes::usage::usage_view::UsageViewEvent::EditResource(instruction.clone()),
        );
    });
    crate::test_harness::settle_library(cx);
    let editor = shell.read_with(cx, |shell, _| {
        shell
            .resource_editor
            .clone()
            .unwrap_or_else(|| panic!("Edit opens the editor"))
    });
    (library, instruction, skill, shell, editor, cx)
}

fn instruction_text(
    editor: &Entity<crate::routes::resource_editor::editor_controller::ResourceEditorController>,
    cx: &gpui::VisualTestContext,
) -> String {
    editor.read_with(cx, |editor, cx| {
        editor
            .state()
            .read(cx)
            .content_input()
            .read(cx)
            .value()
            .to_string()
    })
}

/// Use this version in the instruction editor restores the expanded version, returns to the
/// text at the new head, and leaves Usage and the Library's selection where they were.
#[gpui::test]
fn the_instruction_editor_restores_a_version_in_place(cx: &mut gpui::TestAppContext) {
    let (library, instruction, skill, shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules.", "Second rules."]);
    let first_digest = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"))[1]
        .clone();
    assert_eq!(instruction_text(&editor, cx), "Second rules.");
    cx.update(|_, cx| {
        assert!(
            crate::routes::resource_editor::instruction_history_button(&editor, cx).is_some(),
            "an earlier version offers Version history"
        );
    });
    editor.update_in(cx, |editor, window, cx| {
        editor.open_instruction_history(window, cx);
    });
    crate::test_harness::settle_library(cx);
    let history = editor.read_with(cx, |editor, _| editor.instruction_history.clone());
    history.read_with(cx, |history, _| {
        assert!(
            history.selected_item().is_some(),
            "the earlier version opens"
        );
        assert_eq!(history.use_blocked(), None);
    });
    history.update(cx, |_, cx| {
        cx.emit(crate::routes::resources::version_history::VersionHistoryEvent::UseVersion);
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_digests(&instruction)
            .unwrap_or_else(|error| panic!("{error}"))[0],
        first_digest,
        "the earlier version is current again"
    );
    assert_eq!(instruction_text(&editor, cx), "First rules.");
    let head = library
        .head(&instruction)
        .unwrap_or_else(|error| panic!("{error}"));
    shell.read_with(cx, |shell, cx| {
        let editor = editor.read(cx);
        assert!(
            !editor.state().read(cx).instruction_history_open,
            "back to the text"
        );
        assert!(
            matches!(
                editor.intent(cx),
                Some(ResourceAuthoringIntent::Update { ref expected_head_revision_id, .. })
                    if *expected_head_revision_id == head
            ),
            "the editor edits the new head: {:?}",
            editor.intent(cx)
        );
        assert!(editor.state().read(cx).instruction_context.is_some());
        assert_eq!(shell.route(cx), Route::Usage);
        assert_eq!(shell.resource_route.read(cx).selected_id(cx), Some(&skill));
    });
}

/// Unsaved edits block Use this version, and say why, instead of being dropped unasked.
#[gpui::test]
fn unsaved_instruction_edits_block_using_a_version(cx: &mut gpui::TestAppContext) {
    let (library, instruction, _skill, _shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules.", "Second rules."]);
    let content = editor.read_with(cx, |editor, cx| {
        editor.state().read(cx).content_input().clone()
    });
    content.update_in(cx, |content, window, cx| {
        content.set_value("Unsaved rules.", window, cx);
    });
    crate::test_harness::settle_library(cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.open_instruction_history(window, cx);
    });
    crate::test_harness::settle_library(cx);
    let history = editor.read_with(cx, |editor, _| editor.instruction_history.clone());
    history.read_with(cx, |history, _| {
        assert_eq!(
            history.use_blocked().map(gpui::SharedString::as_str),
            Some(crate::routes::resources::version_history::RESTORE_DRAFT_PENDING)
        );
    });
    history.update(cx, |_, cx| {
        cx.emit(crate::routes::resources::version_history::VersionHistoryEvent::UseVersion);
    });
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_count(&instruction)
            .unwrap_or_else(|error| panic!("{error}")),
        2,
        "nothing was restored"
    );
    assert_eq!(instruction_text(&editor, cx), "Unsaved rules.");
}

/// Saving instructions says so with Undo, which restores the version the save replaced.
#[gpui::test]
fn undo_takes_back_an_instruction_save(cx: &mut gpui::TestAppContext) {
    let (library, instruction, _skill, _shell, editor, cx) =
        instruction_editor_over_usage(cx, &["First rules."]);
    let first_digest = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"))[0]
        .clone();
    let content = editor.read_with(cx, |editor, cx| {
        editor.state().read(cx).content_input().clone()
    });
    content.update_in(cx, |content, window, cx| {
        content.set_value("Saved rules.", window, cx);
    });
    crate::test_harness::settle_library(cx);
    editor.update_in(cx, |editor, window, cx| editor.save_resource(window, cx));
    crate::test_harness::settle_library(cx);
    assert_eq!(
        library
            .revision_count(&instruction)
            .unwrap_or_else(|error| panic!("{error}")),
        2,
        "the save committed"
    );
    click_rendered(&["instruction-undo"], cx);
    crate::test_harness::settle_library(cx);
    let digests = library
        .revision_digests(&instruction)
        .unwrap_or_else(|error| panic!("{error}"));
    assert_eq!(digests.len(), 3, "Undo is a new version");
    assert_eq!(
        digests[0], first_digest,
        "the version before the save is current"
    );
}

/// ⌘F finds in the page shown: on the Library it puts focus in Search resources, as Find does
/// in a Mac app; ⌘K and the title bar keep the Library-wide palette.
#[gpui::test]
fn find_focuses_the_library_filter(cx: &mut gpui::TestAppContext) {
    let (view, cx) = crate::test_harness::root_shell_window(cx);
    settle(cx);
    // A cancelled New resource leaves its settled editor behind; ⌘F still finds the filter.
    cx.update(|window, cx| {
        view.focus_handle(cx).focus(window, cx);
        window.dispatch_action(Box::new(crate::actions::NewResource), cx);
    });
    settle(cx);
    cx.update(|window, cx| window.dispatch_action(Box::new(crate::actions::CancelEditor), cx));
    settle(cx);
    view.read_with(cx, |view, cx| {
        assert!(
            view.resource_editor
                .as_ref()
                .is_some_and(|editor| editor.read(cx).intent(cx).is_none()),
            "Cancel settles the New resource editor"
        );
    });
    cx.update(|window, cx| {
        view.focus_handle(cx).focus(window, cx);
        window.dispatch_action(Box::new(crate::actions::FocusSearch), cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        let search = view.read(cx).library_route.read(cx).model().search.clone();
        assert!(
            search.read(cx).focus_handle(cx).is_focused(window),
            "⌘F focuses Search resources"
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

/// A first run with zero detected harnesses skips Sources and Agents: Continue on Tools saves
/// and goes straight to Ready (2 steps).
#[gpui::test]
fn a_first_run_with_no_harnesses_skips_sources_and_agents(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    shell.read_with(cx, |view, cx| {
        assert_eq!(view.setup_route.read(cx).step(), SetupStep::Ready);
        assert!(!view.setup_route.read(cx).session().awaiting_choices());
    });
}

/// Continue on a Mac with no AI harness saves no choice: a harness installed afterwards is
/// turned on as soon as it is detected, as Setup's "Install one now or later" promises.
#[gpui::test]
fn a_harness_installed_after_an_empty_setup_is_turned_on(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use domain::harness::HarnessId;
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    click_rendered(&["setup-continue"], cx);
    cx.run_until_parked();
    let configuration = cx.update(|_, cx| {
        desktop_app::preference_writer::load_setup(cx)
            .0
            .harness_configuration()
            .snapshot()
    });
    assert!(
        !configuration.confirmed,
        "an empty choice is not saved as one: {configuration:?}"
    );
    assert!(
        configuration.is_enabled_for_detection(HarnessId::ClaudeCode, true),
        "Claude Code installed later is on: {configuration:?}"
    );
    shell.read_with(cx, |view, cx| {
        assert!(
            !view.setup_route.read(cx).session().awaiting_choices(),
            "Continue still lets Setup go on"
        );
    });
}

/// Installs a supervisor whose detection finds Claude Code once `installed` is set, starting
/// from an unconfirmed configuration with nothing found. [`install_claude_code`] stands in for
/// installing and opening Claude Code while Kitling runs.
fn harness_appears_later(
    cx: &gpui::TestAppContext,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    desktop_app::supervisor::SupervisorHandle,
) {
    use desktop_app::supervisor::ApplicationSupervisor;
    use engine::harness_catalog::{DeviceHarnessState, HarnessConfigurationReadModel};
    use std::sync::atomic::Ordering;
    let installed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    let probe = std::sync::Arc::clone(&installed);
    handle.set_harness_detector_for_test(move |host| {
        let found = probe.load(Ordering::SeqCst);
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![DeviceHarnessState {
                harness: domain::harness::HarnessId::ClaudeCode,
                detected: found,
                enabled: found,
                active: found,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    assert!(cx.update(|app| handle.configure_harnesses(app, false, [])));
    cx.run_until_parked();
    (installed, handle)
}

/// Claude Code installed and opened now, then a detection pass.
fn install_claude_code(
    installed: &std::sync::atomic::AtomicBool,
    handle: &desktop_app::supervisor::SupervisorHandle,
    cx: &mut gpui::VisualTestContext,
) {
    installed.store(true, std::sync::atomic::Ordering::SeqCst);
    // A configuration change is what starts a detection pass in a test; unconfirmed, it still
    // turns on whatever is detected.
    assert!(cx.update(|_, app| {
        handle.configure_harnesses(app, false, [domain::harness::HarnessId::ClaudeCode])
    }));
    settle(cx);
}

/// A harness installed while Setup's first step found none takes the list's place as its card,
/// and is announced by name.
#[gpui::test]
fn a_harness_installed_during_setup_replaces_the_install_list(cx: &mut gpui::TestAppContext) {
    use crate::routes::setup::setup_route::SetupStep;
    use desktop_ui::rendered_node;
    let (installed, handle) = harness_appears_later(cx);
    let (shell, _, cx) = mount(cx, Route::Resources, 0, ShellFrame::cached);
    shell.update_in(cx, |view, window, cx| {
        view.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::retry, cx);
            route.update_session(SetupSession::await_choices, cx);
            route.set_step(SetupStep::Tools, cx);
        });
        view.set_route(Route::Setup, window, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        rendered_node(window, "setup-install-list");
        // It offers the harnesses Kitling knows in full; the skills-only ones wait in Settings.
        rendered_node(window, "setup-install-claude-code");
        assert!(
            gpui_base::test_support::find(window, &[], &"setup-install-gemini".into()).is_none(),
            "a skills-only harness is not offered in Setup"
        );
    });

    install_claude_code(&installed, &handle, cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &"setup-install-list".into()).is_none(),
            "the install list gives way"
        );
        rendered_node(window, "setup-tool-claude-code");
        let found = rendered_node(window, "setup-found");
        assert_eq!(found.role(), Some(gpui::Role::Status));
        assert_eq!(found.label(), Some("Claude Code found"));
    });
}

/// The Library says once that no AI harness gets it; when the first arrives it says which, until
/// dismissed.
#[gpui::test]
fn the_library_says_when_the_first_harness_arrives(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::harness_line::NO_HARNESS_YET;
    use desktop_ui::rendered_node;
    let (installed, handle) = harness_appears_later(cx);
    let (_, _, cx) = mount(cx, Route::Resources, 2, ShellFrame::cached);
    settle(cx);
    let line = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &"library-harness-line".into())
                .and_then(|node| node.label().map(str::to_owned))
        })
    };
    assert_eq!(line(cx).as_deref(), Some(NO_HARNESS_YET));

    install_claude_code(&installed, &handle, cx);
    assert_eq!(
        line(cx).as_deref(),
        Some("Claude Code now has your Library.")
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "library-harness-line").role(),
            Some(gpui::Role::Status)
        );
    });

    click_rendered(&["library-harness-line-dismiss"], cx);
    settle(cx);
    assert_eq!(line(cx), None, "dismissed, the line is gone");
}

/// While assistive technology is active the shell draws its panes uncached
/// (`cached_unless_a11y`): GPUI builds the accessibility tree while painting, so a cached pane
/// that did not re-render would drop its nodes from the next frame's tree.
#[gpui::test]
fn panes_keep_their_accessibility_nodes_on_a_frame_they_did_not_re_render(
    cx: &mut gpui::TestAppContext,
) {
    let (_, _, cx) = mount(cx, Route::Resources, 3, ShellFrame::uncached);
    settle(cx);
    cx.update(|window, _| window.force_a11y_active_for_tests(true));
    settle(cx);
    let nodes = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, _| {
            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("no accessibility tree was built"));
            tree.nodes
                .iter()
                .map(|(id, _)| *id)
                .collect::<std::collections::BTreeSet<_>>()
        })
    };
    let first = nodes(cx);
    // The window, the sidebar's items and the collection's rows at least.
    assert!(first.len() > 10, "only {} nodes", first.len());

    // Nothing notified: only the uncached shell renders this frame.
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(nodes(cx), first);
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
