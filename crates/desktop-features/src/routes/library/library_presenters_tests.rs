use super::resource_list_insight_label;
use domain::harness::HarnessId;
use engine::insights::activity::{ActivityCoverageStatus, ActivityWindow, ResourceInsightSummary};

#[test]
fn kind_icon_hides_only_when_every_row_shares_one_kind() {
    use crate::routes::library::library_projection::KindFilter;
    assert!(super::rows_show_kind_icon(KindFilter::All));
    assert!(!super::rows_show_kind_icon(KindFilter::Skill));
    assert!(!super::rows_show_kind_icon(KindFilter::Command));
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
    assert!(super::resource_sort_uses_activity(
        engine::insights::resource_ordering::ResourceSort::LoadsDescending
    ));
    assert!(super::resource_sort_uses_activity(
        engine::insights::resource_ordering::ResourceSort::LastObservedNewest
    ));
    assert!(!super::resource_sort_uses_activity(
        engine::insights::resource_ordering::ResourceSort::Name
    ));
    let now = crate::features::relative_time::VERIFY_NOW_MS;
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
    assert_eq!(
        super::resource_usage_label(&insights, now),
        "No recorded uses (Last 30 days)"
    );
    insights.load_count = 1;
    assert_eq!(
        super::resource_usage_label(&insights, now),
        "1 recorded use (Last 30 days)"
    );
    insights.last_observed_at_ms = Some(i64::MAX);
    assert_eq!(
        super::resource_usage_label(&insights, now),
        "Used just now, 1 recorded use (Last 30 days)"
    );
}

#[test]
fn usage_summary_omits_period_and_handles_singular_use() {
    let now = crate::features::relative_time::VERIFY_NOW_MS;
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
            resource_list_insight_label(&insights, now),
            "Used just now, 1 use"
        );
        insights.load_count = 4;
        assert_eq!(
            resource_list_insight_label(&insights, now),
            "Used just now, 4 uses"
        );
    }
}

#[test]
fn recency_uses_the_supplied_clock_and_keeps_hours_below_two_days() {
    let now = crate::features::relative_time::VERIFY_NOW_MS;
    let hour_ms = 60 * 60 * 1_000;
    for (hours_ago, expected) in [
        (0, "Used just now"),
        (24, "Used 24h ago"),
        (36, "Used 36h ago"),
        (48, "Used 2d ago"),
    ] {
        let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
        insights.last_observed_at_ms = Some(now - hours_ago * hour_ms);
        assert_eq!(
            resource_list_insight_label(&insights, now),
            expected,
            "{hours_ago}h ago"
        );
    }
}

#[test]
fn empty_usage_only_claims_no_uses_when_coverage_is_complete() {
    let now = crate::features::relative_time::VERIFY_NOW_MS;
    let mut insights = ResourceInsightSummary::empty(ActivityWindow::Days30);
    assert_eq!(resource_list_insight_label(&insights, now), "");
    insights.coverage.status = ActivityCoverageStatus::Complete;
    assert_eq!(
        resource_list_insight_label(&insights, now),
        "No observed uses"
    );
}

#[test]
fn row_labels_carry_the_badge_and_one_line_description() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = |id: &str, available_harnesses| ResourceListEntry {
        description: "Review\n  changes".to_owned(),
        source_count: 1,
        available_harnesses,
        ..test_list_entry(id)
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let page = test_resource_page(
        &request,
        vec![
            row("gone", Vec::new()),
            row("present", vec![HarnessId::Codex]),
            row("everywhere", vec![HarnessId::ClaudeCode, HarnessId::Codex]),
        ],
    );

    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None);
    let labels = (0..rows.len())
        .filter_map(|index| rows.get(index).cloned())
        .collect::<Vec<_>>();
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
fn an_off_row_keeps_its_description_clean_and_announces_off() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = ResourceListEntry {
        name: "Docs Writer".to_owned(),
        description: "Drafts documentation.".to_owned(),
        kind: domain::resource::ResourceKind::Agent,
        source_count: 1,
        off: true,
        ..test_list_entry("docs")
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let page = test_resource_page(&request, vec![row]);

    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None);
    let labels = (0..rows.len())
        .filter_map(|index| rows.get(index).cloned())
        .collect::<Vec<_>>();
    let [off] = &*labels else {
        panic!("one label set per entry");
    };
    assert!(off.off);
    assert!(
        !off.installed_nowhere,
        "an Off row is in no harness on purpose, so it isn't flagged"
    );
    assert_eq!(off.description, "Drafts documentation.");
    assert_eq!(off.full_description, "Drafts documentation.");
    assert_eq!(
        off.accessible_label,
        "Docs Writer, Agent in the Library, Off"
    );
}

