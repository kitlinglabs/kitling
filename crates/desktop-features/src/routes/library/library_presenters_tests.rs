use super::resource_list_insight_label;
use domain::harness::HarnessId;
use engine::insights::activity::{ActivityCoverageStatus, ActivityWindow, ResourceInsightSummary};

#[test]
fn kind_icon_hides_only_when_every_row_shares_one_kind() {
    use crate::routes::library::library_projection::KindFilter;
    use engine::queries::ResourceFilterOperator::{Is, IsNot};
    assert!(super::rows_show_kind_icon(KindFilter::All, Is));
    assert!(!super::rows_show_kind_icon(KindFilter::Skill, Is));
    assert!(super::rows_show_kind_icon(KindFilter::Skill, IsNot));
}

/// The meter shows once anything reports the Resource's usage, even zero uses; with nothing
/// reporting it shows nothing rather than three empty bars.
#[test]
fn the_usage_meter_needs_reported_usage() {
    use engine::insights::activity::{
        ActivityCoverageStatus, ActivityWindow, ResourceInsightSummary,
    };
    let insights = |status, load_count| {
        let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
        insights.load_count = load_count;
        insights.coverage.status = status;
        insights
    };
    assert_eq!(
        super::resource_usage_level(&insights(ActivityCoverageStatus::Unavailable, 0)),
        None
    );
    assert_eq!(
        super::resource_usage_level(&insights(ActivityCoverageStatus::Complete, 0)),
        Some(0)
    );
    assert_eq!(
        super::resource_usage_level(&insights(ActivityCoverageStatus::Partial, 12)),
        Some(2)
    );
    assert_eq!(
        super::resource_usage_level(&insights(ActivityCoverageStatus::Unavailable, 3)),
        Some(1)
    );
}

/// Beside the meter, a short count says what it measures; nothing used, no count.
#[test]
fn the_usage_meter_carries_a_short_count() {
    assert_eq!(super::resource_usage_caption(0), None);
    assert_eq!(super::resource_usage_caption(1).as_deref(), Some("1 use"));
    assert_eq!(
        super::resource_usage_caption(12).as_deref(),
        Some("12 uses")
    );
    assert_eq!(
        super::resource_usage_caption(999).as_deref(),
        Some("999 uses")
    );
    assert_eq!(
        super::resource_usage_caption(5_000).as_deref(),
        Some("999+ uses")
    );
}

#[test]
fn usage_bars_have_stable_boundaries() {
    for (count, expected) in [
        (0, 0),
        (1, 1),
        (9, 1),
        (10, 2),
        (49, 2),
        (50, 3),
        (u64::MAX, 3),
    ] {
        assert_eq!(super::resource_usage_bars(count), expected);
    }
    assert!(super::resource_sort_shows_usage(
        engine::insights::resource_ordering::ResourceSort::LoadsDescending
    ));
    assert!(super::resource_sort_shows_usage(
        engine::insights::resource_ordering::ResourceSort::LastObservedNewest
    ));
    assert!(!super::resource_sort_shows_usage(
        engine::insights::resource_ordering::ResourceSort::Name
    ));
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
    assert_eq!(
        super::resource_usage_label(&insights),
        "No recorded uses · Last 30 days"
    );
    insights.load_count = 1;
    assert_eq!(
        super::resource_usage_label(&insights),
        "1 recorded use · Last 30 days"
    );
    insights.last_observed_at_ms = Some(i64::MAX);
    assert_eq!(
        super::resource_usage_label(&insights),
        "Used just now · 1 recorded use · Last 30 days"
    );
}

#[test]
fn usage_summary_omits_period_and_handles_singular_use() {
    for window in [
        ActivityWindow::Days7,
        ActivityWindow::Days30,
        ActivityWindow::Days90,
        ActivityWindow::Lifetime,
    ] {
        let mut insights = ResourceInsightSummary::empty(window);
        insights.last_observed_at_ms = Some(i64::MAX);
        insights.load_count = 1;
        assert_eq!(
            resource_list_insight_label(&insights),
            "Used just now · 1 use"
        );
        insights.load_count = 4;
        assert_eq!(
            resource_list_insight_label(&insights),
            "Used just now · 4 uses"
        );
    }
}

#[test]
fn empty_usage_only_claims_no_uses_when_coverage_is_complete() {
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
    assert_eq!(resource_list_insight_label(&insights), "");
    insights.coverage.status = ActivityCoverageStatus::Complete;
    assert_eq!(resource_list_insight_label(&insights), "No observed uses");
}

