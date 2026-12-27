use super::*;
use crate::routes::usage::usage_presenters::tests::{overview, overview_with_candidates, row};
use crate::routes::usage::usage_presenters::{UsageHistory, usage_page};
use domain::resource::ResourceKind;
use engine::insights::usage_overview::HeldBack;

const DAY: i64 = 24 * 60 * 60 * 1_000;
const NOW: i64 = 400 * DAY;

fn summary_of(overview: &UsageOverview) -> Summary {
    usage_page(overview, &UsageHistory::Read, NOW)
        .summary
        .unwrap_or_else(|| panic!("usage can be judged, so the page summarises it"))
}

fn fixes(summary: &Summary) -> Vec<(FixOpen, &str, Option<&str>, &str)> {
    summary
        .fixes
        .iter()
        .map(|fix| {
            (
                fix.open.clone(),
                fix.title.as_str(),
                fix.saves.as_deref(),
                fix.action.as_str(),
            )
        })
        .collect()
}

#[test]
fn a_fix_saves_nothing_known_while_only_the_cost_of_a_use_is() {
    let mut overview = overview_with_candidates();
    for row in overview.candidates.iter_mut().chain(&mut overview.listed) {
        row.idle_tokens = 0;
        row.per_use_tokens = Some(6_200);
    }
    let summary = summary_of(&overview);
    let saves: Vec<_> = summary.fixes.iter().map(|fix| fix.saves.clone()).collect();
    assert_eq!(saves, [None, None]);
}

#[test]
fn fixes_lead_with_the_largest_saving() {
    let summary = summary_of(&overview_with_candidates());
    assert_eq!(
        fixes(&summary),
        [
            (
                FixOpen::Review(Review::Unused),
                "3 resources went unused",
                Some("Saves up to 1.6k tokens / session"),
                "Review 3"
            ),
            (
                FixOpen::Review(Review::Copies),
                "1 unused copy of one you use",
                Some("Saves up to 90 tokens / session"),
                "Review 1"
            ),
        ]
    );
    let copies = summary
        .group(Review::Copies)
        .unwrap_or_else(|| panic!("the copies fix opens its list"));
    assert_eq!(copies.title, "Unused copies (1)");
    assert_eq!(
        copies
            .rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["review"]
    );
}

#[test]
fn a_long_instruction_opens_in_the_editor() {
    let mut overview = overview_with_candidates();
    let mut long = row("AGENTS.md", ResourceKind::Instruction, 900, None);
    long.instruction_lines = Some(264);
    let mut short = row("RULES.md", ResourceKind::Instruction, 300, None);
    short.instruction_lines = Some(120);
    overview.instructions.extend([long.clone(), short]);
    let summary = summary_of(&overview);
    let last = summary
        .fixes
        .last()
        .unwrap_or_else(|| panic!("there are fixes"));
    assert_eq!(
        (
            last.open.clone(),
            last.title.as_str(),
            last.note.as_deref(),
            last.saves.as_deref(),
            last.action.as_str()
        ),
        (
            FixOpen::Edit(long.resource_id),
            "AGENTS.md is over 200 lines",
            Some("264 lines"),
            None,
            "Edit AGENTS.md"
        )
    );
    assert_eq!(
        summary
            .fixes
            .iter()
            .filter(|fix| matches!(fix.open, FixOpen::Edit(_)))
            .count(),
        1,
        "only the one over the guidance"
    );
}

#[test]
fn what_still_loads_while_off_is_a_fix_of_its_own() {
    let mut overview = overview();
    let mut off = row("old-skill", ResourceKind::Skill, 700, None);
    off.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    let mut unread = row("unread-skill", ResourceKind::Skill, 50, None);
    unread.verdict = UsageVerdict::HeldBack(HeldBack::HistoryUnread);
    overview.listed.extend([off, unread]);
    overview.listed_counts.not_judged.off = 1;
    overview.listed_counts.not_judged.history_unread = 1;

    let summary = summary_of(&overview);
    assert_eq!(
        fixes(&summary),
        [(
            FixOpen::Review(Review::StillLoading),
            "1 you turned off still load",
            Some("Saves up to 700 tokens / session"),
            "Review 1"
        )]
    );
}

#[test]
fn low_evidence_rows_are_left_out_of_unused_and_counted() {
    let mut overview = overview_with_candidates();
    let mut thin = row("rarely-offered", ResourceKind::Skill, 2_400, None);
    thin.verdict =
        UsageVerdict::Candidate(engine::insights::usage_overview::DeletionCandidate::NeverUsed);
    if let Some(report) = thin.evidence.harnesses.first_mut()
        && let engine::insights::usage_overview::HarnessReport::Reported {
            loads,
            sessions,
            offered,
            ..
        } = &mut report.report
    {
        *loads = 0;
        *sessions = 1;
        offered.sessions = 1;
    }
    overview.candidates.push(thin);
    overview.candidate_count = overview.candidates.len();

    let summary = summary_of(&overview);
    let unused = summary
        .group(Review::Unused)
        .unwrap_or_else(|| panic!("confident unused rows remain"));
    assert_eq!(unused.rows.len(), 3);
    assert!(
        unused.rows.iter().all(|row| row.name != "rarely-offered"),
        "low-evidence row must be excluded from Unused"
    );
    assert_eq!(summary.fixes[0].title, "3 resources went unused");
    assert_eq!(
        summary.fixes[0].note.as_deref(),
        Some("1 more had too few sessions to judge")
    );
    assert_eq!(
        unused.explainer.as_deref(),
        Some(
            "The model never reached for these, and you didn’t ask for them. Decide whether \
             each still has a purpose. 1 more had too few sessions to judge."
        )
    );
}

