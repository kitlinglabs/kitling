use super::*;
use domain::lineage::Precondition;
use engine::insights::usage_overview::{
    HarnessUsageReport, HeldBackCounts, ListedCounts, OfferGrade, OfferedSessions, ResourceOrigin,
};

const DAY: i64 = 24 * 60 * 60 * 1_000;
const NOW: i64 = 400 * DAY;

pub(crate) fn context(harness: HarnessId, support: UsageSupport, sessions: u64) -> HarnessContext {
    HarnessContext {
        harness,
        support,
        coverage: ActivityCoverageStatus::Complete,
        sessions: (support == UsageSupport::Supported).then_some(sessions),
        idle_tokens: 4_180,
        instruction_tokens: 2_400,
        skill_tokens: 1_700,
        agent_tokens: 80,
        idle_tokens_at_window_start: None,
        listing_budget: None,
        records_offered_skills: false,
    }
}

pub(crate) fn row(name: &str, kind: ResourceKind, idle: u64, per_use: Option<u64>) -> UsageRow {
    UsageRow {
        resource_id: desktop_app::test_id(format!(
            "resource:{}",
            name.to_lowercase().replace('.', "-")
        )),
        name: name.to_owned(),
        kind,
        origin: ResourceOrigin::Local,
        precondition: Precondition::Head(desktop_app::test_id("revision:1")),
        idle_tokens: idle,
        idle_context_tokens: 4_180,
        per_use_tokens: per_use,
        load_buckets: vec![0, 0, 1, 0, 1, 1, 0, 1],
        instruction_lines: None,
        verdict: UsageVerdict::Used {
            loads: 4,
            last_at_ms: NOW - DAY,
        },
        evidence: UsageEvidence {
            harnesses: vec![reported(HarnessId::ClaudeCode, 4, 140)],
        },
    }
}

const fn reported(harness: HarnessId, loads: u64, sessions: u64) -> HarnessUsageReport {
    HarnessUsageReport {
        harness,
        report: HarnessReport::Reported {
            loads,
            sessions,
            coverage: ActivityCoverageStatus::Complete,
            offered: OfferedSessions {
                grade: OfferGrade::Recorded,
                sessions,
            },
        },
    }
}

const fn inferred(
    harness: HarnessId,
    sessions: u64,
    offered: u64,
    coverage: ActivityCoverageStatus,
) -> HarnessUsageReport {
    HarnessUsageReport {
        harness,
        report: HarnessReport::Reported {
            loads: 0,
            sessions,
            coverage,
            offered: OfferedSessions {
                grade: OfferGrade::Inferred,
                sessions: offered,
            },
        },
    }
}

pub(crate) fn overview() -> UsageOverview {
    let mut instruction = row("CLAUDE.md", ResourceKind::Instruction, 2_400, Some(2_400));
    instruction.evidence.harnesses = vec![reported(HarnessId::ClaudeCode, 140, 140)];
    UsageOverview {
        window: ActivityWindow::Days30,
        harnesses: vec![
            context(HarnessId::ClaudeCode, UsageSupport::Supported, 140),
            context(HarnessId::Cursor, UsageSupport::Unsupported, 0),
        ],
        candidates: Vec::new(),
        candidate_count: 0,
        used_count: 3,
        used_often_count: 1,
        held_back: HeldBackCounts::default(),
        instructions: vec![instruction],
        listed: vec![
            row("review", ResourceKind::Skill, 120, Some(900)),
            row("deploy", ResourceKind::Agent, 80, Some(6_200)),
        ],
        listed_counts: ListedCounts {
            used: 2,
            not_used: 0,
            likely_unused: 0,
            not_judged: HeldBackCounts::default(),
        },
    }
}

#[test]
fn numbers_group_thousands_then_go_compact_from_100k() {
    for (count, expected) in [
        (0, "0"),
        (999, "999"),
        (4_180, "4,180"),
        (99_999, "99,999"),
        (100_000, "100k"),
        (289_400, "289k"),
        (289_500, "290k"),
        (999_499, "999k"),
        (999_500, "1M"),
        (1_240_000, "1.2M"),
        (12_000_000, "12M"),
    ] {
        assert_eq!(token_count(count), expected, "{count}");
    }
    assert_eq!(tokens_label(1), "1 token");
    assert_eq!(tokens_label(4_180), "4,180 tokens");
}

#[test]
fn periods_have_short_labels() {
    assert_eq!(PERIODS.map(period_label), ["7 days", "30 days", "90 days"]);
    assert_eq!(DEFAULT_PERIOD, ActivityWindow::Days30);
}

#[test]
fn the_change_line_needs_a_baseline_and_says_it_in_words() {
    let change = |now, start, period| {
        change_line(now, start, period)
            .map(|change| (change.label, change.description, change.direction))
    };
    assert_eq!(change(4_000, None, ActivityWindow::Days30), None);
    assert_eq!(
        change(4_000, Some(4_180), ActivityWindow::Days30),
        Some((
            "↓ 180".to_owned(),
            "180 fewer tokens than 30 days ago".to_owned(),
            ChangeDirection::Fewer
        ))
    );
    assert_eq!(
        change(4_040, Some(4_000), ActivityWindow::Days7),
        Some((
            "↑ 40".to_owned(),
            "40 more tokens than 7 days ago".to_owned(),
            ChangeDirection::More
        ))
    );
    assert_eq!(
        change(4_000, Some(4_000), ActivityWindow::Days90),
        Some((
            "No change".to_owned(),
            "No change since 90 days ago".to_owned(),
            ChangeDirection::Same
        ))
    );
    assert_eq!(
        change(1, Some(2), ActivityWindow::Lifetime),
        Some((
            "↓ 1".to_owned(),
            "1 fewer token than when Kitling started keeping history".to_owned(),
            ChangeDirection::Fewer
        ))
    );
    assert_eq!(
        change(400_000, Some(100_000), ActivityWindow::Days30).map(|change| change.0),
        Some("↑ 300k".to_owned())
    );
}

