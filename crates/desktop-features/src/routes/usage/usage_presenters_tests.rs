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
        picked_up_tokens: 1_780,
        not_picked_up_tokens: 0,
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
        off_copies: Vec::new(),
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
        (HeldBack::NotOffered, "Not offered in a session yet"),
        (HeldBack::HistoryUnread, "History not fully read"),
        (HeldBack::ProjectScope, "Only in projects"),
        (HeldBack::Kept, "Kept"),
        (HeldBack::Off, "Off"),
        (HeldBack::AutomaticInvocationOff, "Only when you ask"),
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
fn the_page_notices_only_what_stops_every_judgement() {
    let mut overview = overview();
    assert_eq!(notice(&overview), None, "Claude Code reports usage");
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
    // Only turning on a harness that reports changes Unavailable.
    assert_eq!(
        UsageNotice::Unavailable.action(),
        Some(UsageNoticeAction::ChooseHarnesses)
    );
    assert_eq!(UsageNotice::NoSessionsYet.action(), None);
}

#[test]
fn a_failed_read_leaves_try_again_to_its_button() {
    assert_eq!(read_failure("disk on fire"), "Couldn’t load usage");
}

/// A row not picked up: never used, last used 40 days ago, or a copy of a used Resource of the
/// same name.
pub(crate) fn candidate(name: &str, idle: u64, candidate: DeletionCandidate) -> UsageRow {
    let mut row = row(name, ResourceKind::Skill, idle, Some(idle * 4));
    row.precondition = Precondition::HeadAndBundle {
        head: desktop_app::test_id("revision:1"),
        bundle_digest: desktop_app::test_id(format!("digest-{}", name.to_lowercase())),
    };
    row.verdict = UsageVerdict::Candidate(candidate);
    row.load_buckets = Vec::new();
    row.evidence.harnesses = vec![
        reported(HarnessId::ClaudeCode, 0, 140),
        HarnessUsageReport {
            harness: HarnessId::Gemini,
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
        select_group_label("Unused (4)", 4, 4),
        "Select all Unused (4)"
    );
    assert_eq!(
        select_group_label("Unused (122)", 8, 122),
        "Select the 8 shown in Unused (122)",
        "select-all names only the rows it selects"
    );
    assert_eq!(show_more_label(1_203), "Show 1,203 more");
}

#[test]
fn the_selection_bar_totals_what_turning_off_saves() {
    assert_eq!(
        selection_summary(2, 1_500),
        "2 selected, saves 1,500 tokens / session"
    );
    assert_eq!(
        selection_summary(1, 1),
        "1 selected, saves 1 token / session"
    );
    assert_eq!(
        selection_summary(3, 0),
        "3 selected",
        "nothing known to save"
    );
    assert_eq!(delete_count_label(3), "Delete 3");
    assert_eq!(turn_off_count_label(3), "Turn off 3");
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
fn keep_and_automatic_invocation_off_say_what_they_did_and_what_that_means() {
    assert_eq!(kept_notice(&["review"]), "Kept review");
    assert_eq!(kept_notice(&["a", "b", "c"]), "Kept a, b and c");
    assert_eq!(kept_notice(&["a", "b", "c", "d"]), "Kept 4 resources");
    assert_eq!(
        kept_description(1),
        "Usage won’t suggest it until it changes."
    );
    assert_eq!(
        kept_description(2),
        "Usage won’t suggest them until they change."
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
    assert_eq!(
        automatic_invocation_off_notice(&["base-ui-react"]),
        "Only when you ask: base-ui-react"
    );
    assert_eq!(
        automatic_invocation_off_description(1),
        "It’s left out of the startup list and still runs when you call it by name."
    );
    assert_eq!(
        automatic_invocation_failed(2),
        "Couldn’t change them. Try again."
    );
}

/// Five harnesses: Claude Code lists 15,456 tokens, 12,000 picked up and 3,456 not; the rest
/// have picked up all theirs but 1,000.
fn five_harnesses() -> Vec<HarnessContext> {
    [
        (HarnessId::ClaudeCode, 1_764, 15_456, 0, 12_000, 3_456),
        (HarnessId::Codex, 2_025, 15_563, 1_598, 16_161, 1_000),
        (HarnessId::Cursor, 2_025, 15_563, 1_612, 16_175, 1_000),
        (HarnessId::OpenCode, 2_025, 15_560, 1_555, 16_115, 1_000),
        (HarnessId::Pi, 2_025, 15_404, 0, 14_404, 1_000),
    ]
    .map(
        |(harness, instructions, skills, agents, picked_up, not_picked_up)| {
            let mut context = context(harness, UsageSupport::Supported, 140);
            context.instruction_tokens = instructions;
            context.skill_tokens = skills;
            context.agent_tokens = agents;
            context.picked_up_tokens = picked_up;
            context.not_picked_up_tokens = not_picked_up;
            context.idle_tokens = instructions + skills + agents;
            context
        },
    )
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

fn summary(harnesses: &[HarnessContext], reading: bool) -> ContextSummary {
    context_summary(&with_harnesses(harnesses), reading)
        .unwrap_or_else(|| panic!("the harnesses load something"))
}

fn parts(bar: &HarnessBar) -> Vec<(BarPart, u64)> {
    bar.segments
        .iter()
        .map(|segment| (segment.part, segment.tokens))
        .collect()
}

#[test]
fn every_harness_draws_a_bar_split_by_what_was_picked_up() {
    let summary = summary(&five_harnesses(), false);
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
    let claude = &summary.bars[3];
    assert_eq!(
        parts(claude),
        [
            (BarPart::Instructions, 1_764),
            (BarPart::PickedUp, 12_000),
            (BarPart::NotPickedUp, 3_456),
        ]
    );
    assert_eq!(
        claude.label,
        "Claude Code, 17,220 tokens: Instructions 1,764, Used 12,000, Unused 3,456"
    );
    assert!(
        (claude.fraction - 17_220. / 19_200.).abs() < 0.001,
        "Claude Code on Cursor's scale: {}",
        claude.fraction
    );
    assert_eq!(
        summary.bars[0].label,
        "Cursor and Codex, about 19.2k tokens each: Instructions 2k, Used 16.2k, Unused 1k"
    );
    assert_eq!(
        summary.bars[0].segments[1].tip, "Used: about 16.2k tokens each",
        "a shared row's counts are rough"
    );
    assert_eq!(segment_label(&claude.segments[2]), "Unused: 3,456 tokens");
    let whole = claude
        .segments
        .iter()
        .map(|segment| segment.fraction)
        .sum::<f32>();
    assert!((whole - 1.).abs() < 0.01, "the parts fill the bar: {whole}");
    assert_eq!(
        summary.legend,
        [
            BarPart::Instructions,
            BarPart::PickedUp,
            BarPart::NotPickedUp
        ]
    );
    assert!(summary.untracked.is_empty());
    assert_eq!(
        BarPart::ALL.map(BarPart::label),
        [
            "Instructions",
            "Used",
            "Unused",
            "Skills, agents and commands"
        ]
    );

    let mut full = five_harnesses();
    full[2].listing_budget = Some(ListingBudget {
        used_chars: 900,
        limit_chars: 1_000,
    });
    let summary = context_summary(&with_harnesses(&full), false)
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary.bars[0].warning.as_deref(),
        Some("Skill list 90% full"),
        "a skill list near its limit says so on its own row"
    );
    assert!(summary.bars[0].label.ends_with(", skill list 90% full"));
}

#[test]
fn what_isnt_split_by_use_draws_unsplit() {
    let mut harnesses = five_harnesses();
    harnesses[0].support = UsageSupport::Unsupported;
    let mixed = summary(&harnesses, false);
    assert_eq!(
        mixed
            .bars
            .iter()
            .map(|bar| bar.name.as_str())
            .collect::<Vec<_>>(),
        ["Cursor and Codex", "OpenCode", "Pi"]
    );
    let [claude] = mixed.untracked.as_slice() else {
        panic!("Claude Code is untracked: {:?}", mixed.untracked);
    };
    assert_eq!(
        parts(claude),
        [(BarPart::Instructions, 1_764), (BarPart::Listed, 15_456)]
    );
    assert!(
        (claude.fraction - 17_220. / 19_200.).abs() < 0.001,
        "on the chart's scale: {}",
        claude.fraction
    );
    assert_eq!(
        mixed.legend,
        [
            BarPart::Instructions,
            BarPart::PickedUp,
            BarPart::NotPickedUp
        ]
    );
    assert_eq!(
        mixed.untracked_legend,
        [BarPart::Instructions, BarPart::Listed],
        "the untracked group has its own key"
    );

    harnesses.truncate(1);
    let alone = summary(&harnesses, false);
    assert_eq!(
        parts(&alone.bars[0]),
        [(BarPart::Instructions, 1_764), (BarPart::Listed, 15_456)],
        "with nothing tracked, the untracked are the chart"
    );
    assert!(alone.untracked.is_empty());
    assert_eq!(alone.legend, [BarPart::Instructions, BarPart::Listed]);
    assert!(alone.untracked_legend.is_empty());

    let mut harnesses = five_harnesses();
    harnesses.truncate(1);
    let unsplit = [
        (BarPart::Instructions, 1_764),
        (BarPart::PickedUp, 12_000),
        (BarPart::Listed, 3_456),
    ];
    assert_eq!(parts(&summary(&harnesses, true).bars[0]), unsplit);
    harnesses[0].coverage = ActivityCoverageStatus::Partial;
    assert_eq!(parts(&summary(&harnesses, false).bars[0]), unsplit);
}

#[test]
fn harnesses_that_load_the_same_share_a_row() {
    let mut harnesses = five_harnesses();
    for context in &mut harnesses[1..4] {
        context.instruction_tokens = 2_025;
        context.skill_tokens = 15_563;
        context.agent_tokens = 1_612;
        context.picked_up_tokens = 16_175;
        context.idle_tokens = 19_200;
    }
    let summary = context_summary(&with_harnesses(&harnesses), false)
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

    harnesses[2].idle_tokens_at_window_start = Some(19_000);
    harnesses[3].listing_budget = Some(ListingBudget {
        used_chars: 900,
        limit_chars: 1_000,
    });
    let summary = context_summary(&with_harnesses(&harnesses), false)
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

#[test]
fn a_harness_bar_says_its_change_only_with_a_baseline() {
    let mut harnesses = five_harnesses();
    harnesses[0].idle_tokens_at_window_start = Some(17_400);
    let summary = summary(&harnesses, false);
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
            .ends_with("Unused 3,456, 180 fewer tokens than 30 days ago"),
        "{}",
        claude.label
    );
    assert_eq!(summary.bars[0].change, None);
    assert_eq!(
        context_summary(&with_harnesses(&[]), false),
        None,
        "no harness"
    );
}

#[test]
fn the_headline_says_what_a_session_starts_with() {
    let mut harnesses = five_harnesses();
    harnesses[2].support = UsageSupport::Unsupported;
    harnesses[1].idle_tokens_at_window_start = Some(16_100);
    let page = usage_page(&with_harnesses(&harnesses), &UsageHistory::Read, NOW);
    assert_eq!(
        page.headline,
        Some(Headline {
            title: "Codex starts every session with 19.2k tokens".to_owned(),
            facts: Some(
                "1k of it went unused in the last 30 days. 3,086 more tokens than 30 days \
                 ago"
                .to_owned()
            ),
        }),
        "Cursor loads as much but can't say what it picks up"
    );

    let page = usage_page(&overview(), &UsageHistory::Read, NOW);
    assert_eq!(
        page.headline.and_then(|headline| headline.facts).as_deref(),
        Some("All it lists was used in the last 30 days")
    );
    let page = usage_page(&overview(), &UsageHistory::reading(), NOW);
    assert_eq!(
        page.headline.and_then(|headline| headline.facts),
        None,
        "nothing is known not to be picked up while sessions are read"
    );

    let mut gemini = context(HarnessId::Gemini, UsageSupport::Unsupported, 0);
    gemini.picked_up_tokens = 0;
    let page = usage_page(&with_harnesses(&[gemini]), &UsageHistory::Read, NOW);
    assert_eq!(
        page.headline,
        Some(Headline {
            title: "Gemini CLI starts every session with 4.2k tokens".to_owned(),
            facts: Some(
                "Gemini CLI doesn’t report which skills it uses, so Kitling shows its cost but \
                 not what goes unused"
                    .to_owned()
            ),
        })
    );
}

#[test]
fn what_the_person_set_aside_is_said_once() {
    let mut overview = overview();
    assert_eq!(
        usage_page(&overview, &UsageHistory::Read, NOW).set_aside,
        None
    );
    let line = |overview: &UsageOverview| usage_page(overview, &UsageHistory::Read, NOW).set_aside;
    overview.held_back.off = 9;
    assert_eq!(line(&overview).as_deref(), Some("9 resources turned off"));
    overview.held_back.automatic_invocation_off = 4;
    assert_eq!(
        line(&overview).as_deref(),
        Some("9 resources turned off, 4 run only when you ask")
    );
    overview.held_back.off = 0;
    overview.held_back.automatic_invocation_off = 1;
    assert_eq!(
        line(&overview).as_deref(),
        Some("1 resource run only when you ask, so they load nothing until called")
    );
}

#[test]
fn the_page_model_holds_every_section() {
    let page = usage_page(&overview(), &UsageHistory::Read, NOW);
    assert_eq!(page.notice, None, "Claude Code reports usage");
    assert_eq!(
        page.context
            .as_ref()
            .map(|context| (context.bars.len(), context.untracked.len())),
        Some((1, 1)),
        "Cursor doesn't report usage, so it sits below Claude Code's chart"
    );
    let loads = page
        .loads
        .as_ref()
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        loads
            .groups
            .iter()
            .map(|group| (group.kind, group.open))
            .collect::<Vec<_>>(),
        [(GroupKind::Earning, true)],
        "only what earns its place, open since nothing else is"
    );
}

fn loads(overview: &UsageOverview, history: &UsageHistory) -> LoadsSection {
    loads_section(overview, history, NOW).unwrap_or_else(|| panic!("listed rows make a section"))
}

fn group(section: &LoadsSection, kind: GroupKind) -> &LoadGroup {
    section
        .groups
        .iter()
        .find(|group| group.kind == kind)
        .unwrap_or_else(|| panic!("no {kind:?} group"))
}

/// A row held back only because one harness can't confirm, though another offered it in 190
/// sessions without a use.
fn likely_unused(name: &str, idle: u64) -> UsageRow {
    let mut row = candidate(name, idle, DeletionCandidate::NeverUsed);
    row.verdict = UsageVerdict::HeldBack(HeldBack::HistoryUnread);
    row.evidence.harnesses = vec![
        reported(HarnessId::ClaudeCode, 0, 190),
        inferred(HarnessId::Codex, 40, 3, ActivityCoverageStatus::Complete),
    ];
    row
}

#[test]
fn what_wasnt_picked_up_leads_with_what_turning_it_off_saves() {
    let mut overview = overview_with_candidates();
    overview.listed.push(likely_unused("base-ui-react", 410));
    overview.listed_counts.likely_unused = 1;
    let section = loads(&overview, &UsageHistory::Read);
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (group.title.as_str(), group.meta.as_deref(), group.open))
            .collect::<Vec<_>>(),
        [
            ("Unused (4)", Some("Saves up to 2k tokens / session"), true),
            ("Used (2)", Some("200 tokens / session"), false),
        ]
    );
    assert_eq!(section.intro, None, "the group's explainer says why");
    let rows = &group(&section, GroupKind::NotPickedUp).rows;
    assert_eq!(
        rows.iter()
            .map(|row| (
                row.name.as_str(),
                row.detail.as_str(),
                row.cost.as_str(),
                row.action
            ))
            .collect::<Vec<_>>(),
        [
            (
                "seo-hreflang",
                "0 of 140 Claude Code sessions, never used",
                "1,200",
                Some(RowAction::TurnOff)
            ),
            (
                "base-ui-react",
                "0 of 190 Claude Code sessions",
                "410",
                Some(RowAction::TurnOff)
            ),
            (
                "domain-modeling-2",
                "0 of 140 Claude Code sessions, last used 40 days ago",
                "300",
                Some(RowAction::TurnOff)
            ),
            (
                "review",
                "0 of 140 Claude Code sessions, same name as the one from Git source, which \
                 was used",
                "90",
                Some(RowAction::DeleteCopy)
            ),
        ]
    );
    assert_eq!(
        rows[0].label,
        "seo-hreflang, Skill, 0 of 140 Claude Code sessions, never used, turning it off saves \
         1,200 tokens every session"
    );
    assert_eq!(
        group(&section, GroupKind::Earning)
            .rows
            .iter()
            .map(|row| (row.detail.as_str(), row.cost.as_str(), row.action))
            .collect::<Vec<_>>(),
        [
            ("1 in 35 sessions", "120", None),
            ("1 in 35 sessions", "80", None)
        ]
    );
}

