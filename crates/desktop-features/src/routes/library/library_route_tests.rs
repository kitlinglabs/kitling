//! Tests for `library_route.rs`.

use super::page_transitions::{PageRequest, next_resource_page_request};
use super::*;
use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
use engine::{insights::activity::ResourceInsightSummary, read_models::ResourceListEntry};

fn page(request: &ResourcePageRequest, entry_ids: &[&str], total_count: usize) -> ResourcePage {
    let entries = entry_ids
        .iter()
        .map(|id| ResourceListEntry {
            insights: ResourceInsightSummary::empty(request.activity_window),
            ..test_list_entry(id)
        })
        .collect();
    ResourcePage {
        total_count,
        ..test_resource_page(request, entries)
    }
}

#[gpui::test]
fn shown_page_is_shared_without_deletions_and_memoized_until_they_change(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    route.update(cx, |route, _| {
        let request = ResourcePageRequest::new(0, 10, "", None);
        let base = Arc::new(page(&request, &["a", "b"], 2));
        route.model.library_resource_page = Some(Arc::clone(&base));
        let projected = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(Arc::ptr_eq(&projected, &base));

        // A change in flight of an unlisted identity changes nothing and still shares the base.
        let mut changes = desktop_app::pending_changes::PendingChanges::new(8);
        let id = desktop_app::test_id::<domain::identifiers::ResourceId>;
        let absent = changes
            .request(
                [id("absent")],
                desktop_app::pending_changes::Expected::Deleted,
                0,
            )
            .unwrap_or_else(|error| panic!("{error}"));
        route.accept_pending_changes(changes.snapshot());
        let projected = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(Arc::ptr_eq(&projected, &base));

        let deletion = changes
            .request(
                [id("a")],
                desktop_app::pending_changes::Expected::Deleted,
                0,
            )
            .unwrap_or_else(|error| panic!("{error}"));
        route.accept_pending_changes(changes.snapshot());
        let first = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(!Arc::ptr_eq(&first, &base));
        assert_eq!(first.entries.len(), 1);
        let second = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(
            Arc::ptr_eq(&first, &second),
            "unchanged pending changes reuse the memo"
        );

        assert_eq!(
            changes.failed(deletion),
            Ok(desktop_app::pending_changes::ChangeEnd::Failed)
        );
        assert_eq!(
            changes.failed(absent),
            Ok(desktop_app::pending_changes::ChangeEnd::Failed)
        );
        route.accept_pending_changes(changes.snapshot());
        let restored = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(
            !Arc::ptr_eq(&restored, &first),
            "a failed change recomputes"
        );
        assert_eq!(restored.entries.len(), 2);
        assert!(!route.resource_changes_writing());
    });
}

#[gpui::test]
fn row_labels_follow_the_harness_lens_while_reusing_the_projected_page(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    route.update(cx, |route, _| {
        let request = ResourcePageRequest::new(0, 10, "", None);
        route.model.library_resource_page = Some(Arc::new(page(&request, &["a"], 1)));
        let (library_page, library_rows) = route
            .projected_resource_rows()
            .unwrap_or_else(|| panic!("projected rows"));
        assert_eq!(library_rows.len(), 1);
        assert_eq!(
            library_rows.get(0).unwrap_or_else(|| panic!("row 0")).name,
            "a"
        );
        assert_eq!(
            library_rows
                .get(0)
                .unwrap_or_else(|| panic!("row 0"))
                .accessibility_id,
            "resource-a"
        );
        assert_eq!(
            library_rows
                .get(0)
                .unwrap_or_else(|| panic!("row 0"))
                .accessible_label,
            "a, Skill in the Library"
        );

        route.set_harness_filter(Some(HarnessId::Codex));
        let (lens_page, lens_rows) = route
            .projected_resource_rows()
            .unwrap_or_else(|| panic!("projected rows"));
        assert!(
            Arc::ptr_eq(&library_page, &lens_page),
            "a lens change re-derives labels without re-projecting the page"
        );
        assert_eq!(
            lens_rows
                .get(0)
                .unwrap_or_else(|| panic!("row 0"))
                .accessible_label,
            "a, Skill in Codex"
        );
    });
}

#[gpui::test]
fn the_first_read_takes_slack_so_a_small_remainder_needs_no_button(cx: &mut gpui::TestAppContext) {
    use crate::routes::library::library_route::{RESOURCE_FIRST_PAGE_SIZE, RESOURCE_PAGE_SIZE};
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    cx.update(|_, cx| {
        let request = route.read(cx).page_request(cx);
        assert_eq!(request.limit, RESOURCE_PAGE_SIZE + 64);
        assert_eq!(request.limit, RESOURCE_FIRST_PAGE_SIZE);
    });
    // 300 stored rows load whole on the first read; past the slack the button counts the rest.
    assert_eq!(
        crate::routes::library::library_presenters::show_more_label(400, RESOURCE_FIRST_PAGE_SIZE),
        "Show 80 more"
    );
}