#[test]
fn the_skill_list_meter_warns_from_85_percent() {
    let meter = |used_chars| {
        listing_meter(ListingBudget {
            used_chars,
            limit_chars: 1_000,
        })
    };
    assert_eq!(meter(920).label, "92% full");
    assert!(meter(920).warning);
    assert!(meter(850).warning);
    assert!(!meter(844).warning);
    assert!((meter(500).fraction - 0.5).abs() < f32::EPSILON);
    assert!(
        (meter(1_500).fraction - 1.).abs() < f32::EPSILON,
        "a full bar"
    );
    assert_eq!(meter(1_500).label, "150% full");
}

#[test]
fn every_verdict_has_words() {
    let label = |verdict| verdict_label(&verdict, NOW);
    assert_eq!(
        label(UsageVerdict::Used {
            loads: 1,
            last_at_ms: NOW
        }),
        "Used once"
    );
    assert_eq!(
        label(UsageVerdict::Used {
            loads: 1_200,
            last_at_ms: NOW
        }),
        "Used 1,200 times"
    );
    assert_eq!(
        label(UsageVerdict::Candidate(DeletionCandidate::NeverUsed)),
        "Never used"
    );
    for (at_ms, expected) in [
        (NOW, "Last used today"),
        (NOW - DAY, "Last used yesterday"),
        (NOW - 40 * DAY, "Last used 40 days ago"),
    ] {
        assert_eq!(
            label(UsageVerdict::Candidate(DeletionCandidate::LastUsed {
                at_ms
            })),
            expected
        );
    }
    assert_eq!(
        label(UsageVerdict::Candidate(DeletionCandidate::CopyOf {
            used: desktop_app::test_id("resource:other"),
            used_origin: ResourceOrigin::Local,
        })),
        "Not used, but a copy of it was"
    );
    for (held, expected) in [
        (HeldBack::Unknown, "Usage not reported"),
        (HeldBack::New, "Added recently"),
        (HeldBack::TooFewSessions, "Too few sessions yet"),
        (HeldBack::ShortHistory, "History doesn’t cover this period"),
        (HeldBack::ProjectScope, "Only in projects"),
        (HeldBack::Kept, "Kept"),
    ] {
        assert_eq!(label(UsageVerdict::HeldBack(held)), expected);
    }
}

#[test]
fn evidence_names_each_harness_and_its_coverage() {
    let evidence = UsageEvidence {
        harnesses: vec![
            reported(HarnessId::ClaudeCode, 3, 140),
            inferred(HarnessId::Codex, 3, 1, ActivityCoverageStatus::Partial),
            inferred(
                HarnessId::OpenCode,
                0,
                0,
                ActivityCoverageStatus::Unavailable,
            ),
            HarnessUsageReport {
                harness: HarnessId::Cursor,
                report: HarnessReport::Unreported,
            },
        ],
    };
    assert_eq!(
        evidence_text(&evidence),
        "Claude Code: used 3 times in 140 sessions. \
         Codex: in its folder for 1 session, not used, with gaps in its history. \
         OpenCode: in its folder for 0 sessions, not used, history not read yet. \
         Cursor doesn’t report usage."
    );
}

#[test]
fn unused_evidence_says_how_the_offers_are_known() {
    let evidence = |report| {
        evidence_text(&UsageEvidence {
            harnesses: vec![report],
        })
    };
    assert_eq!(
        evidence(reported(HarnessId::ClaudeCode, 0, 140)),
        "Claude Code: offered in 140 sessions, not used."
    );
    assert_eq!(
        evidence(reported(HarnessId::ClaudeCode, 0, 0)),
        "Claude Code: not offered in any session yet."
    );
    assert_eq!(
        evidence(inferred(
            HarnessId::Codex,
            80,
            45,
            ActivityCoverageStatus::Complete
        )),
        "Codex: in its folder for 45 sessions, not used."
    );
}

#[test]
fn the_page_notices_missing_support_and_thin_history() {
    let mut overview = overview();
    assert_eq!(
        notice(&overview),
        None,
        "Claude Code reports: Cursor not reporting limits only what it loads, which Not judged \
         yet says"
    );
    overview.harnesses.pop();
    assert_eq!(notice(&overview), None, "every harness reports");
    overview
        .harnesses
        .push(context(HarnessId::Cursor, UsageSupport::Unsupported, 0));

    overview.harnesses[0].sessions = Some(MIN_SESSIONS_FOR_VERDICT - 1);
    assert_eq!(notice(&overview), Some(UsageNotice::NotEnoughHistory));
    overview
        .harnesses
        .push(context(HarnessId::Codex, UsageSupport::Supported, 10));
    assert_eq!(notice(&overview), None, "one harness with enough is enough");

    overview
        .harnesses
        .retain(|context| context.support == UsageSupport::Unsupported);
    assert_eq!(notice(&overview), Some(UsageNotice::NoSessionsYet));
    overview.harnesses = vec![context(HarnessId::DeepSeek, UsageSupport::Unsupported, 0)];
    assert_eq!(notice(&overview), Some(UsageNotice::Unavailable));
    overview.harnesses.clear();
    assert_eq!(notice(&overview), Some(UsageNotice::Unavailable));

    assert_eq!(
        UsageNotice::Unavailable.text(),
        "None of your AI harnesses report usage. Claude Code and Codex do."
    );
    assert_eq!(
        UsageNotice::NoSessionsYet.text(),
        "No sessions recorded yet. Usage appears as you work."
    );
    assert_eq!(
        UsageNotice::NotEnoughHistory.text(),
        "Fewer than 10 sessions in this period. Suggestions appear as you work."
    );
    // Only turning on a harness that reports changes Unavailable; without sessions there's no
    // period to choose.
    assert!(UsageNotice::Unavailable.offers_setup());
    assert!(!UsageNotice::NoSessionsYet.offers_setup());
    assert!(UsageNotice::NoSessionsYet.hides_period());
    assert!(!UsageNotice::NotEnoughHistory.hides_period());
}

#[test]
fn a_failed_read_leaves_try_again_to_its_button() {
    assert_eq!(read_failure("disk on fire"), "Couldn’t load usage");
}