#[test]
fn unused_rows_offer_the_other_answers() {
    let section = loads(&overview_with_candidates(), &UsageHistory::Read);
    assert_eq!(
        group(&section, GroupKind::NotPickedUp).rows[0]
            .choices
            .iter()
            .map(|choice| choice.label())
            .collect::<Vec<_>>(),
        ["Only when I ask", "Keep listed"]
    );

    let mut overview = overview_with_candidates();
    overview.candidates[0].kind = ResourceKind::Agent;
    overview.listed[0].kind = ResourceKind::Agent;
    let section = loads(&overview, &UsageHistory::Read);
    let agent = &group(&section, GroupKind::NotPickedUp).rows[0];
    assert!(
        !agent.saves_without_automatic_invocation,
        "an agent's automatic invocation can't be turned off"
    );
    assert_eq!(agent.choices, [ChoiceKind::Keep]);
    assert!(
        group(
            &loads(&overview_with_candidates(), &UsageHistory::Read),
            GroupKind::Earning
        )
        .rows
        .iter()
        .all(|row| row.choices.is_empty()),
        "what was used offers no choices"
    );
}

#[test]
fn cant_tell_yet_says_why_once_per_reason() {
    let mut overview = overview();
    // Gemini CLI can't report usage at all.
    overview.harnesses[1] = context(HarnessId::Gemini, UsageSupport::Unsupported, 0);
    let held = |name: &str, held: HeldBack| {
        let mut row = row(name, ResourceKind::Skill, 50, Some(900));
        row.verdict = UsageVerdict::HeldBack(held);
        row.evidence.harnesses = vec![HarnessUsageReport {
            harness: HarnessId::Gemini,
            report: HarnessReport::Unreported,
        }];
        row
    };
    overview.listed.extend([
        held("new-one", HeldBack::NotOffered),
        held("gemini-one", HeldBack::Unknown),
        held("gemini-two", HeldBack::Unknown),
        held("kept-one", HeldBack::Kept),
    ]);
    overview.listed_counts.not_judged = HeldBackCounts {
        not_offered: 1,
        unknown: 2,
        kept: 1,
        ..HeldBackCounts::default()
    };
    let section = loads(&overview, &UsageHistory::Read);
    let cant_tell = group(&section, GroupKind::CantTell);
    assert_eq!(cant_tell.title, "Not enough data yet (3)");
    assert_eq!(
        cant_tell.reasons,
        [
            "2 only reach Gemini CLI, which doesn’t report usage",
            "1 wasn’t offered in a session in the last 30 days"
        ]
    );
    let mut no_sessions = overview.clone();
    no_sessions
        .harnesses
        .push(context(HarnessId::Cursor, UsageSupport::Unsupported, 0));
    assert_eq!(
        group(
            &loads(&no_sessions, &UsageHistory::Read),
            GroupKind::CantTell
        )
        .reasons[0],
        "2 reach no harness with a session recorded yet",
        "Cursor can report usage, only not yet: they may wait on it"
    );
    assert!(!cant_tell.open);
    assert_eq!(
        cant_tell
            .rows
            .iter()
            .map(|row| (row.name.as_str(), row.detail.as_str()))
            .collect::<Vec<_>>(),
        [
            ("new-one", "Not offered in a session yet"),
            ("gemini-one", "Usage not reported"),
            ("gemini-two", "Usage not reported")
        ]
    );
    let earning = group(&section, GroupKind::Earning);
    assert_eq!(earning.title, "Used (3)", "kept earns its place");
    assert!(
        earning
            .rows
            .iter()
            .any(|row| row.detail == "Kept, so it isn’t suggested until it changes")
    );
    assert_eq!(
        section.intro,
        Some(LoadsIntro::Note {
            text: "Nothing to turn off yet. Kitling can’t judge 3 of these yet.".to_owned(),
            all_used: false,
        })
    );
}