#[gpui::test]
fn background_revalidation_preserves_loaded_rows_and_scroll_until_ready(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    // More rows shown than the largest page, so reading them again takes two reads.
    let shown = (0..600)
        .map(|index| format!("r{index:03}"))
        .collect::<Vec<_>>();
    let shown = shown.iter().map(String::as_str).collect::<Vec<_>>();
    let fresh = |count: usize| {
        std::iter::once("new")
            .chain(shown.iter().copied())
            .take(count)
            .collect::<Vec<_>>()
    };
    route.update(cx, |route, _| {
        let initial_request = ResourcePageRequest::new(0, 2, "", None);
        route.model.library_resource_page = Some(Arc::new(page(&initial_request, &shown, 600)));
        let scroll_offset = gpui::point(gpui::px(0.), gpui::px(-32.));
        for scroll in [
            &route.model.resource_list_scroll,
            &route.model.resource_grid_scroll,
        ] {
            scroll.0.borrow().base_handle.set_offset(scroll_offset);
        }
        let request = route.start_initial_resource_page_request(initial_request);
        assert_eq!(
            request.limit,
            engine::queries::MAX_RESOURCE_PAGE_SIZE,
            "the first read asks for as many shown rows as one read can"
        );
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(&request, &fresh(512), 601))),
            ResourcePageAcceptance::Revalidating,
        );
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries.len()),
            Some(600)
        );
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries[0].id.as_str()),
            Some("r000")
        );

        let Some(next) = route.start_next_resource_page_request(2) else {
            panic!("revalidation must request the rest");
        };
        assert_eq!((next.offset, next.limit), (512, 88), "the rest in one read");
        assert!(route.fail_resource_page_request(&next));
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries.len()),
            Some(600)
        );
        let Some(retry) = route.retry_resource_page_request() else {
            panic!("the failed revalidation page must be retryable");
        };
        assert_eq!(retry.offset, 0);
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(&retry, &fresh(512), 601))),
            ResourcePageAcceptance::Revalidating,
        );
        let Some(next) = route.start_next_resource_page_request(2) else {
            panic!("revalidation must request the rest again");
        };
        assert_eq!(next.offset, 512);
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(&retry, &fresh(600), 601))),
            ResourcePageAcceptance::Initial,
        );
        let Some(refreshed) = route.model.library_resource_page.as_ref() else {
            panic!("the refreshed page must remain visible");
        };
        assert_eq!(refreshed.entries.len(), 600);
        assert_eq!(refreshed.entries[0].id, "new");
        assert_eq!(refreshed.total_count, 601);
        assert!(!route.resource_page_pending());
        for scroll in [
            &route.model.resource_list_scroll,
            &route.model.resource_grid_scroll,
        ] {
            let scroll = scroll.0.borrow();
            assert_eq!(scroll.base_handle.offset(), scroll_offset);
            assert!(scroll.deferred_scroll_to_item.is_none());
        }
    });
}

#[test]
fn project_scope_switch_rejects_the_previous_scope_page() {
    let project_a = ResourcePageRequest::new(0, 20, "", None).for_project("project-a");
    let project_b = ResourcePageRequest::new(0, 20, "", None).for_project("project-b");
    let mut current_page = Some(Arc::new(page(&project_a, &["a"], 1)));
    let mut request = PageRequest::start(project_b, None);

    assert_eq!(
        request.accept(&mut current_page, page(&project_a, &["stale"], 1)),
        ResourcePageAcceptance::Ignored
    );
    assert!(request.is_pending());
    assert_eq!(
        current_page.as_ref().map(|page| &page.scope),
        Some(&project_a.scope)
    );
}

#[test]
fn failure_identity_includes_project_scope() {
    let user_request = ResourcePageRequest::new(0, 20, "", None);
    let project_request = ResourcePageRequest::new(0, 20, "", None).for_project("project-a");
    let mut request = PageRequest::start(project_request.clone(), None);

    assert!(!request.fail(&user_request));
    assert!(
        !request.fail_key(
            &desktop_app::library_queries::LibraryQueryStore::resource_key(&user_request)
        ),
        "another collection's failure is not this request's"
    );
    assert!(request.is_pending());
    assert_eq!(request.failure(), None);
    assert!(request.fail(&project_request));
    assert!(!request.is_pending());
    assert_eq!(request.failure(), Some(ResourcePageFailure { offset: 0 }));
    assert!(!request.fail(&project_request), "a request fails once");
}