/// A Can go row: never used, last used 40 days ago, or a copy of a used Resource of the same name.
pub(crate) fn candidate(name: &str, idle: u64, candidate: DeletionCandidate) -> UsageRow {
    let mut row = row(name, ResourceKind::Skill, idle, Some(idle * 4));
    row.precondition = Precondition::HeadAndBundle {
        head: desktop_app::test_id("revision:1"),
        bundle_digest: desktop_app::test_id(format!("digest-{}", name.to_lowercase())),
    };
    row.verdict = UsageVerdict::Candidate(candidate);
    row.evidence.harnesses = vec![
        reported(HarnessId::ClaudeCode, 0, 140),
        HarnessUsageReport {
            harness: HarnessId::Cursor,
            report: HarnessReport::Unreported,
        },
    ];
    row
}

pub(crate) fn overview_with_candidates() -> UsageOverview {
    let mut overview = overview();
    let mut copy = candidate(
        "review",
        90,
        DeletionCandidate::CopyOf {
            used: desktop_app::test_id("resource:review"),
            used_origin: ResourceOrigin::Git,
        },
    );
    copy.resource_id = desktop_app::test_id("resource:review-copy");
    overview.candidates = vec![
        candidate("seo-hreflang", 1_200, DeletionCandidate::NeverUsed),
        candidate(
            "domain-modeling-2",
            300,
            DeletionCandidate::LastUsed {
                at_ms: NOW - 40 * DAY,
            },
        ),
        copy,
    ];
    overview.candidate_count = 3;
    let [never, last, copy] = [0, 1, 2].map(|index| overview.candidates[index].clone());
    let [review, deploy] = [0, 1].map(|index| overview.listed[index].clone());
    overview.listed = vec![never, last, review, copy, deploy];
    overview.listed_counts.not_used = 3;
    overview
}

#[test]
fn row_controls_have_names_that_say_which_row() {
    assert_eq!(select_row_label("review"), "Select review");
    assert_eq!(more_label("review"), "More for review");
    assert_eq!(edit_label("review"), "Edit review");
    assert_eq!(
        (KEEP, OPEN_IN_LIBRARY, DELETE, EDIT),
        ("Keep", "Open in Library", "Delete", "Edit")
    );
    assert_eq!(UNDO, "Undo");
    assert_eq!(
        select_group_label("Never used (4)"),
        "Select all Never used (4)"
    );
    assert_eq!(show_more_label(1_203), "Show 1,203 more");
}

#[test]
fn the_selection_bar_totals_what_deleting_frees() {
    assert_eq!(
        selection_summary(2, 1_500),
        "2 selected, frees 1,500 tokens a session"
    );
    assert_eq!(
        selection_summary(1, 1),
        "1 selected, frees 1 token a session"
    );
    assert_eq!(delete_count_label(3), "Delete 3");
}

#[test]
fn the_bulk_sheet_names_the_harnesses_that_cant_tell() {
    assert_eq!(unreported_line(&[]), None);
    assert_eq!(
        unreported_line(&["Cursor"]).as_deref(),
        Some("Kitling can’t see whether Cursor uses them.")
    );
    assert_eq!(
        unreported_line(&["Cursor", "OpenCode"]).as_deref(),
        Some("Kitling can’t see whether Cursor and OpenCode use them.")
    );
}

#[test]
fn a_run_of_deletes_reports_what_went_and_what_stayed() {
    let names = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        deletion_report(&names(&["a", "b"]), &[], &[], None),
        "Deleted a and b."
    );
    assert_eq!(
        deletion_report(&names(&["a", "b", "c", "d"]), &[], &[], None),
        "Deleted these 4 resources."
    );
    assert_eq!(
        deletion_report(
            &names(&["a"]),
            &[],
            &names(&["b", "c"]),
            Some("Couldn’t delete this item. Try again.")
        ),
        "Deleted a. Didn’t delete b and c. Couldn’t delete this item. Try again."
    );
    assert_eq!(
        deletion_report(&[], &[], &names(&["a"]), Some("Refresh and try again.")),
        "Didn’t delete a. Refresh and try again."
    );
}

#[test]
fn a_run_of_deletes_groups_what_it_skipped_by_why() {
    use engine::mutations::DeletionSkip::{Changed, PlanExpired};
    let skipped = |names: &[(&str, engine::mutations::DeletionSkip)]| {
        names
            .iter()
            .map(|(name, why)| ((*name).to_owned(), *why))
            .collect::<Vec<_>>()
    };
    let deleted = (0..65)
        .map(|index| format!("skill-{index}"))
        .collect::<Vec<_>>();
    assert_eq!(
        deletion_report(
            &deleted,
            &skipped(&[("review", Changed), ("deploy", Changed), ("lint", Changed)]),
            &[],
            None
        ),
        "Deleted these 65 resources. Didn’t delete review, deploy and lint: they changed since \
         you confirmed."
    );
    assert_eq!(
        deletion_report(
            &[],
            &skipped(&[("a", PlanExpired), ("b", Changed)]),
            &["c".to_owned()],
            Some("Couldn’t delete this item. Try again.")
        ),
        "Didn’t delete b: it changed since you confirmed. Didn’t delete a: its check expired, \
         so delete it again. Didn’t delete c. Couldn’t delete this item. Try again."
    );
}

#[test]
fn keep_says_what_it_kept_and_what_that_means() {
    assert_eq!(kept_notice(&["review"]), "Kept review");
    assert_eq!(kept_notice(&["a", "b", "c"]), "Kept a, b and c");
    assert_eq!(kept_notice(&["a", "b", "c", "d"]), "Kept 4 resources");
    assert_eq!(
        kept_description(1),
        "Usage won’t suggest deleting it until it changes."
    );
    assert_eq!(
        kept_description(2),
        "Usage won’t suggest deleting them until they change."
    );
    assert_eq!(keep_failed(1), "Couldn’t keep it. Try again.");
    assert_eq!(keep_failed(2), "Couldn’t keep them. Try again.");
    assert_eq!(
        not_kept_line(&["review"]),
        "Didn’t keep review: it changed since it was shown."
    );
    assert_eq!(
        not_kept_line(&["a", "b", "c", "d"]),
        "Didn’t keep these 4 resources: they changed since they were shown."
    );
}

fn five_harnesses() -> Vec<HarnessContext> {
    [
        (HarnessId::ClaudeCode, 1_764, 15_456, 0),
        (HarnessId::Codex, 2_025, 15_563, 1_598),
        (HarnessId::Cursor, 2_025, 15_563, 1_612),
        (HarnessId::OpenCode, 2_025, 15_560, 1_555),
        (HarnessId::Pi, 2_025, 15_404, 0),
    ]
    .map(|(harness, instructions, skills, agents)| {
        let mut context = context(harness, UsageSupport::Supported, 140);
        context.instruction_tokens = instructions;
        context.skill_tokens = skills;
        context.agent_tokens = agents;
        context.idle_tokens = instructions + skills + agents;
        context
    })
    .to_vec()
}