#[test]
fn an_edited_row_says_where_it_was_edited() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{
        queries::ResourcePageRequest,
        read_models::{EditedIn, ResourceListEntry},
    };
    const NOW: i64 = 1_000_000_000;
    let row = |id: &str, edited_in| ResourceListEntry {
        description: "Reviews code.".to_owned(),
        source_count: 1,
        available_harnesses: vec![HarnessId::ClaudeCode],
        edited_in,
        ..test_list_entry(id)
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let page = test_resource_page(
        &request,
        vec![
            row(
                "edited",
                Some(EditedIn {
                    harness: HarnessId::ClaudeCode,
                    at_ms: NOW - 10_000,
                }),
            ),
            row(
                "later",
                Some(EditedIn {
                    harness: HarnessId::Codex,
                    at_ms: NOW - 3 * 60 * 60_000,
                }),
            ),
            row("plain", None),
        ],
    );

    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, NOW, None);
    let labels = (0..rows.len())
        .filter_map(|index| rows.get(index).cloned())
        .collect::<Vec<_>>();
    let [edited, later, plain] = &*labels else {
        panic!("one label set per entry");
    };
    assert_eq!(
        edited.edit_lead.as_deref(),
        Some("Edited in Claude Code just now")
    );
    assert_eq!(edited.description, "Reviews code.");
    assert_eq!(
        edited.full_description,
        "Edited in Claude Code just now. Reviews code."
    );
    assert_eq!(
        edited.accessible_label,
        "edited, Skill in the Library, Edited in Claude Code just now"
    );
    assert_eq!(
        later.edit_lead.as_deref(),
        Some("Edited in Codex 3 hours ago")
    );
    assert_eq!(plain.edit_lead, None);
}

#[test]
fn a_row_shows_its_full_name_only_when_nothing_else_it_shows_matched() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = |name: &str, plugin: Option<&str>| ResourceListEntry {
        description: "Makes agents".to_owned(),
        plugin: plugin.map(str::to_owned),
        ..test_list_entry(name)
    };
    let labels = |query: &str, row: ResourceListEntry| {
        let page = test_resource_page(&ResourcePageRequest::new(0, 25, query, None), vec![row]);
        super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None)
            .get(0)
            .cloned()
            .unwrap_or_else(|| panic!("one row"))
    };
    let creator = || row("agent-creator", Some("plugin-dev"));
    for (query, shown) in [
        ("", false),
        ("agent", false),
        ("plugin-dev", false),
        ("plugin-dev-agent", true),
        ("/plugin-dev:agent-creator", true),
        ("makes", false),
    ] {
        let labels = labels(query, creator());
        assert_eq!(labels.found_by_full_name, shown, "{query}");
        assert_eq!(
            labels.full_name.as_deref(),
            Some("plugin-dev-agent-creator")
        );
    }
    assert_eq!(labels("", row("deploy", None)).full_name, None);
}

#[test]
fn a_taken_name_says_so_unless_the_row_is_off() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = |off, name_taken_in| ResourceListEntry {
        off,
        name_taken_in,
        ..test_list_entry("explorer")
    };
    let page = test_resource_page(
        &ResourcePageRequest::new(0, 25, "", None),
        vec![
            row(false, vec![HarnessId::Cursor]),
            row(false, vec![HarnessId::Codex, HarnessId::Cursor]),
            row(true, vec![HarnessId::Cursor]),
            row(false, Vec::new()),
        ],
    );
    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None);
    let problems = (0..rows.len())
        .filter_map(|index| rows.get(index))
        .map(|labels| labels.problem.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        problems,
        [
            Some("Cursor has something else with this name"),
            Some("Codex and Cursor have something else with this name"),
            None,
            None
        ]
    );
    assert!(rows.get(0).is_some_and(|labels| {
        labels
            .accessible_label
            .ends_with(", Cursor has something else with this name")
    }));
}

