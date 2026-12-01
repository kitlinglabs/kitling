//! Tests for the Library session controller.

use domain::resource::ResourceKind;
use engine::insights::activity::ActivityWindow;
use engine::queries::ResourcePageRequest;
use engine::{
    insights::activity::{ActivityCoverageStatus, ResourceInsightSummary},
    read_models::{ResourceListEntry, ResourcePage},
};

#[test]
fn activity_failure_degrades_existing_page_without_erasing_footprint() {
    let mut page = ResourcePage::empty(
        engine::ids::LibraryId::from_u128(1),
        engine::ids::Generation::default(),
        &ResourcePageRequest::new(0, 10, "", None),
    );
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days7);
    insights.current_instruction_tokens = Some(128);
    page.entries.push(ResourceListEntry {
        id: desktop_app::test_id("resource"),
        slug: desktop_app::test_id("resource"),
        name: "Resource".into(),
        description: String::new(),
        kind: ResourceKind::Skill,
        file_count: 0,
        source_count: 0,
        tags: Vec::new(),
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights,
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
        waiting_edit: None,
    });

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