#[test]
fn chart_numbers_are_short() {
    for (count, expected) in [
        (640, "640"),
        (2_000, "2k"),
        (2_025, "2k"),
        (15_456, "15.5k"),
        (99_990, "100k"),
        (289_400, "289k"),
    ] {
        assert_eq!(short_count(count), expected, "{count}");
    }
    assert_eq!(range_label(15_404, 15_563), "15.4k–15.6k");
    assert_eq!(range_label(2_025, 2_031), "2k", "the same once short");
}

fn with_harnesses(harnesses: &[HarnessContext]) -> UsageOverview {
    UsageOverview {
        harnesses: harnesses.to_vec(),
        ..overview()
    }
}

fn offered(name: &str, kind: ResourceKind, idle: u64, harnesses: &[HarnessId]) -> UsageRow {
    let mut row = row(name, kind, idle, Some(900));
    row.verdict = UsageVerdict::Candidate(DeletionCandidate::NeverUsed);
    row.load_buckets = Vec::new();
    row.evidence.harnesses = harnesses
        .iter()
        .map(|harness| reported(*harness, 0, 140))
        .collect();
    row
}

fn with_candidates(
    harnesses: &[HarnessContext],
    candidates: Vec<UsageRow>,
    count: usize,
) -> UsageOverview {
    UsageOverview {
        candidates,
        candidate_count: count,
        ..with_harnesses(harnesses)
    }
}

#[test]
fn every_harness_draws_a_bar_on_one_scale() {
    let summary = context_summary(&with_harnesses(&five_harnesses()))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary
            .bars
            .iter()
            .map(|bar| (bar.name.as_str(), bar.total.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Cursor and Codex", "19.2k"),
            ("OpenCode", "19.1k"),
            ("Pi", "17.4k"),
            ("Claude Code", "17.2k"),
        ],
        "Cursor and Codex differ by 14 tokens: their rows would read the same"
    );
    assert_eq!(
        summary.bars[0].label,
        "Cursor and Codex, about 19.2k tokens each: Instructions 2k, Skill list 15.6k, \
         Agents 1.6k"
    );
    assert!((summary.bars[0].fraction - 1.).abs() < f32::EPSILON);
    assert!(
        (summary.bars[3].fraction - 17_220. / 19_200.).abs() < 0.001,
        "Claude Code on Cursor's scale: {}",
        summary.bars[3].fraction
    );
    assert_eq!(
        summary.bars[3]
            .segments
            .iter()
            .map(|segment| (segment.part, segment.suggested, segment.tokens))
            .collect::<Vec<_>>(),
        [(0, false, 1_764), (1, false, 15_456)],
        "no Agents, so no empty stretch"
    );
    let whole = summary.bars[0]
        .segments
        .iter()
        .map(|segment| segment.fraction)
        .sum::<f32>();
    assert!((whole - 1.).abs() < 0.01, "the parts fill the bar: {whole}");
    assert_eq!(
        summary
            .legend
            .iter()
            .map(|entry| entry.label)
            .collect::<Vec<_>>(),
        ["Instructions", "Skill list", "Agents"]
    );
    assert_eq!(
        summary.bars[3]
            .segments
            .iter()
            .map(|segment| segment.label.as_str())
            .collect::<Vec<_>>(),
        ["1.8k", "15.5k"]
    );
    assert_eq!(summary.bars[0].warning, None);
    assert_eq!(
        summary.bars[0].segments[1].tip, "Skill list: about 15.6k tokens each",
        "a shared row's counts are rough"
    );
    assert_eq!(summary.bars[1].segments[1].tip, "Skill list: 15,560 tokens");

    let mut full = five_harnesses();
    full[2].listing_budget = Some(ListingBudget {
        used_chars: 900,
        limit_chars: 1_000,
    });
    let summary = context_summary(&with_harnesses(&full))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary.bars[0].label,
        "Cursor, 19,200 tokens: Instructions 2,025, Skill list 15,563, Agents 1,612, skill list \
         90% full"
    );
    assert_eq!(
        summary.bars[0].segments[1].tip,
        "Skill list: 15,563 tokens, 90% full"
    );
    assert_eq!(
        summary.bars[0].warning.as_deref(),
        Some("Skill list 90% full"),
        "a skill list near its limit says so on its own row"
    );
}

/// Harnesses that load exactly the same share one row, named together; one that differs in
/// anything, its change or its skill list's fill included, keeps its own.
#[test]
fn harnesses_that_load_the_same_share_a_row() {
    let mut harnesses = five_harnesses();
    for context in &mut harnesses[1..4] {
        context.instruction_tokens = 2_025;
        context.skill_tokens = 15_563;
        context.agent_tokens = 1_612;
        context.idle_tokens = 19_200;
    }
    let summary = context_summary(&with_harnesses(&harnesses))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary
            .bars
            .iter()
            .map(|bar| (bar.harnesses.clone(), bar.name.as_str()))
            .collect::<Vec<_>>(),
        [
            (
                vec![HarnessId::Codex, HarnessId::Cursor, HarnessId::OpenCode],
                "Codex, Cursor and OpenCode"
            ),
            (vec![HarnessId::Pi], "Pi"),
            (vec![HarnessId::ClaudeCode], "Claude Code"),
        ]
    );
    assert_eq!(
        summary.bars[0].label,
        "Codex, Cursor and OpenCode, about 19.2k tokens each: Instructions 2k, Skill list \
         15.6k, Agents 1.6k"
    );

    harnesses[2].idle_tokens_at_window_start = Some(19_000);
    harnesses[3].listing_budget = Some(ListingBudget {
        used_chars: 900,
        limit_chars: 1_000,
    });
    let summary = context_summary(&with_harnesses(&harnesses))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary
            .bars
            .iter()
            .map(|bar| bar.name.as_str())
            .collect::<Vec<_>>(),
        ["Codex", "Cursor", "OpenCode", "Pi", "Claude Code"]
    );
}

