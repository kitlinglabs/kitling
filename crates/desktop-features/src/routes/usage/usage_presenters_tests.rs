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

/// A harness that recorded offering the Resource in every one of its sessions.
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

/// A harness that infers it offered the Resource in `offered` of its `sessions`.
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

/// Claude Code reporting 140 sessions, Cursor unreported, one Instruction, and two used Resources
/// that are listed every session.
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
        (HeldBack::TooFewSessions, "Not enough history yet"),
        (HeldBack::ShortHistory, "History doesn’t cover this period"),
        (HeldBack::ProjectScope, "Project resource, not judged yet"),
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

/// An unused row says how the sessions it was offered in are known: a list the harness
/// recorded, or the time Kitling first saw it in the harness's folder.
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
fn the_footnote_names_who_reports_and_who_does_not() {
    let claude = context(HarnessId::ClaudeCode, UsageSupport::Supported, 140);
    let codex = context(HarnessId::Codex, UsageSupport::Supported, 20);
    let recording = |mut context: HarnessContext| {
        context.records_offered_skills = true;
        context
    };
    assert_eq!(
        footnote(&[recording(claude.clone()), recording(codex.clone())]).as_deref(),
        Some(
            "Based on Claude Code and Codex sessions on this Mac. Skills count the sessions \
             that listed them; anything else counts the sessions since Kitling first saw it."
        )
    );
    assert_eq!(
        footnote(&[recording(claude.clone()), codex.clone()]).as_deref(),
        Some(
            "Based on Claude Code and Codex sessions on this Mac. Skills count the sessions \
             that listed them in Claude Code; anything else counts the sessions since Kitling \
             first saw it."
        )
    );
    let cursor = context(HarnessId::Cursor, UsageSupport::Unsupported, 0);
    let opencode = context(HarnessId::OpenCode, UsageSupport::Unsupported, 0);
    assert_eq!(
        footnote(std::slice::from_ref(&claude)).as_deref(),
        Some(
            "Based on Claude Code sessions on this Mac. Each resource counts the sessions since \
             Kitling first saw it."
        )
    );
    assert_eq!(
        footnote(&[claude.clone(), codex, cursor.clone()]).as_deref(),
        Some(
            "Based on Claude Code and Codex sessions on this Mac. Each resource counts the \
             sessions since Kitling first saw it. Cursor doesn’t report usage."
        )
    );
    assert_eq!(
        footnote(&[claude, cursor.clone(), opencode]).as_deref(),
        Some(
            "Based on Claude Code sessions on this Mac. Each resource counts the sessions since \
             Kitling first saw it. Cursor and OpenCode don’t report usage."
        )
    );
    assert_eq!(footnote(&[cursor]), None);
    assert_eq!(footnote(&[]), None);
}

#[test]
fn the_page_notices_missing_support_and_thin_history() {
    let mut overview = overview();
    assert_eq!(notice(&overview), None);

    overview.harnesses[0].sessions = Some(MIN_SESSIONS_FOR_VERDICT - 1);
    assert_eq!(notice(&overview), Some(UsageNotice::NotEnoughHistory));
    overview
        .harnesses
        .push(context(HarnessId::Codex, UsageSupport::Supported, 10));
    assert_eq!(notice(&overview), None, "one harness with enough is enough");

    overview
        .harnesses
        .retain(|context| context.support == UsageSupport::Unsupported);
    assert_eq!(notice(&overview), Some(UsageNotice::Unavailable));
    overview.harnesses.clear();
    assert_eq!(notice(&overview), Some(UsageNotice::Unavailable));

    assert_eq!(UsageNotice::Unavailable.title(), "Usage isn’t available");
    assert_eq!(
        UsageNotice::Unavailable.description(),
        "None of your AI harnesses report what they load yet. Turn on one that does, such as Claude Code or Codex, in Settings › Harnesses."
    );
    assert_eq!(
        UsageNotice::NotEnoughHistory.title(),
        "Not enough history yet"
    );
    assert_eq!(
        UsageNotice::NotEnoughHistory.description(),
        "Fewer than 10 sessions so far in this period. These numbers fill in as you work."
    );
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

/// [`overview`] with three candidates, which are listed with the used rows by idle cost.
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
    assert_eq!((SELECT_ALL, UNDO), ("Select all", "Undo"));
    assert_eq!(show_all_label(1_340, 1_340), "Show all 1,340");
}