#[test]
fn the_list_says_when_everything_earns_its_place() {
    assert_eq!(
        loads(&overview(), &UsageHistory::Read).intro,
        Some(LoadsIntro::Note {
            text: "Everything that loads was used in the last 30 days.".to_owned(),
            all_used: true,
        })
    );
}

#[test]
fn while_history_is_read_only_used_rows_show() {
    let section = loads(&overview_with_candidates(), &UsageHistory::reading());
    assert_eq!(section.intro, Some(LoadsIntro::Reading));
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (group.heading, group.open))
            .collect::<Vec<_>>(),
        [("Used so far", true)]
    );
    assert_eq!(section.status.as_deref(), Some("Reading sessions"));
}

#[test]
fn the_reading_status_names_the_harnesses_still_to_read() {
    let still = |still: Vec<HarnessId>| loads(&overview(), &UsageHistory::Reading { still }).status;
    assert_eq!(still(Vec::new()).as_deref(), Some("Reading sessions"));
    assert_eq!(
        still(vec![HarnessId::Codex]).as_deref(),
        Some("Reading Codex sessions")
    );
    assert_eq!(
        still(vec![HarnessId::Codex, HarnessId::Cursor]).as_deref(),
        Some("Reading Codex and Cursor sessions")
    );
}

#[test]
fn a_capped_group_says_how_many_it_shows() {
    let mut overview = overview_with_candidates();
    overview.candidate_count = 240;
    let section = loads(&overview, &UsageHistory::Read);
    let not_picked = group(&section, GroupKind::NotPickedUp);
    assert_eq!(not_picked.title, "Unused (240)");
    assert_eq!(not_picked.capped.as_deref(), Some("Showing 3 of 240"));
    assert_eq!(
        not_picked.meta.as_deref(),
        Some("Saves at least 1.6k tokens / session")
    );
}