#[test]
fn initial_page_acceptance_replaces_stale_content_and_finishes_the_request() {
    let stale_request = ResourcePageRequest::new(0, 20, "stale", None);
    let current = ResourcePageRequest::new(0, 20, "current", None);
    let mut current_page = Some(Arc::new(page(&stale_request, &["stale"], 1)));
    let mut request = PageRequest::start(current.clone(), None);

    assert_eq!(
        request.accept(&mut current_page, page(&current, &["current"], 1)),
        ResourcePageAcceptance::Initial
    );
    assert!(!request.is_pending());
    assert_eq!(request.failure(), None);
    assert_eq!(
        current_page
            .as_ref()
            .and_then(|page| page.entries.first())
            .map(|entry| entry.id.as_str()),
        Some("current")
    );
    assert_eq!(
        request.accept(&mut current_page, page(&current, &["again"], 1)),
        ResourcePageAcceptance::Ignored,
        "a settled request takes no second page"
    );
}

#[test]
fn continuation_replaces_with_authoritative_prefix_and_preserves_identity() {
    let initial_request =
        ResourcePageRequest::new(0, 2, "skill", Some(domain::resource::ResourceKind::Agent))
            .for_project("project-a")
            .for_harness(HarnessId::ClaudeCode)
            .with_kind_operator(engine::queries::ResourceFilterOperator::IsNot)
            .with_harness_operator(engine::queries::ResourceFilterOperator::IsNot)
            .with_activity_window(ActivityWindow::Days30)
            .with_sort(ResourceSort::LastObservedNewest);
    let mut current_page = Some(Arc::new(page(&initial_request, &["first"], 2)));
    let published = current_page.clone();
    let Some(initial_page) = current_page.as_ref() else {
        panic!("initial page is missing");
    };
    let Some(continuation) = next_resource_page_request(initial_page, &initial_request, false, 2)
    else {
        panic!("continuation request is missing");
    };
    assert_eq!(continuation.offset, 1);
    assert_eq!(continuation.scope, initial_request.scope);
    assert_eq!(continuation.harness, initial_request.harness);
    assert_eq!(continuation.kind_operator, initial_request.kind_operator);
    assert_eq!(
        continuation.harness_operator,
        initial_request.harness_operator
    );
    let mut request = PageRequest::start(continuation, None);

    assert_eq!(
        request.accept(
            &mut current_page,
            page(&initial_request, &["first", "second"], 2)
        ),
        ResourcePageAcceptance::Continuation
    );
    assert!(!request.is_pending());
    assert_eq!(published.as_ref().map(|page| page.entries.len()), Some(1));
    assert_eq!(
        current_page.as_ref().map(|page| page
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>()),
        Some(vec!["first", "second"])
    );
}

#[gpui::test]
fn grid_cards_show_two_lines_of_description(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{ShellFrame, mount, settle};
    use crate::verify::mount::seed_resource_page_with;
    let (view, _, cx) = mount(
        cx,
        desktop_app::navigation::Route::Skills,
        0,
        ShellFrame::cached,
    );
    cx.simulate_resize(gpui::size(gpui::px(1440.), gpui::px(900.)));
    view.update(cx, |view, cx| {
        seed_resource_page_with(
            view,
            2,
            |entry| {
                entry.description = if entry.id.as_str() == "resource-0" {
                    "Short.".to_owned()
                } else {
                    "A long description that says a great deal about what this skill does, \
                     when to use it, what it needs, and what it leaves behind once it has run, \
                     far more than any one or two lines of a card could ever hold."
                        .to_owned()
                };
            },
            cx,
        )
        .unwrap_or_else(|error| panic!("seeding failed: {error}"));
        view.library_route.update(cx, |route, cx| {
            route.set_collection_view(desktop_app::preferences::LibraryLayout::Grid);
            cx.notify();
        });
    });
    settle(cx);
    let height = |cx: &mut gpui::VisualTestContext, resource: &str| {
        cx.update(|window, _| {
            let id: gpui::ElementId = (
                gpui::ElementId::from("resource-card-description"),
                gpui::SharedString::from(format!("resource-{resource}")),
            )
                .into();
            desktop_ui::rendered_node(window, id).bounds().size.height
        })
    };
    let one_line = height(cx, "resource-0");
    let long = height(cx, "resource-1");
    assert!(
        long > one_line * 1.5 && long < one_line * 2.5,
        "a long description takes two lines: {long:?} vs one line {one_line:?}"
    );
}