#[test]
fn the_selection_bar_totals_what_deleting_frees() {
    assert_eq!(
        selection_summary(2, 1_500),
        "2 selected · frees 1,500 tokens a session"
    );
    assert_eq!(
        selection_summary(1, 1),
        "1 selected · frees 1 token a session"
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

/// A run that skipped Resources names them grouped by why, after what went and before what a
/// stop left.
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
    assert_eq!(UNDO_FAILED, "Couldn’t undo. Try again.");
    assert_eq!(
        not_kept_line(&["review"]),
        "Didn’t keep review: it changed since it was shown."
    );
    assert_eq!(
        not_kept_line(&["a", "b", "c", "d"]),
        "Didn’t keep these 4 resources: they changed since they were shown."
    );
}

/// The five harnesses of a real Library: Claude Code without agents, the rest with them, all
/// with a skill list of about 15.5k tokens.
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
fn headline_numbers_are_short() {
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

/// `harnesses` with nothing suggested to delete.
fn with_harnesses(harnesses: &[HarnessContext]) -> UsageOverview {
    UsageOverview {
        harnesses: harnesses.to_vec(),
        ..overview()
    }
}

/// A suggested deletion of `idle` listing tokens that `harnesses` offer.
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

/// `harnesses` with `candidates` suggested, of `count` in all.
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

/// Without suggestions, the headline names the part of the context that loads the most, in the
/// harness that loads the most, and how big it is in every harness.
#[test]
fn the_headline_names_what_loads_the_most() {
    assert_eq!(
        headline(&with_harnesses(&five_harnesses())),
        Some(Headline {
            title: "Your skill list is most of what loads before you type".to_owned(),
            detail: "15.4k–15.6k of 17.2k–19.2k tokens at session start in each of your 5 \
                     harnesses"
                .to_owned(),
            warning: false,
        })
    );

    // Under half is the largest part, not most; one harness is named.
    let mut claude = context(HarnessId::ClaudeCode, UsageSupport::Supported, 140);
    claude.instruction_tokens = 1_900;
    claude.skill_tokens = 1_700;
    claude.agent_tokens = 580;
    let cursor = HarnessContext {
        idle_tokens: 0,
        instruction_tokens: 0,
        skill_tokens: 0,
        agent_tokens: 0,
        ..context(HarnessId::Cursor, UsageSupport::Unsupported, 0)
    };
    assert_eq!(
        headline(&with_harnesses(&[claude, cursor.clone()])),
        Some(Headline {
            title: "Your instructions are the largest part of what loads before you type"
                .to_owned(),
            detail: "1.9k of 4.2k tokens at session start in Claude Code".to_owned(),
            warning: false,
        }),
        "a harness that loads nothing is left out"
    );

    // A skill list near its limit is the headline, the fullest one first, even over suggestions.
    let mut warned = five_harnesses();
    warned[0].listing_budget = Some(ListingBudget {
        used_chars: 8_600,
        limit_chars: 10_000,
    });
    warned[1].listing_budget = Some(ListingBudget {
        used_chars: 9_200,
        limit_chars: 10_000,
    });
    let suggested = vec![offered(
        "seo",
        ResourceKind::Skill,
        296,
        &[HarnessId::Codex],
    )];
    assert_eq!(
        headline(&with_candidates(&warned, suggested, 1)),
        Some(Headline {
            title: "Codex’s skill list is 92% full".to_owned(),
            detail: "Past the limit, skills trigger less often.".to_owned(),
            warning: true,
        })
    );

    assert_eq!(headline(&with_harnesses(&[cursor])), None, "nothing loads");
    assert_eq!(headline(&with_harnesses(&[])), None);
}

/// Suggestions lead the headline: how many went unused in the period, and the most deleting
/// them frees in any one harness.
#[test]
fn the_headline_leads_with_what_deleting_frees() {
    let suggested = vec![
        offered(
            "base-ui-react",
            ResourceKind::Skill,
            410,
            &[HarnessId::ClaudeCode, HarnessId::Codex],
        ),
        offered("seo", ResourceKind::Skill, 296, &[HarnessId::Codex]),
        offered("imagegen", ResourceKind::Skill, 172, &[HarnessId::Pi]),
    ];
    assert_eq!(
        headline(&with_candidates(&five_harnesses(), suggested.clone(), 61)),
        Some(Headline {
            title: "61 skills you haven’t used in the last 30 days load in every session"
                .to_owned(),
            detail: "Deleting them frees up to 706 tokens in every session".to_owned(),
            warning: false,
        }),
        "Codex offers two of them: 410 + 296; the count is the engine's, past the cap"
    );

    let one = with_candidates(&five_harnesses(), suggested[..1].to_vec(), 1);
    assert_eq!(
        headline(&UsageOverview {
            window: ActivityWindow::Lifetime,
            ..one
        })
        .map(|headline| (headline.title, headline.detail)),
        Some((
            "1 skill you haven’t used loads in every session".to_owned(),
            "Deleting it frees up to 410 tokens in every session".to_owned()
        )),
        "all time has no period to name"
    );

    let mixed = vec![
        offered("seo", ResourceKind::Skill, 296, &[HarnessId::Codex]),
        offered("reviewer", ResourceKind::Agent, 120, &[HarnessId::Codex]),
    ];
    assert_eq!(
        headline(&with_candidates(&five_harnesses(), mixed, 2)).map(|headline| headline.title),
        Some("2 resources you haven’t used in the last 30 days load in every session".to_owned())
    );

    // Claude Code lists no agents, so an agent only it offers frees nothing there.
    let nothing = vec![offered(
        "reviewer",
        ResourceKind::Agent,
        120,
        &[HarnessId::ClaudeCode],
    )];
    assert_eq!(
        headline(&with_candidates(&five_harnesses(), nothing, 1)).map(|headline| headline.title),
        Some("Your skill list is most of what loads before you type".to_owned())
    );
}

/// One bar per harness, the largest first, all on one scale; each stretch prints its tokens
/// when it has room, and the skill list's tooltip says how full it is when known.
#[test]
fn every_harness_draws_a_bar_on_one_scale() {
    let summary = context_summary(&with_harnesses(&five_harnesses()))
        .unwrap_or_else(|| panic!("the harnesses load something"));
    assert_eq!(
        summary
            .bars
            .iter()
            .map(|bar| (bar.name, bar.total.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Cursor", "19.2k"),
            ("Codex", "19.2k"),
            ("OpenCode", "19.1k"),
            ("Pi", "17.4k"),
            ("Claude Code", "17.2k"),
        ]
    );
    assert!((summary.bars[0].fraction - 1.).abs() < f32::EPSILON);
    assert!(
        (summary.bars[4].fraction - 17_220. / 19_200.).abs() < 0.001,
        "Claude Code on Cursor's scale: {}",
        summary.bars[4].fraction
    );
    assert_eq!(
        summary.bars[4]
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
        summary.bars[4]
            .segments
            .iter()
            .map(|segment| segment.label.as_deref())
            .collect::<Vec<_>>(),
        [Some("1.8k"), Some("15.5k")]
    );
    assert_eq!(
        summary.bars[0]
            .segments
            .iter()
            .map(|segment| segment.label.as_deref())
            .collect::<Vec<_>>(),
        [Some("2k"), Some("15.6k"), Some("1.6k")]
    );
    assert_eq!(summary.bars[0].segments[1].tip, "Skill list: 15,563 tokens");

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
            .map(|segment| segment.label.as_deref())
            .collect::<Vec<_>>(),
        [Some("2k"), Some("15.2k"), None, Some("1.6k")],
        "410 tokens is about 2% of the bar: too narrow for a number"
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
    let claude = &summary.bars[4];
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

/// An Instruction is one table row: its name and the harnesses that load it, its length
/// against the guidance, and what it adds to every session.
#[test]
fn instruction_rows_measure_their_length_against_the_guidance() {
    let rows = instruction_rows(&overview().instructions, NOW);
    assert_eq!(rows[0].harnesses, "Claude Code");
    assert_eq!(rows[0].tokens, "2,400");
    assert_eq!(rows[0].lines, None, "its length is unknown");
    assert_eq!(rows[0].length, None);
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
    assert_eq!(rows[0].length.as_deref(), Some("117 / 200 lines"));
    assert_eq!(
        rows[0].lines,
        Some(LinesMeter {
            fraction: 0.585,
            over: false,
        })
    );
    assert_eq!(
        rows[0].label,
        "AGENTS.md, Claude Code and Codex, 117 of 200 lines, 900 tokens every session"
    );
    assert_eq!(rows[1].length.as_deref(), Some("264 / 200 lines"));
    assert_eq!(
        rows[1].lines,
        Some(LinesMeter {
            fraction: 1.,
            over: true,
        })
    );
    assert_eq!(
        rows[1].label,
        "CLAUDE.md, Claude Code, 264 lines, guidance is under 200, 2,400 tokens every session"
    );
}

#[test]
fn the_page_model_holds_every_section() {
    let page = usage_page(&overview(), &UsageHistory::Read, NOW);
    assert_eq!(page.notice, None);
    assert!(page.headline.is_some());
    assert_eq!(
        page.context.as_ref().map(|context| context.bars.len()),
        Some(2)
    );
    assert_eq!(
        page.trim.as_ref().map(|trim| trim.groups.len()),
        Some(1),
        "only Used"
    );
    assert_eq!(page.instructions.len(), 1);
    assert!(page.footnote.is_some());
}

/// Rows of one kind, in the order the trim list shows them.
fn group_rows(section: &TrimSection, kind: TrimGroupKind) -> Vec<&TrimRow> {
    section
        .groups
        .iter()
        .find(|group| group.kind == kind)
        .map_or_default(|group| group.rows.iter().collect())
}

/// The trim list leads with what can go, then what was used, each group titled with its count;
/// groups with nothing in them are left out.
#[test]
fn the_trim_list_groups_rows_by_what_is_known() {
    let section = trim_section(&overview_with_candidates(), &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (
                group.kind,
                group.title.as_str(),
                group.description.as_deref()
            ))
            .collect::<Vec<_>>(),
        [
            (
                TrimGroupKind::Suggested,
                "Suggested to delete · 3",
                Some(
                    "Not used in the last 30 days. A skill can go unused when its description \
                     doesn’t match how you ask."
                )
            ),
            (TrimGroupKind::Used, "Used · 2", None),
        ]
    );
    let suggested = group_rows(&section, TrimGroupKind::Suggested);
    assert_eq!(
        suggested
            .iter()
            .map(|row| (
                row.name.as_str(),
                row.note.as_deref(),
                row.listing.as_str(),
                row.detail.as_str(),
                row.each_use.as_str(),
            ))
            .collect::<Vec<_>>(),
        [
            ("seo-hreflang", None, "1,200", "Never", "4,800"),
            ("domain-modeling-2", None, "300", "40 days ago", "1,200"),
            (
                "review",
                Some("same name as the one from Git source"),
                "90",
                "Never",
                "360"
            ),
        ]
    );
    assert!(
        suggested
            .iter()
            .all(|row| row.candidate && row.trend == Trend::None),
        "the detail says it went unused; a flat line would repeat it"
    );
    assert_eq!(suggested[0].kind, "Skill");
    assert_eq!(suggested[0].resource_kind, ResourceKind::Skill);
    assert!(
        (suggested[0].fraction - 1.).abs() < f32::EPSILON,
        "the largest"
    );
    assert!((suggested[1].fraction - 0.25).abs() < 0.001);
    assert_eq!(
        (
            suggested[0].label.as_str(),
            suggested[0].listing_label.as_str(),
            suggested[0].detail_label.as_str(),
            suggested[0].each_use_label.as_str(),
        ),
        (
            "seo-hreflang",
            "1,200 tokens every session",
            "never used",
            "4,800 tokens each use"
        )
    );
    assert_eq!(suggested[0].trend_label, None);
    assert_eq!(
        suggested[0].evidence,
        "Never used. Claude Code: offered in 140 sessions, not used. Cursor doesn’t report usage."
    );
    assert_eq!(suggested[0].edit, "Edit description");

    let mut instruction = candidate("RULES.md", 10, DeletionCandidate::NeverUsed);
    instruction.kind = ResourceKind::Instruction;
    assert_eq!(
        trim_row(&instruction, 10, ActivityWindow::Days30, NOW).edit,
        "Edit"
    );
    let mut empty = overview();
    empty.listed.clear();
    assert_eq!(trim_section(&empty, &UsageHistory::Read, NOW), None);
}

/// A row's actions offer Turn off above Delete for a Skill, Agent or Command, Turn on for one
/// held back because it is off, and nothing for an Instruction, which is never off.
#[test]
fn a_row_offers_turn_off_except_for_an_instruction() {
    let trim = |row: &UsageRow| trim_row(row, 10, ActivityWindow::Days30, NOW);
    let skill = row("review", ResourceKind::Skill, 10, None);
    assert_eq!(trim(&skill).turn_off, Some("Turn off"));
    let mut off = row("review", ResourceKind::Agent, 10, None);
    off.verdict = UsageVerdict::HeldBack(HeldBack::Off);
    let off = trim(&off);
    assert_eq!((off.turn_off, off.off), (Some("Turn on"), true));
    let instruction = row("RULES.md", ResourceKind::Instruction, 10, None);
    assert_eq!(trim(&instruction).turn_off, None);
}

/// Used rows share the list's scale and lead with the most used, so the group doubles as a
/// most-used list.
#[test]
fn the_used_group_lists_the_most_used_first() {
    let section = trim_section(&overview_with_candidates(), &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    let used = group_rows(&section, TrimGroupKind::Used);
    assert_eq!(
        used.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
        ["review", "deploy"]
    );
    assert!((used[0].fraction - 0.1).abs() < 0.001, "one scale");
    let mut busier = overview_with_candidates();
    busier.listed[4].verdict = UsageVerdict::Used {
        loads: 30,
        last_at_ms: NOW,
    };
    let section = trim_section(&busier, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        group_rows(&section, TrimGroupKind::Used)
            .iter()
            .map(|row| row.name.as_str())
            .collect::<Vec<_>>(),
        ["deploy", "review"]
    );
}

/// [`overview`] listing one likely unused row, three too early to tell (for each kind of
/// reason) and one kept.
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

/// No use in enough sessions of one harness with complete history is likely unused, named with
/// its evidence; with less to go on it is too early to tell, the reasons counted once; and what
/// the person kept stays apart. Each group's detail column says what it needs to.
#[test]
fn rows_without_a_verdict_say_how_much_evidence_they_have() {
    let overview = overview_without_verdicts();
    let section = trim_section(&overview, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        section
            .groups
            .iter()
            .map(|group| (
                group.kind,
                group.title.as_str(),
                group.description.as_deref(),
                group.kind.detail_column()
            ))
            .collect::<Vec<_>>(),
        [
            (
                TrimGroupKind::LikelyUnused,
                "Likely unused · 1",
                Some(
                    "No uses in 10 or more sessions of a harness, but not every harness can \
                     confirm it yet"
                ),
                "Unused sessions"
            ),
            (
                TrimGroupKind::TooEarly,
                "Too early to tell · 3",
                None,
                "Sessions offered"
            ),
            (
                TrimGroupKind::Kept,
                "Kept · 1",
                Some("Usage won’t suggest deleting it until it changes."),
                "Sessions offered"
            ),
        ]
    );
    // Too early to tell says why as a short list, one line a reason, not one long sentence.
    assert_eq!(
        section
            .groups
            .iter()
            .find(|group| group.kind == TrimGroupKind::TooEarly)
            .map(|group| group.reasons.clone()),
        Some(vec![
            "2 added in the last 30 days".to_owned(),
            "1 not on a harness that reports usage".to_owned(),
        ])
    );
    let usage = |kind| {
        group_rows(&section, kind)
            .iter()
            .map(|row| (row.name.as_str(), row.detail.as_str(), row.detail_harness))
            .collect::<Vec<_>>()
    };
    // Each count is short, since its column says what it counts; the harness whose sessions
    // show no use is its icon.
    assert_eq!(
        usage(TrimGroupKind::LikelyUnused),
        [("likely", "140", Some(HarnessId::ClaudeCode))]
    );
    assert_eq!(
        usage(TrimGroupKind::TooEarly),
        [
            ("fresh", "3", None),
            ("unseen", "0", None),
            ("cursor", "Not reported", None),
        ]
    );
    assert_eq!(usage(TrimGroupKind::Kept), [("kept", "140", None)]);
    // The detail cell's words say it in full.
    assert_eq!(
        group_rows(&section, TrimGroupKind::LikelyUnused)[0].detail_label,
        "No uses in 140 Claude Code sessions"
    );
    assert!(
        group_rows(&section, TrimGroupKind::TooEarly)
            .iter()
            .all(|row| row.trend == Trend::None)
    );
    assert!(
        section
            .groups
            .iter()
            .flat_map(|group| &group.rows)
            .all(|row| row.note.is_none() && !row.candidate),
        "only a suggestion carries a reason line"
    );
}

/// A used row says how often against the sessions it had, in words, with its trend; a sample
/// too small for a rate says the count, and a size that isn't known is said, never drawn as 0.
#[test]
fn a_used_row_says_its_rate_and_trend() {
    let trim = |row: &UsageRow| trim_row(row, 1_200, ActivityWindow::Days30, NOW);
    let review = trim(&row("review", ResourceKind::Skill, 120, Some(900)));
    assert_eq!(
        review.detail, "1 in 35",
        "the column says it counts sessions; the cell's words say it in full"
    );
    assert_eq!(review.note, None);
    assert_eq!(
        (review.listing.as_str(), review.each_use.as_str()),
        ("120", "900")
    );
    let Trend::Bars(bars) = &review.trend else {
        panic!(
            "a used row with timed loads draws its trend: {:?}",
            review.trend
        )
    };
    assert_eq!(bars.len(), 8);
    assert!(bars[0].abs() < f32::EPSILON, "no loads, no height");
    assert!((bars[2] - 1.).abs() < f32::EPSILON, "the tallest");
    assert_eq!(
        review.trend_label.as_deref(),
        Some(
            "4 uses in the last 30 days, oldest first: 0, 0, 1, 0, 1, 1, 0, 1. Last used \
             yesterday."
        )
    );
    assert_eq!(
        (
            review.label.as_str(),
            review.listing_label.as_str(),
            review.detail_label.as_str(),
            review.each_use_label.as_str(),
        ),
        (
            "review",
            "120 tokens every session",
            "1 in 35 sessions",
            "900 tokens each use"
        )
    );
    let mut agent = row("deploy", ResourceKind::Agent, 80, None);
    agent.load_buckets = Vec::new();
    assert_eq!(
        (trim(&agent).kind, trim(&agent).resource_kind),
        ("Agent", ResourceKind::Agent)
    );

    let rate = |loads: u64, sessions: u64, buckets: Vec<u64>| {
        let mut row = row("review", ResourceKind::Skill, 120, None);
        row.verdict = UsageVerdict::Used {
            loads,
            last_at_ms: NOW,
        };
        row.evidence.harnesses = vec![reported(HarnessId::ClaudeCode, loads, sessions)];
        row.load_buckets = buckets;
        trim(&row)
    };
    assert_eq!(rate(150, 140, Vec::new()).detail, "All");
    assert_eq!(rate(100, 140, Vec::new()).detail, "Most");
    assert_eq!(rate(4, 9, Vec::new()).detail, "4 of 9", "too few sessions");
    let fading = rate(9, 155, vec![4, 3, 1, 1, 0, 0, 0, 0]);
    assert_eq!(fading.detail, "1 in 17, fading");
    assert_eq!(fading.detail_label, "1 in 17 sessions, fading");
    // One or two uses are counted, not read as a rate, and draw no trend: a line through
    // fewer than four loads shows no shape.
    let once = rate(1, 83, vec![0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(once.detail, "1 of 83");
    assert_eq!(once.trend, Trend::None);
    assert_eq!(once.trend_label, None);
    assert_eq!(
        rate(2, 140, vec![0, 0, 0, 0, 0, 1, 0, 1]).detail,
        "2 of 140"
    );
    assert_eq!(
        rate(3, 140, vec![0, 0, 0, 0, 1, 1, 0, 1]).trend,
        Trend::None,
        "three loads"
    );
    // Loads from a harness that doesn't time them draw no trend.
    let untimed = rate(4, 140, Vec::new());
    assert_eq!(untimed.trend, Trend::None);
    assert_eq!(untimed.trend_label, None);
    assert_eq!(untimed.each_use, "—");
    assert_eq!(
        (
            untimed.detail_label.as_str(),
            untimed.each_use_label.as_str()
        ),
        ("1 in 35 sessions", "use size not known")
    );

    let mut unknown = row("orphan", ResourceKind::Skill, 0, Some(400));
    unknown.load_buckets = Vec::new();
    let unknown = trim(&unknown);
    assert_eq!(unknown.listing, "—");
    assert!(unknown.fraction.abs() < f32::EPSILON);
    assert_eq!(unknown.listing_label, "listing size not known");
}

#[test]
fn a_capped_group_says_how_much_it_shows() {
    let mut capped = overview_with_candidates();
    capped.candidate_count = 1_340;
    capped.listed_counts.not_used = 1_340;
    let section = trim_section(&capped, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        section.groups[0].showing.as_deref(),
        Some("Showing 3 of 1,340")
    );
    assert_eq!(section.groups[0].title, "Suggested to delete · 1,340");
    assert_eq!(section.groups[1].showing, None, "every used row is listed");
}

/// Show all names how many rows it shows: every row of a group the engine listed whole, the
/// listed ones of the total when it capped the list.
#[test]
fn show_all_names_every_row_it_can_show() {
    assert_eq!(show_all_label(19, 19), "Show all 19");
    assert_eq!(show_all_label(200, 234), "Show 200 of 234");
    let mut capped = overview_with_candidates();
    capped.candidate_count = 1_340;
    capped.listed_counts.not_used = 1_340;
    let section = trim_section(&capped, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(section.groups[0].show_all, "Show 3 of 1,340");
    assert_eq!(section.groups[1].show_all, "Show all 2");
}

/// While the first read of session history runs, only uses can be trusted: a use found stays
/// found, but "no use yet" may still change. So only Used shows, as "so far", under a status line.
#[test]
fn while_history_is_read_only_used_rows_show() {
    let reading = trim_section(&overview_with_candidates(), &UsageHistory::reading(), NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(reading.status.as_deref(), Some(READING_HISTORY));
    assert_eq!(
        reading
            .groups
            .iter()
            .map(|group| (group.kind, group.heading, group.count.as_str()))
            .collect::<Vec<_>>(),
        [(TrimGroupKind::Used, "Used so far", "2")]
    );

    let mut nothing_used = overview();
    nothing_used.listed_counts.used = 0;
    for row in &mut nothing_used.listed {
        row.verdict = UsageVerdict::HeldBack(HeldBack::TooFewSessions);
    }
    let section = trim_section(&nothing_used, &UsageHistory::reading(), NOW)
        .unwrap_or_else(|| panic!("the status still shows"));
    assert!(section.groups.is_empty());
    assert_eq!(section.status.as_deref(), Some(READING_HISTORY));

    let read = trim_section(&overview_with_candidates(), &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(read.status, None);
    assert_eq!(
        read.groups
            .iter()
            .map(|group| (group.heading, group.count.as_str()))
            .collect::<Vec<_>>(),
        [("Suggested to delete", "3"), ("Used", "2")]
    );
}

/// "Fewer than 10 sessions so far" would be wrong while history is still being read, so the
/// notice waits; no harness reporting usage is true either way and still shows.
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
        Some(UsageNotice::Unavailable)
    );
}

/// While history is read, the status names the harnesses still to read once a pass has said
/// which; before that it says only that history is being read.
#[test]
fn the_reading_status_names_the_harnesses_still_to_read() {
    let still = |harnesses: Vec<HarnessId>| {
        trim_section(
            &overview(),
            &UsageHistory::Reading { still: harnesses },
            NOW,
        )
        .and_then(|section| section.status)
    };
    assert_eq!(still(Vec::new()).as_deref(), Some(READING_HISTORY));
    assert_eq!(
        still(vec![HarnessId::Codex]).as_deref(),
        Some("Still reading Codex sessions. Unused resources appear when it’s done.")
    );
    assert_eq!(
        still(vec![HarnessId::Codex, HarnessId::Cursor]).as_deref(),
        Some("Still reading Codex and Cursor sessions. Unused resources appear when it’s done.")
    );
}

/// With no harness reporting usage, every row would show an empty bar, "—", and "Usage not
/// reported": those columns are left out, rows and accessible names alike, and the group says
/// "not reported" once. A column with anything in it on any row stays.
#[test]
fn columns_with_nothing_known_on_any_row_are_left_out() {
    let unreported = |name: &str| {
        let mut row = row(name, ResourceKind::Skill, 0, Some(115));
        row.verdict = UsageVerdict::HeldBack(HeldBack::Unknown);
        row.load_buckets = Vec::new();
        row.evidence.harnesses = Vec::new();
        row
    };
    let mut overview = overview();
    overview.harnesses = vec![context(HarnessId::Cursor, UsageSupport::Unsupported, 0)];
    overview.listed = vec![unreported("api"), unreported("lint")];
    overview.listed_counts = ListedCounts {
        not_judged: HeldBackCounts {
            unknown: 2,
            ..HeldBackCounts::default()
        },
        ..ListedCounts::default()
    };
    let section = trim_section(&overview, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(
        section.columns,
        TrimColumns {
            every_session: TrimColumn::Hidden,
            usage: TrimColumn::Hidden,
        }
    );
    assert_eq!(
        section.groups[0].rows[0].each_use_label,
        "115 tokens each use"
    );
    // The column's header names the unit its numbers are in, as each cell's words do.
    assert!(
        section.groups[0].rows[0]
            .each_use_label
            .ends_with(&format!("115 {}", EACH_USE_COLUMN.to_lowercase())),
        "{EACH_USE_COLUMN:?} does not name the unit of {:?}",
        section.groups[0].rows[0].each_use
    );
    assert_eq!(section.groups[0].description, None);
    assert_eq!(
        section.groups[0].reasons,
        ["2 not on a harness that reports usage"]
    );

    let mut sized = overview;
    sized.listed[1].idle_tokens = 40;
    let section = trim_section(&sized, &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(section.columns.every_session, TrimColumn::Shown);
    assert_eq!(section.columns.usage, TrimColumn::Hidden);
    assert_eq!(
        section.groups[0].rows[1].listing_label,
        "40 tokens every session"
    );

    let reported = trim_section(&overview_with_candidates(), &UsageHistory::Read, NOW)
        .unwrap_or_else(|| panic!("listed rows make a section"));
    assert_eq!(reported.columns, TrimColumns::ALL);
}