#[test]
fn without_a_listing_size_the_cost_is_per_use() {
    let unsized_row = |name: &str, per_use: Option<u64>| {
        let mut row = row(name, ResourceKind::Skill, 0, per_use);
        row.verdict = UsageVerdict::HeldBack(HeldBack::Unknown);
        row
    };
    let mut overview = overview();
    overview.listed = vec![unsized_row("lint", None), unsized_row("api", Some(115))];
    overview.listed_counts = ListedCounts {
        not_judged: HeldBackCounts {
            unknown: 2,
            ..HeldBackCounts::default()
        },
        ..ListedCounts::default()
    };
    let costs = |overview: &UsageOverview| {
        group(&loads(overview, &UsageHistory::Read), GroupKind::CantTell)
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
                "api, Skill, Usage not reported, 115 tokens each use".to_owned()
            ),
            (
                "-".to_owned(),
                "lint, Skill, Usage not reported, size not known".to_owned()
            ),
        ]
    );

    let mut sized = overview;
    sized.listed[0].idle_tokens = 40;
    assert_eq!(
        costs(&sized),
        [
            (
                "40".to_owned(),
                "lint, Skill, Usage not reported, 40 tokens every session".to_owned()
            ),
            (
                "-".to_owned(),
                "api, Skill, Usage not reported, size not known".to_owned()
            ),
        ],
        "one known listing size: every row counts per session"
    );
}

