//! Tests for `library_route.rs`.

use super::page_transitions::{PageRequest, next_resource_page_request};
use super::*;
use engine::{
    ids::{Generation, LibraryId},
    insights::activity::ResourceInsightSummary,
    read_models::ResourceListEntry,
};

fn entry(id: &str, window: ActivityWindow) -> ResourceListEntry {
    ResourceListEntry {
        id: desktop_app::test_id(id.to_owned()),
        slug: desktop_app::test_id(id.to_owned()),
        name: id.to_owned(),
        description: String::new(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(window),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
        waiting_edit: None,
    }
}

fn page(request: &ResourcePageRequest, entry_ids: &[&str], total_count: usize) -> ResourcePage {
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), request);
    page.entries = entry_ids
        .iter()
        .map(|id| entry(id, request.activity_window))
        .collect();
    page.total_count = total_count;
    page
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

        // A pending deletion of an unlisted identity changes nothing and still shares the base.
        route.begin_resource_deletion(desktop_app::test_id::<domain::identifiers::ResourceId>(
            "absent",
        ));
        let projected = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(Arc::ptr_eq(&projected, &base));

        route.begin_resource_deletion(desktop_app::test_id::<domain::identifiers::ResourceId>("a"));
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
            "unchanged deletions reuse the memo"
        );

        route.reject_resource_deletion(&desktop_app::test_id::<domain::identifiers::ResourceId>(
            "a",
        ));
        let restored = route
            .projected_resource_page()
            .unwrap_or_else(|| panic!("projected page"));
        assert!(
            !Arc::ptr_eq(&restored, &first),
            "a deletion change recomputes"
        );
        assert_eq!(restored.entries.len(), 2);
    });
}

/// A refusal ends a deletion wherever it stands. Left pending, the row stays hidden, and every
/// refresh waits for a mutation that already ended.
#[gpui::test]
fn rejecting_a_committed_deletion_leaves_nothing_pending(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    route.update(cx, |route, _| {
        let id = desktop_app::test_id::<domain::identifiers::ResourceId>("a");
        route.begin_resource_deletion(id.clone());
        route.commit_resource_deletion(&id);
        assert!(route.reject_resource_deletion(&id));
        assert!(!route.resource_mutation_pending(&id));
        assert!(!route.has_resource_mutations());
    });
}

/// A deletion is planned, then submitted, then committed, and a committed one ends only once a
/// page no longer lists its Resource.
#[gpui::test]
fn a_deletion_moves_through_one_state_at_a_time(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    route.update(cx, |route, _| {
        let id = desktop_app::test_id::<domain::identifiers::ResourceId>("a");
        assert!(!route.commit_resource_deletion(&id), "nothing to commit");
        assert!(route.begin_resource_deletion(id.clone()));
        assert!(
            !route.begin_resource_deletion(id.clone()),
            "one deletion at a time"
        );
        assert_eq!(
            route.resource_deletion(&id),
            Some(ResourceDeletion::Planning)
        );
        route.submit_resource_deletion(id.clone());
        assert_eq!(
            route.resource_deletion(&id),
            Some(ResourceDeletion::Deleting)
        );
        assert!(route.commit_resource_deletion(&id));
        assert!(
            !route.commit_resource_deletion(&id),
            "a deletion commits once"
        );

        let request =
            route.start_initial_resource_page_request(ResourcePageRequest::new(0, 10, "", None));
        route.accept_library_page(Arc::new(page(&request, &["a"], 1)));
        assert_eq!(
            route.resource_deletion(&id),
            Some(ResourceDeletion::Committed),
            "a page still listing it does not end it"
        );
        let request = route.start_initial_resource_page_request(request);
        route.accept_library_page(Arc::new(page(&request, &["b"], 1)));
        assert_eq!(route.resource_deletion(&id), None);
        assert!(!route.has_resource_mutations());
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
        assert_eq!(library_rows[0].name, "a");
        assert_eq!(library_rows[0].accessibility_id, "resource-a");
        assert_eq!(library_rows[0].accessible_label, "a, Skill in the Library");

        route.set_harness_filter(Some(HarnessId::Codex));
        let (lens_page, lens_rows) = route
            .projected_resource_rows()
            .unwrap_or_else(|| panic!("projected rows"));
        assert!(
            Arc::ptr_eq(&library_page, &lens_page),
            "a lens change re-derives labels without re-projecting the page"
        );
        assert_eq!(lens_rows[0].accessible_label, "a, Skill in Codex");

        route.set_harness_operator(engine::queries::ResourceFilterOperator::IsNot);
        let (_, excluded_rows) = route
            .projected_resource_rows()
            .unwrap_or_else(|| panic!("projected rows"));
        assert_eq!(
            excluded_rows[0].accessible_label, "a, Skill in the Library",
            "an excluding harness filter is not a lens"
        );
    });
}