#[test]
fn a_capped_unused_list_says_above_its_filters_how_many_it_shows() {
    let mut overview = overview_with_candidates();
    overview.candidate_count = 240;
    let summary = summary_of(&overview);
    let unused = summary
        .group(Review::Unused)
        .unwrap_or_else(|| panic!("there are unused rows"));
    assert_eq!(summary.fixes[0].note, None);
    assert_eq!(
        unused.explainer.as_deref(),
        Some(
            "The model never reached for these, and you didn’t ask for them. Decide whether \
             each still has a purpose. Showing the largest 3 of 240."
        )
    );
    assert_eq!(unused.capped, None, "said once, above the list");
}

#[test]
fn what_was_used_shows_most_used_first_with_its_trend() {
    let mut overview = overview();
    overview.listed[1].verdict = UsageVerdict::Used {
        loads: 30,
        days: 30,
        last_at_ms: NOW,
    };
    overview.listed[1].load_buckets = vec![0, 2, 4, 0, 1, 0, 0, 4];
    overview.listed[0].load_buckets.clear();
    let used = summary_of(&overview)
        .used
        .unwrap_or_else(|| panic!("two rows were used"));
    assert_eq!(used.heading, "Used in the last 30 days");
    assert_eq!(
        used.rows
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["deploy", "review"]
    );
    assert_eq!(
        used.rows[0].trend,
        [0., 0.5, 1., 0., 0.25, 0., 0., 1.],
        "each slice as a share of the busiest"
    );
    assert_eq!(used.rows[0].startup, "80");
    assert_eq!(used.rows[0].per_use.as_deref(), Some("6,200"));
    assert!(used.rows[1].trend.is_empty(), "no timed loads, no trend");
}

fn used(name: &str, kind: ResourceKind, idle: u64, loads: u64) -> UsageRow {
    let mut used = row(name, kind, idle, Some(300));
    used.verdict = UsageVerdict::Used {
        loads,
        days: loads,
        last_at_ms: NOW,
    };
    used
}

fn names(table: &UsedSection, places: Vec<usize>) -> Vec<&str> {
    places
        .into_iter()
        .map(|place| table.rows[place].name.as_str())
        .collect()
}

#[test]
fn the_used_table_counts_sorts_and_filters_its_rows() {
    let mut overview = overview();
    overview.listed = vec![
        used("often", ResourceKind::Skill, 40, 30),
        used("costly", ResourceKind::Skill, 900, 2),
        used("middle", ResourceKind::Skill, 200, 9),
    ];
    overview.listed_counts.used = 300;
    let table = summary_of(&overview)
        .used
        .unwrap_or_else(|| panic!("three rows were used"));
    assert_eq!(
        table.count, "3",
        "the rows it holds, not a count it can't show"
    );
    assert_eq!(
        names(&table, table.shown(UsedSort::MostUsed, None)),
        ["often", "middle", "costly"]
    );
    assert_eq!(
        names(&table, table.shown(UsedSort::CostAtStart, None)),
        ["costly", "middle", "often"]
    );
    assert!(!table.mixed_kinds(), "one kind: no filter, no Kind column");

    overview
        .listed
        .push(used("helper", ResourceKind::Agent, 60, 1));
    let table = summary_of(&overview)
        .used
        .unwrap_or_else(|| panic!("four rows were used"));
    assert_eq!(
        table
            .kinds
            .iter()
            .map(|filter| filter.label.as_str())
            .collect::<Vec<_>>(),
        ["All 4", "Skills 3", "Agents 1"]
    );
    assert_eq!(
        names(
            &table,
            table.shown(UsedSort::MostUsed, Some(ResourceKind::Agent))
        ),
        ["helper"]
    );
}

#[test]
fn a_used_rows_name_says_its_units_and_trend() {
    let mut overview = overview();
    let mut fading = used("review", ResourceKind::Skill, 80, 4);
    fading.load_buckets = vec![2, 2, 0, 0];
    overview.listed = vec![fading, used("unsized", ResourceKind::Skill, 0, 2)];
    let table = summary_of(&overview)
        .used
        .unwrap_or_else(|| panic!("two rows were used"));
    let review = &table.rows[0];
    assert_eq!(
        (review.how_often.as_str(), review.startup.as_str()),
        ("4 times", "80")
    );
    assert_eq!(
        review.label,
        "review, Skill, Used 4 times, fading, 80 tokens at start, 300 per use"
    );
    let unsized_row = &table.rows[1];
    assert_eq!(unsized_row.startup, UNKNOWN_SIZE);
    assert!(
        unsized_row.label.contains("size at start unknown"),
        "{}",
        unsized_row.label
    );
}

#[test]
fn nothing_is_summarised_while_sessions_are_read() {
    let page = usage_page(&overview_with_candidates(), &UsageHistory::reading(), NOW);
    assert_eq!(page.summary, None);
}