/// Within each part, the suggested deletions a harness offers are a lighter stretch of their
/// own, never more than the part holds, named in the bar's words and the legend.
#[test]
fn a_bar_marks_the_suggested_deletions_in_each_part() {
    let suggested = vec![
        offered(
            "base-ui-react",
            ResourceKind::Skill,
            410,
            &[HarnessId::Cursor, HarnessId::ClaudeCode],
        ),
        offered("reviewer", ResourceKind::Agent, 2_000, &[HarnessId::Cursor]),
        offered("helper", ResourceKind::Agent, 90, &[HarnessId::ClaudeCode]),
    ];
    let summary = context_summary(&with_candidates(&five_harnesses(), suggested, 3))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    let cursor = &summary.bars[0];
    assert_eq!(
        cursor
            .segments
            .iter()
            .map(|segment| (segment.part, segment.suggested, segment.tokens))
            .collect::<Vec<_>>(),
        [
            (0, false, 2_025),
            (1, false, 15_153),
            (1, true, 410),
            (2, true, 1_612),
        ],
        "an estimate past the part's size is the whole part"
    );
    assert_eq!(
        cursor
            .segments
            .iter()
            .map(|segment| segment.label.as_str())
            .collect::<Vec<_>>(),
        ["2k", "15.2k", "410", "1.6k"]
    );
    assert_eq!(
        cursor.label,
        "Cursor, 19,200 tokens: Instructions 2,025, Skill list 15,563 (about 410 suggested to \
         delete), Agents 1,612 (about 1,612 suggested to delete)"
    );
    let claude = &summary.bars[4];
    assert!(
        claude.segments.iter().all(|segment| segment.part != 2),
        "Claude Code lists no agents to suggest"
    );
    assert_eq!(
        summary
            .legend
            .last()
            .map(|entry| (entry.part, entry.suggested, entry.label)),
        Some((1, true, "Suggested to delete"))
    );
    assert_eq!(
        segment_label(&cursor.segments[2]),
        "Skill list, suggested to delete: about 410 tokens"
    );
    assert_eq!(
        segment_label(&cursor.segments[0]),
        "Instructions: 2,025 tokens"
    );
}

#[test]
fn a_harness_bar_says_its_change_only_with_a_baseline() {
    let mut harnesses = five_harnesses();
    harnesses[0].idle_tokens_at_window_start = Some(17_400);
    let summary = context_summary(&with_harnesses(&harnesses))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    let claude = summary
        .bars
        .last()
        .unwrap_or_else(|| panic!("Claude Code loads the least"));
    assert_eq!(
        claude.change.as_ref().map(|change| change.label.as_str()),
        Some("↓ 180")
    );
    assert!(
        claude
            .label
            .ends_with("Skill list 15,456, 180 fewer tokens than 30 days ago"),
        "{}",
        claude.label
    );
    assert_eq!(summary.bars[0].change, None);
    assert_eq!(context_summary(&with_harnesses(&[])), None, "no harness");
}

#[test]
fn instruction_rows_measure_their_length_against_the_guidance() {
    let rows = instruction_rows(&overview().instructions, NOW);
    assert_eq!(rows[0].harnesses, "Claude Code");
    assert_eq!(rows[0].tokens, "2,400");
    assert_eq!(rows[0].length, None, "its length is unknown");
    assert!(!rows[0].over);
    assert_eq!(
        rows[0].label,
        "CLAUDE.md, Claude Code, 2,400 tokens every session"
    );

    let mut shared = row("AGENTS.md", ResourceKind::Instruction, 900, None);
    shared
        .evidence
        .harnesses
        .push(reported(HarnessId::Codex, 2, 9));
    shared.instruction_lines = Some(117);
    let mut long = row("CLAUDE.md", ResourceKind::Instruction, 2_400, None);
    long.instruction_lines = Some(264);
    let rows = instruction_rows(&[shared, long], NOW);
    assert_eq!(rows[0].harnesses, "Claude Code and Codex");
    assert_eq!(rows[0].length.as_deref(), Some("117 of 200"));
    assert!(!rows[0].over);
    assert_eq!(
        rows[0].label,
        "AGENTS.md, Claude Code and Codex, 117 of 200 lines, 900 tokens every session"
    );
    assert_eq!(rows[1].length.as_deref(), Some("264 of 200"));
    assert!(rows[1].over, "past the guidance");
    assert_eq!(
        rows[1].label,
        "CLAUDE.md, Claude Code, 264 lines, guidance is under 200, 2,400 tokens every session"
    );
}

#[test]
fn the_page_model_holds_every_section() {
    let page = usage_page(&overview(), &UsageHistory::Read, NOW);
    assert_eq!(page.notice, None, "Claude Code reports usage");
    assert_eq!(
        page.context.as_ref().map(|context| context.bars.len()),
        Some(1),
        "Claude Code and Cursor load the same"
    );
    let loads = page
        .loads
        .as_ref()
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        loads
            .groups
            .iter()
            .map(|group| group.kind)
            .collect::<Vec<_>>(),
        [GroupKind::Used],
        "only Used"
    );
    assert_eq!(page.instructions.len(), 1);
}

fn loads(overview: &UsageOverview, history: &UsageHistory) -> LoadsSection {
    loads_section(overview, history, NOW).unwrap_or_else(|| panic!("listed rows make a section"))
}

fn group_rows(section: &LoadsSection, kind: GroupKind) -> Vec<&LoadRow> {
    section
        .groups
        .iter()
        .find(|group| group.kind == kind)
        .map_or_default(|group| group.rows.iter().collect())
}

fn summary(section: &LoadsSection) -> &CleanupSummary {
    match &section.intro {
        Some(LoadsIntro::Suggestions(summary)) => summary,
        other => panic!("suggestions, not {other:?}"),
    }
}

