use super::*;
use domain::resource::Resource;
use domain::resource::ResourceKind;
use engine::insights::activity::ActivityWindow;
use engine::{
    ids::{Generation, LibraryId},
    insights::activity::ResourceInsightSummary,
    queries::ResourcePageRequest,
    read_models::{ResourceListEntry, ResourcePage},
};
use gpui_component::input::InputState;

fn hydrated_resource(id: &str, content: &str) -> Resource {
    desktop_app::resource_test_support::test_resource_detail(id, "revision", content).resource
}

#[test]
fn navigation_uses_published_order_and_handles_empty_indexed_pages() {
    let mut snapshot = domain::library::LibrarySnapshot::default();
    for id in ["first", "second", "third"] {
        snapshot.resources.push(hydrated_resource(id, ""));
    }
    let request = ResourcePageRequest::new(0, 3, "", None);
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    page.entries = snapshot
        .resources
        .iter()
        .rev()
        .map(ResourceListEntry::from)
        .collect();
    let page = std::sync::Arc::new(page);
    let view = crate::routes::library::library_projection::derive_resource_page_list_view(
        &page,
        crate::routes::library::library_presenters::resource_row_labels(&page, None, 0),
    );
    assert_eq!(view.visible_count(), 3);
    assert_eq!(
        view.selection_target(Some(&desktop_app::test_id("third")), |current, _| {
            current.map_or(0, |index| index + 1)
        }),
        Some((1, desktop_app::test_id("second"))),
    );
    assert_eq!(
        view.selection_target(Some(&desktop_app::test_id("missing")), |current, count| {
            assert!(current.is_none());
            count - 1
        }),
        Some((2, desktop_app::test_id("first"))),
    );
    assert_eq!(
        view.selection_target(Some(&desktop_app::test_id("first")), |current, _| {
            current.map_or(0, |index| index + 1)
        }),
        Some((2, desktop_app::test_id("first"))),
    );
    let empty = ResourceListView::default();
    assert_eq!(
        empty.selection_target(Some(&desktop_app::test_id("first")), |_, _| {
            panic!("an empty indexed result must not navigate the hydrated snapshot")
        }),
        None
    );
}

#[gpui::test]
fn indexed_route_projection_uses_the_page(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = cx.update(|window, cx| {
        let search = cx.new(|cx| InputState::new(window, cx));
        cx.new(|cx| LibraryRoute::new(search, cx))
    });
    route.update(cx, |route, _| {
        let request = ResourcePageRequest::new(0, 1, "", None)
            .with_activity_window(ActivityWindow::Days30)
            .with_sort(crate::routes::library::library_route::DEFAULT_RESOURCE_SORT)
            .with_instruction_filter(
                crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER,
            );
        let request = route.start_initial_resource_page_request(request);
        let mut page =
            ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
        page.total_count = 1;
        page.kind_counts = [1, 0, 0, 0];
        page.entries.push(ResourceListEntry {
            id: desktop_app::test_id("indexed-resource"),
            slug: desktop_app::test_id("indexed-resource"),
            name: "Indexed resource".to_owned(),
            description: String::new(),
            kind: ResourceKind::Skill,
            file_count: 1,
            source_count: 0,
            tags: Vec::new(),
            available_harnesses: Vec::new(),
            plugin_harnesses: Vec::new(),
            harness_source_status: None,
            harness_installation_status: None,
            insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
            head: None,
            off: false,
            origin_summary: None,
            edited_in: None,
            waiting_edit: None,
        });
        assert_eq!(
            route.accept_library_page(std::sync::Arc::new(page)),
            crate::routes::library::library_route::ResourcePageAcceptance::Initial
        );
        let view = project_library_route_resources(route);
        assert_eq!(
            view.page.as_ref().map(|page| &page.entries).map(Vec::len),
            Some(1)
        );
        assert_eq!(
            view.page
                .as_ref()
                .and_then(|page| page.entries.first())
                .map(|entry| entry.id.as_str()),
            Some("indexed-resource")
        );
        assert_eq!(view.visible_count(), 1);
        assert_eq!(view.total_count, 1);
    });
}
