use super::*;
use crate::routes::library::library_presenters::{
    GridNavigation, ResourceListPresentation, grid_navigation_index, resource_grid_row_count,
    resource_row_accessible_label, resource_row_metadata_label,
};
use crate::routes::library::library_route::LibraryCollectionView;
use desktop_ui::tokens::RESOURCE_ROW_HEIGHT;
use domain::installation::InstallationStatus;
use domain::resource::ResourceKind;
use engine::insights::activity::ActivityWindow;
use engine::insights::activity::ResourceInsightSummary;
use engine::read_models::ResourceListEntry;

#[test]
fn library_row_accessibility_names_each_available_harness() {
    let row = ResourceListEntry {
        id: desktop_app::test_id("review"),
        slug: desktop_app::test_id("review"),
        name: "Review".into(),
        description: "Review changes".into(),
        kind: ResourceKind::Skill,
        available_harnesses: vec![HarnessId::ClaudeCode, HarnessId::Codex],
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
        waiting_edit: None,
    };

    assert_eq!(
        resource_row_accessible_label(None, &row, "Skill"),
        "Review, Skill in the Library"
    );
    assert_eq!(
        resource_row_accessible_label(Some(HarnessId::Codex), &row, "Skill"),
        "Review, Skill in Codex"
    );
}

#[test]
fn collection_only_layouts_honor_the_preferred_view_while_the_split_forces_list() {
    assert_eq!(RESOURCE_ROW_HEIGHT.to_bits(), 52_f32.to_bits());
    assert_eq!(
        LibraryCollectionView::default(),
        LibraryCollectionView::List
    );
    assert_eq!(
        ResourceListPresentation::FullCanvas.collection_view(LibraryCollectionView::Grid),
        LibraryCollectionView::Grid
    );
    assert_eq!(
        ResourceListPresentation::FullCanvas.collection_view(LibraryCollectionView::List),
        LibraryCollectionView::List
    );
    assert_eq!(
        ResourceListPresentation::MasterDetail.collection_view(LibraryCollectionView::Grid),
        LibraryCollectionView::List
    );
    // A narrow window shows the collection alone, so Grid stays a choice there.
    assert_eq!(
        ResourceListPresentation::Compact.collection_view(LibraryCollectionView::Grid),
        LibraryCollectionView::Grid
    );
    // Compact rows need no extra width, so they survive the narrow layouts.
    assert_eq!(
        ResourceListPresentation::MasterDetail.collection_view(LibraryCollectionView::CompactList),
        LibraryCollectionView::CompactList
    );
}

#[test]
fn grid_virtualization_counts_only_real_rows() {
    assert_eq!(
        [0, 1, 3, 4, 6, 7].map(resource_grid_row_count),
        [0, 1, 1, 2, 2, 3]
    );
}

#[test]
fn grid_navigation_preserves_columns_without_horizontal_wrapping() {
    assert_eq!(grid_navigation_index(3, 7, 3, GridNavigation::Left), 3);
    assert_eq!(grid_navigation_index(2, 7, 3, GridNavigation::Right), 2);
    assert_eq!(grid_navigation_index(1, 7, 3, GridNavigation::Right), 2);
    assert_eq!(grid_navigation_index(5, 7, 3, GridNavigation::Down), 6);
    assert_eq!(grid_navigation_index(6, 7, 3, GridNavigation::Up), 3);
    assert_eq!(grid_navigation_index(1, 7, 3, GridNavigation::Up), 1);
}

#[test]
fn row_metadata_keeps_harness_status_when_badges_are_present() {
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
    insights.load_count = 4;
    insights.last_observed_at_ms = Some(i64::MAX);
    let row = ResourceListEntry {
        id: desktop_app::test_id("review"),
        slug: desktop_app::test_id("review"),
        name: "Review".into(),
        description: "Review changes".into(),
        kind: ResourceKind::Skill,
        available_harnesses: vec![HarnessId::Codex],
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: Some(InstallationStatus::Outdated),
        insights,
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
        waiting_edit: None,
    };

    assert_eq!(
        resource_row_metadata_label(&row).as_deref(),
        // Usage (count and recency) is carried by the usage bars' tooltip, never row text.
        Some("Update available")
    );

    let used_only = ResourceListEntry {
        harness_installation_status: None,
        ..row
    };
    assert_eq!(resource_row_metadata_label(&used_only), None);
}