/// Everything that loads is one list: what deleting the suggestions frees, the suggestions by
/// how safe each is to delete, then what you use, every row alike and on one scale, each
/// saying only what its group doesn't.
#[test]
fn everything_that_loads_is_one_list_of_groups() {
    let section = loads(&overview_with_candidates(), &UsageHistory::Read);
    // Claude Code loads 4,180 tokens; the three skills it lists are 1,590 of them.
    assert_eq!(
        summary(&section).amount,
        Some(CleanupAmount {
            frees: "1.6k tokens".to_owned(),
            rest: "of 4.2k loaded before you type come from 3 skills you haven’t used in the \
                   last 30 days"
                .to_owned(),
            before: "Before you type: 4.2k".to_owned(),
            after: "After cleanup: 2.6k (−38%)".to_owned(),
            kept_fraction: 2_590. / 4_180.,
        })
    );
    assert_eq!(summary(&section).review, "Review 3");
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (group.kind, group.title.as_str(), group.capped.as_deref()))
            .collect::<Vec<_>>(),
        [
            (GroupKind::Copies, "Copies of ones you use (1)", None),
            (GroupKind::NeverUsed, "Never used (1)", None),
            (GroupKind::NotRecently, "Not used recently (1)", None),
            (GroupKind::Used, "Used (2)", None),
        ]
    );
    let rows = section
        .groups
        .iter()
        .flat_map(|group| &group.rows)
        .map(|row| (row.name.as_str(), row.detail.as_str(), row.cost.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (
                "review",
                "Skill. Same name as the one from Git source",
                "90 / session"
            ),
            ("seo-hreflang", "Skill", "1,200 / session"),
            (
                "domain-modeling-2",
                "Skill. Last used 40 days ago",
                "300 / session"
            ),
            ("review", "Skill", "120 / session"),
            ("deploy", "Agent", "80 / session"),
        ],
        "never used is the group's own reason, so its rows don't repeat it; the used rows, most \
         costly first, share how often they're used, which their group says once"
    );
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| group.note.as_deref())
            .collect::<Vec<_>>(),
        [None, None, None, Some("1 in 35 sessions")],
        "a group of one says its row's reason on the row"
    );
    let seo = &section.groups[1].rows[0];
    assert!((seo.fraction - 1.).abs() < f32::EPSILON, "the largest");
    assert!(
        (section.groups[3].rows[0].fraction - 0.1).abs() < 0.001,
        "the used rows share the suggestions' scale"
    );
    assert_eq!(seo.label, "seo-hreflang, Skill, 1,200 tokens every session");
    assert_eq!(
        seo.evidence,
        "Never used. Claude Code: offered in 140 sessions, not used. Cursor doesn’t report usage."
    );
    assert_eq!(
        (seo.edit, seo.turn_off, seo.off),
        ("Edit description", Some("Turn off"), false)
    );
}

#[test]
fn the_summary_says_what_it_can_of_what_deleting_frees() {
    // Past the rows the engine sent, the total is a floor; with mixed kinds, the subject names
    // them all.
    let mut capped = overview_with_candidates();
    capped.candidate_count = 250;
    capped.candidates[0].kind = ResourceKind::Agent;
    let section = loads(&capped, &UsageHistory::Read);
    assert_eq!(
        summary(&section)
            .amount
            .as_ref()
            .map(|amount| (amount.frees.as_str(), amount.rest.as_str())),
        Some((
            "At least 470 tokens",
            "of 4.2k loaded before you type come from 250 skills and agents you haven’t used in \
             the last 30 days"
        )),
        "skills 300 + 90; the 1,200-token agent frees no more than Claude Code's 80 of agents"
    );
    assert_eq!(summary(&section).review, "Review 250");

    // No harness's load holds them: the subject says it alone.
    let unloaded = UsageOverview {
        harnesses: Vec::new(),
        ..overview_with_candidates()
    };
    let section = loads(&unloaded, &UsageHistory::Read);
    assert_eq!(summary(&section).amount, None);
    assert_eq!(
        summary(&section).subject,
        "3 skills you haven’t used in the last 30 days"
    );

    let mut empty = overview();
    empty.listed.clear();
    assert_eq!(loads_section(&empty, &UsageHistory::Read, NOW), None);
}

#[test]
fn the_list_says_when_there_is_nothing_to_suggest() {
    let intro = |overview: &UsageOverview, history: &UsageHistory| {
        loads_section(overview, history, NOW).and_then(|section| section.intro)
    };
    assert_eq!(
        intro(&overview(), &UsageHistory::Read),
        Some(LoadsIntro::Note {
            text: "Everything that loads was used in the last 30 days.".to_owned(),
            all_used: true,
        })
    );
    let mut held = overview();
    held.listed_counts.not_judged.unknown = 206;
    held.listed_counts.used = 18;
    assert_eq!(
        intro(&held, &UsageHistory::Read),
        Some(LoadsIntro::Note {
            text: "Nothing to suggest deleting. Kitling can’t judge 206 of these yet.".to_owned(),
            all_used: false,
        }),
        "not everything was used: some aren't judged"
    );
    held.listed_counts.used = 0;
    assert_eq!(
        intro(&held, &UsageHistory::Read),
        Some(LoadsIntro::Note {
            text: "Nothing to suggest deleting. Kitling can’t judge these yet.".to_owned(),
            all_used: false,
        }),
        "none of them: the count isn't said"
    );
    assert_eq!(
        intro(&overview_with_candidates(), &UsageHistory::reading()),
        Some(LoadsIntro::Reading),
        "use may still change while sessions are read"
    );
    let lifetime = UsageOverview {
        window: ActivityWindow::Lifetime,
        ..overview_with_candidates()
    };
    assert_eq!(
        summary(&loads(&lifetime, &UsageHistory::Read)).subject,
        "3 skills you haven’t used so far"
    );
    // Nothing can be suggested yet; the notice says why, and the list shows without an intro.
    let mut thin = overview();
    thin.harnesses[0].sessions = Some(3);
    assert_eq!(intro(&thin, &UsageHistory::Read), None);
    assert_eq!(loads(&thin, &UsageHistory::Read).groups.len(), 1);
    let unavailable = UsageOverview {
        harnesses: vec![context(HarnessId::Cursor, UsageSupport::Unsupported, 0)],
        ..overview()
    };
    assert_eq!(intro(&unavailable, &UsageHistory::Read), None);
}