#[gpui::test]
fn filter_operators_survive_navigation_and_reset_when_removed(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    cx.update(|window, cx| {
        route.update(cx, |route, cx| {
            route.set_kind_filter(KindFilter::Agent);
            route.set_kind_operator(engine::queries::ResourceFilterOperator::IsNot);
            route.set_harness_filter(Some(HarnessId::Codex));
            route.set_harness_operator(engine::queries::ResourceFilterOperator::IsNot);
            let saved = route.navigation_state(cx);
            let request = route.page_request(cx);
            route.set_kind_filter(KindFilter::All);
            route.set_harness_filter(None);
            assert_eq!(
                route.model.kind_operator,
                engine::queries::ResourceFilterOperator::Is
            );
            assert_eq!(
                route.model.harness_operator,
                engine::queries::ResourceFilterOperator::Is
            );
            route.restore_navigation(&saved, window, cx);
            assert_eq!(route.page_request(cx), request);
        });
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
    route.update(cx, |route, _| {
        let initial_request = ResourcePageRequest::new(0, 2, "", None);
        route.model.library_resource_page = Some(Arc::new(page(
            &initial_request,
            &["a", "b", "c", "d", "e", "f"],
            6,
        )));
        let scroll_offset = gpui::point(gpui::px(0.), gpui::px(-32.));
        for scroll in [
            &route.model.resource_list_scroll,
            &route.model.resource_grid_scroll,
        ] {
            scroll.0.borrow().base_handle.set_offset(scroll_offset);
        }
        let request = route.start_initial_resource_page_request(initial_request);
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(&request, &["new", "a"], 7))),
            ResourcePageAcceptance::Revalidating,
        );
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries.len()),
            Some(6)
        );
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries[0].id.as_str()),
            Some("a")
        );

        let Some(next) = route.start_next_resource_page_request(2) else {
            panic!("revalidation must request the second page");
        };
        assert_eq!(next.offset, 2);
        assert!(route.fail_resource_page_request(&next));
        assert_eq!(
            route
                .model
                .library_resource_page
                .as_ref()
                .map(|page| page.entries.len()),
            Some(6)
        );
        let Some(retry) = route.retry_resource_page_request() else {
            panic!("the failed revalidation page must be retryable");
        };
        assert_eq!(retry.offset, 0);
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(
                &request,
                &["new", "a", "b", "c"],
                7
            ))),
            ResourcePageAcceptance::Revalidating,
        );
        let Some(next) = route.start_next_resource_page_request(2) else {
            panic!("revalidation must request the third page");
        };
        assert_eq!(next.offset, 4);
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page(
                &request,
                &["new", "a", "b", "c", "d", "e"],
                7
            ))),
            ResourcePageAcceptance::Initial,
        );
        let Some(refreshed) = route.model.library_resource_page.as_ref() else {
            panic!("the refreshed page must remain visible");
        };
        assert_eq!(refreshed.entries.len(), 6);
        assert_eq!(refreshed.entries[0].id, "new");
        assert_eq!(refreshed.total_count, 7);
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

/// A grid card shows up to two lines of description: a long one wraps to a second line and
/// stops there, while a short one keeps a single line.
#[gpui::test]
fn grid_cards_show_two_lines_of_description(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{ShellFrame, mount, settle};
    use crate::verify::mount::seed_resource_page_with;
    let (view, _, cx) = mount(
        cx,
        desktop_app::navigation::Route::Resources,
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
            route.set_collection_view(LibraryCollectionView::Grid);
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