#[test]
fn an_unused_row_on_thin_evidence_says_so() {
    let mut thin = candidate("thin", 2_369, DeletionCandidate::NeverUsed);
    thin.evidence.harnesses = vec![reported(HarnessId::Codex, 0, 1)];
    let mut nine = candidate("nine", 300, DeletionCandidate::NeverUsed);
    nine.evidence.harnesses = vec![reported(HarnessId::ClaudeCode, 0, 9)];
    let enough = candidate("enough", 410, DeletionCandidate::NeverUsed);
    let mut overview = overview();
    overview.candidates = vec![thin, nine, enough];
    overview.candidate_count = 3;
    let section = loads(&overview, &UsageHistory::Read);
    let rows = group(&section, GroupKind::NotPickedUp)
        .rows
        .iter()
        .map(|row| {
            (
                row.name.as_str(),
                row.detail.as_str(),
                row.low_evidence,
                row.cost.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (
                "thin",
                "0 of 1 Codex session, too few to be sure",
                true,
                "2,369"
            ),
            (
                "enough",
                "0 of 140 Claude Code sessions, never used",
                false,
                "410"
            ),
            (
                "nine",
                "0 of 9 Claude Code sessions, too few to be sure",
                true,
                "300"
            ),
        ]
    );
}

#[test]
fn how_often_reads_in_one_shape_down_the_column() {
    let used = |loads: u64, sessions: u64| {
        let mut row = row("review", ResourceKind::Skill, 80, None);
        row.verdict = UsageVerdict::Used {
            loads,
            last_at_ms: NOW,
        };
        row.evidence.harnesses = vec![reported(HarnessId::ClaudeCode, loads, sessions)];
        how_often(&row)
    };
    assert_eq!(used(1, 328), "1 in 328");
    assert_eq!(used(2, 329), "1 in 165");
    assert_eq!(used(4, 16), "1 in 4");
    assert_eq!(used(3, 7), "3 of 7 sessions");
    assert_eq!(used(7, 7), "Every session");
    assert_eq!(used(10, 12), "Most sessions");
    let mut kept = row("kept", ResourceKind::Skill, 80, None);
    kept.verdict = UsageVerdict::HeldBack(HeldBack::Kept);
    assert_eq!(how_often(&kept), "Kept");
}

#[test]
fn a_review_filters_by_the_kinds_it_holds() {
    let section = loads(&overview_with_candidates(), &UsageHistory::Read);
    let mut rows = group(&section, GroupKind::NotPickedUp).rows.clone();
    assert_eq!(
        kind_filters(rows.iter().map(|row| row.resource_kind)),
        [],
        "only Skills"
    );
    let mut agent = rows[0].clone();
    agent.resource_kind = ResourceKind::Agent;
    let mut instruction = rows[0].clone();
    instruction.resource_kind = ResourceKind::Instruction;
    rows.extend([agent, instruction]);
    let count = rows.len();
    assert_eq!(
        kind_filters(rows.iter().map(|row| row.resource_kind))
            .iter()
            .map(|filter| (filter.kind, filter.label.as_str()))
            .collect::<Vec<_>>(),
        [
            (None, format!("All {count}").as_str()),
            (
                Some(ResourceKind::Skill),
                format!("Skills {}", count - 2).as_str()
            ),
            (Some(ResourceKind::Agent), "Agents 1"),
            (Some(ResourceKind::Instruction), "Instructions 1"),
        ]
    );
}

#[test]
fn still_loading_rows_name_harnesses_and_skip_trash_for_plugins() {
    use engine::insights::usage_overview::{OffCopy, OffCopyOrigin};

    let mut user_copy = row("base-ui-react", ResourceKind::Skill, 410, None);
    user_copy.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    user_copy.off_copies = vec![OffCopy {
        harness: HarnessId::ClaudeCode,
        origin: OffCopyOrigin::UserCopy,
        path: Some("/tmp/.claude/skills/base-ui-react".to_owned()),
    }];

    let mut plugin_copy = row("code-simplifier", ResourceKind::Agent, 694, None);
    plugin_copy.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    plugin_copy.off_copies = vec![OffCopy {
        harness: HarnessId::ClaudeCode,
        origin: OffCopyOrigin::Plugin,
        path: None,
    }];

    let mut overview = overview();
    overview.listed = vec![plugin_copy, user_copy];
    overview.listed_counts.not_judged.off = 2;
    let section = loads(&overview, &UsageHistory::Read);
    let cant_tell = group(&section, GroupKind::CantTell);

    let plugin = cant_tell
        .rows
        .iter()
        .find(|row| row.name == "code-simplifier")
        .unwrap_or_else(|| panic!("plugin row present"));
    assert_eq!(plugin.still_in.as_deref(), Some("Claude Code (plugin)"));
    assert!(plugin.plugin_only);
    assert_eq!(plugin.action, None);

    let user = cant_tell
        .rows
        .iter()
        .find(|row| row.name == "base-ui-react")
        .unwrap_or_else(|| panic!("user copy row present"));
    assert_eq!(user.still_in.as_deref(), Some("Claude Code (your copy)"));
    assert!(!user.plugin_only);
    assert_eq!(user.action, Some(RowAction::TrashOffCopy));
    assert_eq!(
        user.action_tooltip.as_deref(),
        Some("Trash Claude Code copy of base-ui-react")
    );
    assert_eq!(
        user.reveal_path.as_deref(),
        Some("/tmp/.claude/skills/base-ui-react")
    );
}