#[test]
fn the_plugin_a_row_shows_tells_two_of_one_name_apart() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = |id: &str, plugin: &str| ResourceListEntry {
        name: "code-reviewer".to_owned(),
        description: "Reviews code".to_owned(),
        plugin: Some(plugin.to_owned()),
        ..test_list_entry(id)
    };
    let page = test_resource_page(
        &ResourcePageRequest::new(0, 25, "", None),
        vec![row("a", "feature-dev"), row("b", "pr-review-toolkit")],
    );
    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None);
    for index in 0..2 {
        assert_eq!(
            rows.get(index).map(|labels| labels.description.as_ref()),
            Some("Reviews code")
        );
    }
}

#[test]
fn rows_sharing_a_name_say_where_each_came_from() {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::{queries::ResourcePageRequest, read_models::ResourceListEntry};
    let row = |id: &str, name: &str, origin: Option<&str>| ResourceListEntry {
        name: name.to_owned(),
        description: "Drive a browser".to_owned(),
        source_count: 1,
        available_harnesses: vec![HarnessId::ClaudeCode],
        origin_summary: origin.map(str::to_owned),
        ..test_list_entry(id)
    };
    let request = ResourcePageRequest::new(0, 10, "", None);
    let page = test_resource_page(
        &request,
        vec![
            row("a", "agent-browser", Some("/work/one/skills")),
            row("b", "Agent-Browser", Some("/work/two/skills")),
            row("c", "unique", Some("/work/one/skills")),
            ResourceListEntry {
                slug: domain::identifiers::ResourceSlug::try_new("agent-browser-2".to_owned())
                    .unwrap_or_else(|error| panic!("{error}")),
                ..row("d", "agent-browser", None)
            },
        ],
    );

    let rows = super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None);
    let labels = (0..rows.len())
        .filter_map(|index| rows.get(index).cloned())
        .collect::<Vec<_>>();
    let [first, second, unique, own] = &*labels else {
        panic!("one label set per entry");
    };
    assert_ne!(first.accessible_label, second.accessible_label);
    assert_eq!(
        first.accessible_label,
        "agent-browser, Skill in the Library, From /work/one/skills"
    );
    assert_eq!(first.description, "From /work/one/skills. Drive a browser");
    assert_eq!(second.description, "From /work/two/skills. Drive a browser");
    assert_eq!(first.full_description, first.description);
    // A name that appears once needs no lead.
    assert_eq!(unique.description, "Drive a browser");
    assert_eq!(unique.accessible_label, "unique, Skill in the Library");
    // One with no folder of its own says the identifier harnesses call it by, never its id.
    assert_eq!(
        own.description,
        "Identifier agent-browser-2. Drive a browser"
    );
}