#[test]
fn row_labels_carry_the_badge_and_one_line_description() {
    use engine::{
        ids::{Generation, LibraryId},
        queries::ResourcePageRequest,
        read_models::{ResourceListEntry, ResourcePage},
    };
    let row = |id: &str, available_harnesses| ResourceListEntry {
        id: desktop_app::test_id(id.to_owned()),
        name: id.to_owned(),
        description: "Review\n  changes".to_owned(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count: 1,
        tags: Vec::new(),
        available_harnesses,
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
        head: None,
        origin_summary: None,
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    page.harness_counts = vec![(HarnessId::ClaudeCode, 2), (HarnessId::Codex, 2)];
    page.entries = vec![
        row("gone", Vec::new()),
        row("present", vec![HarnessId::Codex]),
        row("everywhere", vec![HarnessId::ClaudeCode, HarnessId::Codex]),
    ];

    let labels = super::resource_row_labels(&page, None);
    let [gone, present, everywhere] = &*labels else {
        panic!("one label set per entry");
    };
    assert_eq!(gone.description, "Review changes");
    assert!(gone.installed_nowhere);
    assert_eq!(
        gone.accessible_label,
        "gone, Skill in the Library, not installed anywhere"
    );
    assert!(!present.installed_nowhere);
    assert_eq!(present.accessibility_id, "resource-present");
    // Which harnesses lack a Resource is not said on its row, by sight or by name.
    assert_eq!(present.accessible_label, "present, Skill in the Library");
    assert_eq!(
        everywhere.accessible_label,
        "everywhere, Skill in the Library"
    );
}

#[test]
fn rows_sharing_a_name_say_where_each_came_from() {
    use engine::{
        ids::{Generation, LibraryId},
        queries::ResourcePageRequest,
        read_models::{ResourceListEntry, ResourcePage},
    };
    let row = |id: &str, name: &str, origin: Option<&str>| ResourceListEntry {
        id: desktop_app::test_id(id.to_owned()),
        name: name.to_owned(),
        description: "Drive a browser".to_owned(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count: 1,
        tags: Vec::new(),
        available_harnesses: vec![HarnessId::ClaudeCode],
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
        head: None,
        origin_summary: origin.map(str::to_owned),
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    page.entries = vec![
        row("a", "agent-browser", Some("/work/one/skills")),
        row("b", "Agent-Browser", Some("/work/two/skills")),
        row("c", "unique", Some("/work/one/skills")),
    ];

    let labels = super::resource_row_labels(&page, None);
    let [first, second, unique] = &*labels else {
        panic!("one label set per entry");
    };
    assert_ne!(first.accessible_label, second.accessible_label);
    assert_eq!(
        first.accessible_label,
        "agent-browser, Skill in the Library, From /work/one/skills"
    );
    assert_eq!(first.description, "From /work/one/skills · Drive a browser");
    assert_eq!(
        second.description,
        "From /work/two/skills · Drive a browser"
    );
    assert_eq!(first.full_description, first.description);
    // A name that appears once needs no lead.
    assert_eq!(unique.description, "Drive a browser");
    assert_eq!(unique.accessible_label, "unique, Skill in the Library");
}

#[test]
fn rows_whose_every_copy_is_gone_are_installed_nowhere_in_the_library_lens() {
    use engine::queries::ResourceScope;
    let row = |source_count, available_harnesses| engine::read_models::ResourceListEntry {
        id: desktop_app::test_id("resource"),
        name: "Resource".into(),
        description: String::new(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count,
        tags: Vec::new(),
        available_harnesses,
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
        head: None,
        origin_summary: None,
    };
    let library = ResourceScope::User;
    assert!(super::resource_row_not_installed_anywhere(
        &row(1, Vec::new()),
        &library
    ));
    assert!(!super::resource_row_not_installed_anywhere(
        &row(1, vec![HarnessId::Codex]),
        &library
    ));
    assert!(
        !super::resource_row_not_installed_anywhere(&row(0, Vec::new()), &library),
        "a resource that never had a source is not flagged"
    );
    assert!(
        !super::resource_row_not_installed_anywhere(
            &row(1, Vec::new()),
            &ResourceScope::project("project")
        ),
        "a project lens does not see copies installed elsewhere"
    );
}

/// A Skill an enabled plugin loads is available in that harness though Kitling keeps no
/// copy, so its row does not say "Not installed anywhere".
#[test]
fn a_plugin_only_resource_is_not_installed_nowhere() {
    let row = engine::read_models::ResourceListEntry {
        id: desktop_app::test_id("resource"),
        name: "Resource".into(),
        description: String::new(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count: 1,
        tags: Vec::new(),
        available_harnesses: Vec::new(),
        plugin_harnesses: vec![HarnessId::ClaudeCode],
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Days30),
        head: None,
        origin_summary: None,
    };
    assert!(!super::resource_row_not_installed_anywhere(
        &row,
        &engine::queries::ResourceScope::User
    ));
}

/// The selection bar names the count, offers Select all while a shown row is out, and labels
/// Delete with the kind's noun ("resources" when kinds mix).
#[test]
fn the_selection_bar_counts_and_names_the_kind() {
    use super::{SelectionBarLabels, selection_bar_labels};
    use domain::resource::ResourceKind::{Agent, Skill};
    assert_eq!(
        selection_bar_labels(0, &[], 11, false),
        SelectionBarLabels {
            summary: "Select resources".to_owned(),
            select_all: Some("Select all 11".to_owned()),
            delete: "Delete".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(3, &[Skill, Skill, Skill], 11, false),
        SelectionBarLabels {
            summary: "3 selected".to_owned(),
            select_all: Some("Select all 11".to_owned()),
            delete: "Delete 3 skills".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(1, &[Skill], 1, true),
        SelectionBarLabels {
            summary: "1 selected".to_owned(),
            select_all: None,
            delete: "Delete 1 skill".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(2, &[Skill, Agent], 2, true).delete,
        "Delete 2 resources"
    );
}