/// A row's actions offer Turn off above Delete for a Skill, Agent or Command, Turn on for one
/// held back because it is off, and nothing for an Instruction, which is never off.
#[test]
fn a_row_offers_turn_off_except_for_an_instruction() {
    let row_of = |row: UsageRow| {
        let mut overview = overview();
        overview.listed = vec![row];
        loads(&overview, &UsageHistory::Read)
            .groups
            .into_iter()
            .flat_map(|group| group.rows)
            .next()
            .unwrap_or_else(|| panic!("one row"))
    };
    let skill = row_of(row("review", ResourceKind::Skill, 10, None));
    assert_eq!(
        (skill.turn_off, skill.edit),
        (Some("Turn off"), "Edit description")
    );
    let mut off = row("review", ResourceKind::Agent, 10, None);
    off.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    let off = row_of(off);
    assert_eq!((off.turn_off, off.off), (Some("Turn on"), true));
    let instruction = row_of(row("RULES.md", ResourceKind::Instruction, 10, None));
    assert_eq!((instruction.turn_off, instruction.edit), (None, "Edit"));
}

fn overview_without_verdicts() -> UsageOverview {
    let held = |name: &str, held: HeldBack, reports: Vec<HarnessUsageReport>| {
        let mut row = row(name, ResourceKind::Skill, 200, Some(900));
        row.verdict = UsageVerdict::HeldBack(held);
        row.load_buckets = Vec::new();
        row.evidence.harnesses = reports;
        row
    };
    let complete = ActivityCoverageStatus::Complete;
    let mut overview = overview();
    overview.listed = vec![
        held(
            "likely",
            HeldBack::TooFewSessions,
            vec![
                reported(HarnessId::ClaudeCode, 0, 140),
                inferred(HarnessId::Codex, 40, 12, ActivityCoverageStatus::Partial),
            ],
        ),
        held(
            "fresh",
            HeldBack::New,
            vec![inferred(HarnessId::Codex, 40, 3, complete)],
        ),
        held(
            "unseen",
            HeldBack::New,
            vec![inferred(HarnessId::Codex, 40, 0, complete)],
        ),
        held(
            "cursor",
            HeldBack::Unknown,
            vec![HarnessUsageReport {
                harness: HarnessId::Cursor,
                report: HarnessReport::Unreported,
            }],
        ),
        held(
            "kept",
            HeldBack::Kept,
            vec![reported(HarnessId::ClaudeCode, 0, 140)],
        ),
    ];
    overview.listed_counts = ListedCounts {
        used: 0,
        not_used: 0,
        likely_unused: 1,
        not_judged: HeldBackCounts {
            new: 2,
            unknown: 1,
            kept: 1,
            ..HeldBackCounts::default()
        },
    };
    overview
}

/// What Kitling can't judge yet is one group, each row saying why in its own words, the most
/// costly first.
#[test]
fn rows_without_a_verdict_say_why() {
    let mut overview = overview_without_verdicts();
    overview.listed[3].idle_tokens = 500;
    let section = loads(&overview, &UsageHistory::Read);
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (group.kind, group.title.as_str()))
            .collect::<Vec<_>>(),
        [(GroupKind::NotJudged, "Not judged yet (5)")]
    );
    assert_eq!(
        group_rows(&section, GroupKind::NotJudged)
            .iter()
            .map(|row| (row.name.as_str(), row.detail.as_str()))
            .collect::<Vec<_>>(),
        [
            ("cursor", "Skill. Usage not reported"),
            ("likely", "Skill. No uses in 140 Claude Code sessions"),
            ("fresh", "Skill. Added recently"),
            ("unseen", "Skill. Added recently"),
            ("kept", "Skill. Kept"),
        ],
        "kept wins over the sessions without a use"
    );
    assert_eq!(
        section.groups[0].explainer.as_deref(),
        Some("Kitling can’t see whether Cursor uses what it loads.")
    );
    assert_eq!(section.groups[0].note, None, "the rows' reasons differ");
}

/// While another harness reports usage, Not judged yet names the ones that don't, once, in
/// place of the rows' shared "Usage not reported".
#[test]
fn not_judged_yet_names_the_harnesses_kitling_cant_see() {
    let unreported = |name: &str| {
        let mut row = row(name, ResourceKind::Skill, 200, None);
        row.verdict = UsageVerdict::HeldBack(HeldBack::Unknown);
        row
    };
    let mut overview = overview();
    overview.harnesses = vec![
        context(HarnessId::ClaudeCode, UsageSupport::Supported, 140),
        context(HarnessId::Cursor, UsageSupport::Unsupported, 0),
        context(HarnessId::Pi, UsageSupport::Unsupported, 0),
        context(HarnessId::Gemini, UsageSupport::Unsupported, 0),
    ];
    overview.listed = vec![unreported("api"), unreported("lint")];
    overview.listed_counts = ListedCounts {
        not_judged: HeldBackCounts {
            unknown: 2,
            ..HeldBackCounts::default()
        },
        ..ListedCounts::default()
    };
    let section = loads(&overview, &UsageHistory::Read);
    let group = &section.groups[0];
    assert_eq!(
        group.explainer.as_deref(),
        Some("Kitling can’t see whether Cursor, Pi or Gemini CLI use what they load.")
    );
    assert_eq!(group.note, None, "the explainer says it, naming them");
    assert_eq!(group.rows[0].detail, "Skill");

    // Nothing reports: the page's notice says so, and the group doesn't repeat it.
    overview.harnesses.remove(0);
    let section = loads(&overview, &UsageHistory::Read);
    assert_eq!(section.groups[0].explainer, None);
    assert_eq!(
        section.groups[0].note.as_deref(),
        Some("Usage not reported")
    );
}

/// A used row says how often against the sessions it had, in words; a sample too small for a
/// rate says the count.
#[test]
fn a_used_row_says_its_rate() {
    let rate = |uses: u64, sessions: u64, buckets: Vec<u64>| {
        let mut used = row("review", ResourceKind::Skill, 120, None);
        used.verdict = UsageVerdict::Used {
            loads: uses,
            last_at_ms: NOW,
        };
        used.evidence.harnesses = vec![reported(HarnessId::ClaudeCode, uses, sessions)];
        used.load_buckets = buckets;
        let mut overview = overview();
        overview.listed = vec![used];
        loads(&overview, &UsageHistory::Read).groups[0].rows[0]
            .detail
            .clone()
    };
    assert_eq!(rate(150, 140, Vec::new()), "Skill. Every session");
    assert_eq!(rate(100, 140, Vec::new()), "Skill. Most sessions");
    assert_eq!(
        rate(4, 9, Vec::new()),
        "Skill. Used 4 times",
        "too few sessions"
    );
    assert_eq!(
        rate(9, 155, vec![4, 3, 1, 1, 0, 0, 0, 0]),
        "Skill. 1 in 17 sessions, fading"
    );
    // One or two uses are counted, not read as a rate.
    assert_eq!(
        rate(1, 83, vec![0, 0, 0, 0, 0, 0, 0, 1]),
        "Skill. Once in 83 sessions"
    );
    assert_eq!(
        rate(2, 140, vec![0, 0, 0, 0, 0, 1, 0, 1]),
        "Skill. Twice in 140 sessions"
    );
}