#[test]
fn rows_whose_every_copy_is_gone_are_installed_nowhere_in_the_library_lens() {
    use engine::queries::ResourceScope;
    let row = |source_count, available_harnesses| engine::read_models::ResourceListEntry {
        name: "Resource".into(),
        source_count,
        available_harnesses,
        ..desktop_app::resource_test_support::test_list_entry("resource")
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

#[test]
fn a_plugin_only_resource_is_not_installed_nowhere() {
    let row = engine::read_models::ResourceListEntry {
        name: "Resource".into(),
        source_count: 1,
        plugin_harnesses: vec![HarnessId::ClaudeCode],
        ..desktop_app::resource_test_support::test_list_entry("resource")
    };
    assert!(!super::resource_row_not_installed_anywhere(
        &row,
        &engine::queries::ResourceScope::User
    ));
}

#[test]
fn the_selection_bar_counts_and_names_the_kind() {
    use super::{SelectionBarLabels, selection_bar_labels};
    use domain::resource::ResourceKind::{Agent, Skill};
    assert_eq!(
        selection_bar_labels(0, &[], 11, false),
        SelectionBarLabels {
            summary: "Select resources".to_owned(),
            select_all: Some("Select all 11".to_owned()),
            turn_off: None,
            delete: "Delete".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(3, &[(Skill, false); 3], 11, false),
        SelectionBarLabels {
            summary: "3 selected".to_owned(),
            select_all: Some("Select all 11".to_owned()),
            turn_off: Some("Turn off".to_owned()),
            delete: "Delete 3 skills".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(1, &[(Skill, false)], 1, true),
        SelectionBarLabels {
            summary: "1 selected".to_owned(),
            select_all: None,
            turn_off: Some("Turn off".to_owned()),
            delete: "Delete 1 skill".to_owned(),
        }
    );
    assert_eq!(
        selection_bar_labels(2, &[(Skill, false), (Agent, false)], 2, true).delete,
        "Delete 2 resources"
    );
}

#[test]
fn the_selection_bar_turns_off_all_but_instructions() {
    use super::selection_bar_labels;
    use domain::resource::ResourceKind::{Agent, Instruction, Skill};
    let turn_off = |members: &[(domain::resource::ResourceKind, bool)]| {
        selection_bar_labels(members.len(), members, 11, false).turn_off
    };
    assert_eq!(
        turn_off(&[(Skill, false), (Agent, false), (Instruction, false)]).as_deref(),
        Some("Turn off 2")
    );
    assert_eq!(turn_off(&[(Instruction, false)]), None);
    assert_eq!(
        turn_off(&[(Skill, true), (Agent, true)]).as_deref(),
        Some("Turn on")
    );
    assert_eq!(
        turn_off(&[(Skill, true), (Instruction, false)]).as_deref(),
        Some("Turn on 1")
    );
    assert_eq!(
        turn_off(&[(Skill, true), (Agent, false)]).as_deref(),
        Some("Turn off"),
        "one still on: Turn off"
    );
}

#[test]
fn a_count_uses_the_pages_noun() {
    use super::kind_count_label;
    use crate::routes::library::library_projection::KindFilter;
    assert_eq!(kind_count_label(KindFilter::Skill, 128), "128 skills");
    assert_eq!(kind_count_label(KindFilter::Agent, 1), "1 agent");
    assert_eq!(kind_count_label(KindFilter::Command, 0), "0 commands");
    assert_eq!(kind_count_label(KindFilter::All, 2), "2 resources");
}

/// An empty page says Finish setup only when it is empty because Setup is not confirmed, and
/// that the Library stays in Kitling while no harness is chosen; a page with anything on it, or
/// once harnesses get the Library, says nothing about Setup.
#[test]
fn an_empty_page_says_where_setup_is() {
    use super::{SetupEmptyState, setup_empty_state};
    use desktop_app::setup_stage::SetupStage::{Delivering, LibraryOnly, NotSetUp};
    use domain::resource::ResourceKind::{Agent, Command, Instruction, Skill};
    // (stage, page kind, page empty, on a Project page) => state
    for ((stage, kind, empty, project), state) in [
        (
            (NotSetUp, Some(Skill), true, false),
            Some(SetupEmptyState::FinishSetup {
                new_kind: Some(Skill),
            }),
        ),
        (
            (NotSetUp, Some(Agent), true, false),
            Some(SetupEmptyState::FinishSetup {
                new_kind: Some(Agent),
            }),
        ),
        (
            (NotSetUp, Some(Command), true, false),
            Some(SetupEmptyState::FinishSetup {
                new_kind: Some(Command),
            }),
        ),
        (
            (NotSetUp, None, true, true),
            Some(SetupEmptyState::FinishSetup { new_kind: None }),
        ),
        (
            (LibraryOnly, Some(Skill), true, false),
            Some(SetupEmptyState::LibraryOnly { kind: Skill }),
        ),
        (
            (LibraryOnly, Some(Command), true, false),
            Some(SetupEmptyState::LibraryOnly { kind: Command }),
        ),
        ((LibraryOnly, None, true, true), None),
        ((Delivering, Some(Skill), true, false), None),
        ((Delivering, None, true, true), None),
        ((NotSetUp, Some(Skill), false, false), None),
        ((LibraryOnly, Some(Skill), false, false), None),
        ((NotSetUp, None, false, true), None),
        // The Instructions kind is not filled from the harnesses here.
        ((NotSetUp, None, true, false), None),
        ((NotSetUp, Some(Instruction), true, false), None),
    ] {
        assert_eq!(
            setup_empty_state(stage, kind, empty, project),
            state,
            "{stage:?}, {kind:?}, empty {empty}, project {project}"
        );
    }

    let finish = SetupEmptyState::FinishSetup {
        new_kind: Some(Skill),
    };
    assert_eq!(
        (finish.title(), finish.description()),
        (
            "Choose your AI harnesses".to_owned(),
            "Kitling brings in your skills, agents and instructions from them.".to_owned()
        )
    );
    for (kind, title, description) in [
        (
            Skill,
            "No skills yet",
            "Skills you create or install stay in your Library until you choose an AI harness.",
        ),
        (
            Agent,
            "No agents yet",
            "Agents you create or install stay in your Library until you choose an AI harness.",
        ),
        (
            Command,
            "No commands yet",
            "Commands you create or install stay in your Library until you choose an AI harness.",
        ),
    ] {
        let state = SetupEmptyState::LibraryOnly { kind };
        assert_eq!(
            (state.title(), state.description()),
            (title.to_owned(), description.to_owned())
        );
    }
    assert_eq!(super::new_kind_label(Agent), "New agent");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table of every reason and its ways on"
)]
fn a_row_says_what_is_in_its_place_and_offers_the_way_on() {
    use super::{RowFix, row_fixes};
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    use engine::mutations::LibraryMutation;
    use engine::queries::ResourcePageRequest;
    use engine::read_models::{
        CopyVersion, NameClash, OtherResource, ResourceListEntry, TakenCopy, TakenCopyReason,
    };
    let clash = |reason, can_use: Option<bool>| NameClash {
        harnesses: vec![HarnessId::Codex, HarnessId::Cursor],
        copy: TakenCopy {
            target_ids: vec!["codex:user:user".into(), "cursor:user:user".into()],
            path: "~/.agents/skills/explorer".into(),
            reason,
            version: can_use.map(|can_use| CopyVersion {
                digest: "sha256:theirs".into(),
                edited_at_ms: None,
                library_changed_at_ms: None,
                can_use,
            }),
        },
    };
    let taken = |can_use| {
        clash(
            TakenCopyReason::NameTaken {
                path: "~/.agents/skills/explorer".into(),
            },
            Some(can_use),
        )
    };
    let other = |is_duplicate| {
        clash(
            TakenCopyReason::NameInUse(OtherResource {
                resource_id: desktop_app::test_id("old"),
                name: "tools-explorer".into(),
                kind: domain::resource::ResourceKind::Skill,
                is_duplicate,
            }),
            None,
        )
    };
    let unreadable = clash(TakenCopyReason::Unreadable("its frontmatter".into()), None);
    let row = |name_clashes| ResourceListEntry {
        name_taken_in: vec![HarnessId::Codex, HarnessId::Cursor],
        name_clashes,
        head: Some(engine::read_models::ListedHead {
            revision_id: domain::identifiers::RevisionId::try_new(format!(
                "sha256:{}",
                "a".repeat(64)
            ))
            .unwrap_or_else(|error| panic!("{error}")),
            bundle_digest: domain::identifiers::BundleDigest::try_new(format!(
                "sha256:{}",
                "b".repeat(64)
            ))
            .unwrap_or_else(|error| panic!("{error}")),
        }),
        ..test_list_entry("explorer")
    };
    let said = |row: &ResourceListEntry| {
        let page = test_resource_page(
            &ResourcePageRequest::new(0, 25, "", None),
            vec![row.clone()],
        );
        super::resource_row_labels(&std::sync::Arc::new(page), None, 0, None)
            .get(0)
            .and_then(|labels| labels.problem.clone())
            .map(String::from)
    };
    let labels =
        |row: &ResourceListEntry| row_fixes(row).iter().map(RowFix::label).collect::<Vec<_>>();
    for (clashes, reason, fixes) in [
        (
            vec![taken(true)],
            "Codex and Cursor have a different version",
            vec!["Use theirs", "Use mine"],
        ),
        (
            vec![taken(false)],
            "Codex and Cursor have a different version",
            vec!["Use mine"],
        ),
        (
            vec![other(true)],
            "Codex and Cursor have the same skill as “tools-explorer”",
            vec!["Delete duplicate"],
        ),
        (
            vec![other(false)],
            "Codex and Cursor have the skill “tools-explorer” in its place",
            vec!["Review"],
        ),
        (
            vec![unreadable],
            "Codex and Cursor have something else with this name",
            vec!["Review"],
        ),
        (
            vec![taken(true), other(true)],
            "2 different things have this name",
            vec!["Review"],
        ),
        (
            Vec::new(),
            "Codex and Cursor have something else with this name",
            vec!["Review"],
        ),
    ] {
        let row = row(clashes);
        assert_eq!(said(&row).as_deref(), Some(reason));
        assert_eq!(labels(&row), fixes, "{reason}");
    }

    let row = row(vec![taken(true)]);
    let mutations = row_fixes(&row)
        .into_iter()
        .filter_map(|fix| match fix {
            RowFix::Use { mutation, .. } => Some(*mutation),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        matches!(
            mutations.as_slice(),
            [
                LibraryMutation::UseHarnessCopy { target_id, digest, .. },
                LibraryMutation::SyncCopies { target_ids, .. },
            ] if target_id == "codex:user:user" && digest == "sha256:theirs" && target_ids.len() == 2
        ),
        "{mutations:?}"
    );
}
