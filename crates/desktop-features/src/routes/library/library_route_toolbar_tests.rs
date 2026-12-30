use super::*;
use crate::routes::library::library_presenters::{
    GridNavigation, ResourceListPresentation, grid_navigation_index, resource_grid_row_count,
    resource_row_accessible_label, resource_row_metadata_label,
};
use desktop_app::preferences::LibraryLayout;
use desktop_app::resource_test_support::test_list_entry;
use domain::installation::InstallationStatus;
use engine::insights::activity::ActivityWindow;
use engine::insights::activity::ResourceInsightSummary;
use engine::read_models::ResourceListEntry;

fn review(available_harnesses: Vec<HarnessId>) -> ResourceListEntry {
    ResourceListEntry {
        name: "Review".into(),
        description: "Review changes".into(),
        available_harnesses,
        ..test_list_entry("review")
    }
}

#[test]
fn library_row_accessibility_names_each_available_harness() {
    let row = review(vec![HarnessId::ClaudeCode, HarnessId::Codex]);

    let now = crate::features::relative_time::VERIFY_NOW_MS;
    assert_eq!(
        resource_row_accessible_label(None, &row, "Skill", now),
        "Review, Skill in the Library"
    );
    assert_eq!(
        resource_row_accessible_label(Some(HarnessId::Codex), &row, "Skill", now),
        "Review, Skill in Codex"
    );
}

#[test]
fn collection_only_layouts_honor_the_chosen_layout_while_the_split_forces_list() {
    assert_eq!(LibraryLayout::default(), LibraryLayout::List);
    assert_eq!(
        ResourceListPresentation::FullCanvas.collection_view(LibraryLayout::Grid),
        LibraryLayout::Grid
    );
    assert_eq!(
        ResourceListPresentation::FullCanvas.collection_view(LibraryLayout::List),
        LibraryLayout::List
    );
    assert_eq!(
        ResourceListPresentation::MasterDetail.collection_view(LibraryLayout::Grid),
        LibraryLayout::List
    );
    // A narrow window shows the collection alone, so Grid stays a choice there.
    assert_eq!(
        ResourceListPresentation::Compact.collection_view(LibraryLayout::Grid),
        LibraryLayout::Grid
    );
    // Compact rows need no extra width, so they survive the narrow layouts.
    assert_eq!(
        ResourceListPresentation::MasterDetail.collection_view(LibraryLayout::Compact),
        LibraryLayout::Compact
    );
}

#[test]
fn grid_virtualization_counts_only_real_rows() {
    assert_eq!(
        [0, 1, 3, 4, 6, 7].map(|count| resource_grid_row_count(count, 3)),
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
        harness_installation_status: Some(InstallationStatus::Outdated),
        insights,
        ..review(vec![HarnessId::Codex])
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