/// A group the engine sent only some rows of counts them all and says how many it shows.
#[test]
fn a_capped_group_says_how_many_it_shows() {
    let mut capped = overview_with_candidates();
    capped.listed_counts.used = 1_340;
    let section = loads(&capped, &UsageHistory::Read);
    let used = section
        .groups
        .iter()
        .find(|group| group.kind == GroupKind::Used)
        .unwrap_or_else(|| panic!("a used group"));
    assert_eq!(used.title, "Used (1,340)");
    assert_eq!(used.capped.as_deref(), Some("Showing 2 of 1,340"));
}

#[test]
fn while_history_is_read_only_used_rows_show() {
    let reading = loads(&overview_with_candidates(), &UsageHistory::reading());
    assert_eq!(reading.status.as_deref(), Some(READING_HISTORY));
    assert_eq!(reading.intro, Some(LoadsIntro::Reading));
    assert_eq!(
        reading
            .groups
            .iter()
            .map(|group| (group.kind, group.title.as_str()))
            .collect::<Vec<_>>(),
        [(GroupKind::Used, "Used so far (2)")]
    );
    assert!(
        (reading.groups[0].rows[0].fraction - 1.).abs() < f32::EPSILON,
        "on the scale of what shows"
    );

    let mut nothing_used = overview();
    nothing_used.listed_counts.used = 0;
    for row in &mut nothing_used.listed {
        row.verdict = UsageVerdict::HeldBack(HeldBack::TooFewSessions);
    }
    let section = loads(&nothing_used, &UsageHistory::reading());
    assert!(section.groups.is_empty());
    assert_eq!(section.status.as_deref(), Some(READING_HISTORY));

    assert_eq!(
        loads(&overview_with_candidates(), &UsageHistory::Read).status,
        None
    );
}

#[test]
fn reading_history_holds_back_the_thin_history_notice() {
    let mut thin = overview();
    thin.harnesses[0].sessions = Some(3);
    assert_eq!(
        usage_page(&thin, &UsageHistory::reading(), NOW).notice,
        None
    );
    assert_eq!(
        usage_page(&thin, &UsageHistory::Read, NOW).notice,
        Some(UsageNotice::NotEnoughHistory)
    );
    thin.harnesses
        .retain(|context| context.support == UsageSupport::Unsupported);
    assert_eq!(
        usage_page(&thin, &UsageHistory::reading(), NOW).notice,
        None
    );
    thin.harnesses = vec![context(HarnessId::DeepSeek, UsageSupport::Unsupported, 0)];
    assert_eq!(
        usage_page(&thin, &UsageHistory::reading(), NOW).notice,
        Some(UsageNotice::Unavailable)
    );
}

#[test]
fn the_reading_status_names_the_harnesses_still_to_read() {
    let still = |harnesses: Vec<HarnessId>| {
        loads_section(
            &overview(),
            &UsageHistory::Reading { still: harnesses },
            NOW,
        )
        .and_then(|section| section.status)
    };
    assert_eq!(still(Vec::new()).as_deref(), Some(READING_HISTORY));
    assert_eq!(
        still(vec![HarnessId::Codex]).as_deref(),
        Some("Reading Codex sessions")
    );
    assert_eq!(
        still(vec![HarnessId::Codex, HarnessId::Cursor]).as_deref(),
        Some("Reading Codex and Cursor sessions")
    );
}

/// While no row's listing size is known, the list counts what one use loads instead, and a
/// size that isn't known is said, never drawn as 0.
#[test]
fn without_a_listing_size_the_cost_is_per_use() {
    let unreported = |name: &str, per_use: Option<u64>| {
        let mut row = row(name, ResourceKind::Skill, 0, per_use);
        row.verdict = UsageVerdict::HeldBack(HeldBack::Unknown);
        row.load_buckets = Vec::new();
        row.evidence.harnesses = Vec::new();
        row
    };
    let mut overview = overview();
    overview.harnesses = vec![context(HarnessId::Cursor, UsageSupport::Unsupported, 0)];
    overview.listed = vec![unreported("api", Some(115)), unreported("lint", None)];
    overview.listed_counts = ListedCounts {
        not_judged: HeldBackCounts {
            unknown: 2,
            ..HeldBackCounts::default()
        },
        ..ListedCounts::default()
    };
    let costs = |overview: &UsageOverview| {
        loads(overview, &UsageHistory::Read).groups[0]
            .rows
            .iter()
            .map(|row| (row.cost.clone(), row.label.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        costs(&overview),
        [
            (
                "115 / use".to_owned(),
                "api, Skill, 115 tokens each use".to_owned()
            ),
            ("-".to_owned(), "lint, Skill, size not known".to_owned()),
        ]
    );
    assert_eq!(
        loads(&overview, &UsageHistory::Read).groups[0]
            .note
            .as_deref(),
        Some("Usage not reported")
    );

    let mut sized = overview;
    sized.listed[1].idle_tokens = 40;
    assert_eq!(
        costs(&sized),
        [
            (
                "40 / session".to_owned(),
                "lint, Skill, 40 tokens every session".to_owned()
            ),
            ("-".to_owned(), "api, Skill, size not known".to_owned()),
        ],
        "one known listing size: every row counts per session"
    );

    // Past the rows the engine sent, what the rest share isn't known: each row says its own.
    let mut capped = sized;
    capped.listed_counts.not_judged.unknown = 30;
    let section = loads(&capped, &UsageHistory::Read);
    assert_eq!(section.groups[0].note, None);
    assert_eq!(
        section.groups[0].rows[0].detail,
        "Skill. Usage not reported"
    );
}
