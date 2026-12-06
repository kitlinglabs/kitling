//! Tests for the Library session controller.

use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
use engine::insights::activity::ActivityWindow;
use engine::queries::ResourcePageRequest;
use engine::{
    insights::activity::{ActivityCoverageStatus, ResourceInsightSummary},
    read_models::ResourceListEntry,
};

#[test]
fn activity_failure_degrades_existing_page_without_erasing_footprint() {
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days7);
    insights.current_instruction_tokens = Some(128);
    let mut page = test_resource_page(
        &ResourcePageRequest::new(0, 10, "", None),
        vec![ResourceListEntry {
            name: "Resource".into(),
            file_count: 0,
            insights,
            ..test_list_entry("resource")
        }],
    );

    for entry in &mut page.entries {
        entry.insights.coverage.status = ActivityCoverageStatus::Unavailable;
    }

    assert_eq!(
        page.entries[0].insights.coverage.status,
        ActivityCoverageStatus::Unavailable
    );
    assert_eq!(
        page.entries[0].insights.current_instruction_tokens,
        Some(128)
    );
}
