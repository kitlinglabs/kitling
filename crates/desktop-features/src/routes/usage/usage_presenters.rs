//! Every word and number the Usage page shows. The engine classifies and counts; these turn its
//! overview into copy, so the renderer only lays it out.

use crate::features::relative_time::{AgoStyle, ago};
use crate::features::resource_components::kind_label;
use crate::presenters::grouped_count as grouped;
use crate::routes::resources::resource_presenters::turn_off_label;
use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use engine::insights::activity::{ActivityCoverageStatus, ActivityWindow};
use engine::insights::usage_overview::{
    DeletionCandidate, HarnessContext, HarnessReport, HeldBack, HeldBackCounts,
    INSTRUCTION_LINES_GUIDANCE, ListingBudget, MIN_LOADS_FOR_TREND, MIN_SESSIONS_FOR_VERDICT,
    OfferGrade, OfferedSessions, ResourceOrigin, UsageEvidence, UsageOverview, UsageRow,
    UsageVerdict, is_fading, likely_unused, reported_sessions, strongest_unused_evidence,
};
use engine::mutations::DeletionSkip;
use engine::usage::UsageSupport;
use runtime::harness_catalog::display_name;
use std::fmt::Write as _;

pub(crate) const DEFAULT_PERIOD: ActivityWindow = ActivityWindow::Days30;
pub(crate) const PERIODS: [ActivityWindow; 3] = [
    ActivityWindow::Days7,
    ActivityWindow::Days30,
    ActivityWindow::Days90,
];
pub(crate) const LISTING_WARNING_PERCENT: u64 = 85;

pub(crate) const PAGE_TITLE: &str = "Usage";
pub(crate) const LOADING: &str = "Loading usage";
pub(crate) const UPDATING: &str = "Updating";
pub(crate) const REFRESH_FAILED: &str = "Couldn’t refresh";
pub(crate) const LOAD_FAILED: &str = "Couldn’t load usage";
pub(crate) const TRIM_HEADING: &str = "What you can trim";
pub(crate) const COST_HEADING: &str = "What each one costs";
pub(crate) const COST_DESCRIPTION: &str = "Tokens each one adds when it’s used";
pub(crate) const TRIM_DESCRIPTION: &str =
    "Everything listed in every session, and how much it’s used";
pub(crate) const EVERY_SESSION_COLUMN: &str = "Every session";
pub(crate) const LAST_USED_COLUMN: &str = "Last used";
pub(crate) const NAME_COLUMN: &str = "Name";
pub(crate) const TYPE_COLUMN: &str = "Type";
pub(crate) const ACTIONS_COLUMN: &str = "Actions";
pub(crate) const INSTRUCTIONS_DESCRIPTION: &str = "Applied in full at the start of every session";
pub(crate) const EACH_USE_COLUMN: &str = "Tokens each use";
pub(crate) const LENGTH_COLUMN: &str = "Length";
pub(crate) const UNKNOWN_SIZE: &str = "-";
pub(crate) const UNREPORTED: &str = "Usage not reported";
pub(crate) const INSTRUCTIONS: &str = "Instructions";
pub(crate) const SKILL_LIST: &str = "Skill list";
pub(crate) const AGENTS: &str = "Agents";
pub(crate) const SKILL_LIST_NOTE: &str = "Past the limit, skills trigger less often.";
pub(crate) const NOT_USED_HINT: &str =
    "A skill can go unused when its description doesn’t match how you ask.";
pub(crate) const EDIT_DESCRIPTION: &str = "Edit description";
pub(crate) const SHOW_FEWER: &str = "Show fewer";
pub(crate) const TRIM_ROWS_SHOWN: usize = 8;
pub(crate) const SELECT_ALL: &str = "Select all";
pub(crate) const KEEP: &str = "Keep";
pub(crate) const OPEN_IN_LIBRARY: &str = "Open in Library";
pub(crate) const DELETE: &str = "Delete";
pub(crate) const EDIT: &str = "Edit";
pub(crate) const UNDO: &str = "Undo";
pub(crate) const UNDO_FAILED: &str = "Couldn’t undo. Try again.";

pub(crate) const fn period_label(window: ActivityWindow) -> &'static str {
    match window {
        ActivityWindow::Days7 => "7 days",
        ActivityWindow::Days30 => "30 days",
        ActivityWindow::Days90 => "90 days",
        ActivityWindow::Lifetime => "All time",
    }
}

pub(crate) fn token_count(count: u64) -> String {
    match count {
        0..=99_999 => grouped(count),
        100_000..=999_499 => format!("{}k", (count + 500) / 1_000),
        _ => {
            let tenths = (count + 50_000) / 100_000;
            if tenths.is_multiple_of(10) {
                format!("{}M", tenths / 10)
            } else {
                format!("{}.{}M", tenths / 10, tenths % 10)
            }
        }
    }
}

pub(crate) fn tokens_label(count: u64) -> String {
    if count == 1 {
        "1 token".to_owned()
    } else {
        format!("{} tokens", token_count(count))
    }
}

pub(crate) fn short_count(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=99_999 => {
            let tenths = (count + 50) / 100;
            if tenths.is_multiple_of(10) {
                format!("{}k", tenths / 10)
            } else {
                format!("{}.{}k", tenths / 10, tenths % 10)
            }
        }
        _ => token_count(count),
    }
}

pub(crate) fn range_label(low: u64, high: u64) -> String {
    let (low, high) = (short_count(low), short_count(high));
    if low == high {
        low
    } else {
        format!("{low}–{high}")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeDirection {
    Fewer,
    Same,
    More,
}

/// The change under a harness's tokens: "↓ 180", "↑ 40" or "No change", with the words a
/// screen reader announces instead of the arrow and colour.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContextChange {
    pub(crate) label: String,
    pub(crate) description: String,
    pub(crate) direction: ChangeDirection,
}

const fn period_start(period: ActivityWindow) -> &'static str {
    match period {
        ActivityWindow::Days7 => "7 days ago",
        ActivityWindow::Days30 => "30 days ago",
        ActivityWindow::Days90 => "90 days ago",
        ActivityWindow::Lifetime => "when Kitling started keeping history",
    }
}

/// The change since the window started; `None` without a baseline, never a made-up zero.
pub(crate) fn change_line(
    now: u64,
    at_window_start: Option<u64>,
    period: ActivityWindow,
) -> Option<ContextChange> {
    let start = at_window_start?;
    let since = period_start(period);
    let token_noun = |count: u64| if count == 1 { "token" } else { "tokens" };
    Some(match now.cmp(&start) {
        std::cmp::Ordering::Equal => ContextChange {
            label: "No change".to_owned(),
            description: format!("No change since {since}"),
            direction: ChangeDirection::Same,
        },
        std::cmp::Ordering::Less => {
            let fewer = start - now;
            ContextChange {
                label: format!("↓ {}", token_count(fewer)),
                description: format!(
                    "{} fewer {} than {since}",
                    token_count(fewer),
                    token_noun(fewer)
                ),
                direction: ChangeDirection::Fewer,
            }
        }
        std::cmp::Ordering::Greater => {
            let more = now - start;
            ContextChange {
                label: format!("↑ {}", token_count(more)),
                description: format!(
                    "{} more {} than {since}",
                    token_count(more),
                    token_noun(more)
                ),
                direction: ChangeDirection::More,
            }
        }
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ListingMeter {
    pub(crate) label: String,
    pub(crate) fraction: f32,
    pub(crate) warning: bool,
}

pub(crate) fn listing_meter(budget: ListingBudget) -> ListingMeter {
    let percent = if budget.limit_chars == 0 {
        100
    } else {
        (u128::from(budget.used_chars) * 100 + u128::from(budget.limit_chars) / 2)
            / u128::from(budget.limit_chars)
    };
    let percent = u64::try_from(percent).unwrap_or(u64::MAX);
    ListingMeter {
        label: format!("{percent}% full"),
        fraction: ratio(budget.used_chars, budget.limit_chars),
        warning: percent >= LISTING_WARNING_PERCENT,
    }
}

const fn part_tokens(context: &HarnessContext) -> [u64; 3] {
    [
        context.instruction_tokens,
        context.skill_tokens,
        context.agent_tokens,
    ]
}

const PART_LABELS: [&str; 3] = [INSTRUCTIONS, SKILL_LIST, AGENTS];
const PART_SUBJECTS: [(&str, &str); 3] = [
    ("Your instructions", "are"),
    ("Your skill list", "is"),
    ("Your agents", "are"),
];

fn loading_harnesses(harnesses: &[HarnessContext]) -> Vec<&HarnessContext> {
    harnesses
        .iter()
        .filter(|context| context.idle_tokens > 0)
        .collect()
}

fn largest_harness<'a>(loading: &[&'a HarnessContext]) -> Option<&'a HarnessContext> {
    loading.iter().copied().reduce(|largest, context| {
        if context.idle_tokens > largest.idle_tokens {
            context
        } else {
            largest
        }
    })
}

fn largest_part(context: &HarnessContext) -> usize {
    let parts = part_tokens(context);
    (0..parts.len()).fold(0, |largest, index| {
        if parts[index] > parts[largest] {
            index
        } else {
            largest
        }
    })
}

fn fullest_listing(harnesses: &[HarnessContext]) -> Option<(&HarnessContext, ListingMeter)> {
    harnesses
        .iter()
        .filter_map(|context| Some((context, context.listing_budget?)))
        .filter(|(_, budget)| listing_meter(*budget).warning)
        .reduce(|fullest, candidate| {
            let fuller = u128::from(candidate.1.used_chars) * u128::from(fullest.1.limit_chars)
                > u128::from(fullest.1.used_chars) * u128::from(candidate.1.limit_chars);
            if fuller { candidate } else { fullest }
        })
        .map(|(context, budget)| (context, listing_meter(budget)))
}

const fn part_of(kind: ResourceKind) -> usize {
    match kind {
        ResourceKind::Instruction => 0,
        ResourceKind::Skill | ResourceKind::Command => 1,
        ResourceKind::Agent => 2,
    }
}

/// About how much of each part of `context` the suggested deletions are: each candidate that
/// reaches the harness counts its listing, never more than the part holds. An estimate, since a
/// row's listing is its largest across harnesses.
fn suggested_tokens(context: &HarnessContext, candidates: &[UsageRow]) -> [u64; 3] {
    let mut parts = [0_u64; 3];
    for row in candidates.iter().filter(|row| {
        row.evidence
            .harnesses
            .iter()
            .any(|report| report.harness == context.harness)
    }) {
        parts[part_of(row.kind)] += row.idle_tokens;
    }
    let whole = part_tokens(context);
    [0, 1, 2].map(|index| parts[index].min(whole[index]))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Headline {
    pub(crate) title: String,
    pub(crate) detail: String,
    pub(crate) warning: bool,
}

fn candidates_noun(candidates: &[UsageRow], count: usize) -> String {
    let noun = match candidates.first().map(|row| row.kind) {
        Some(kind) if candidates.iter().all(|row| row.kind == kind) => {
            kind_label(kind).to_lowercase()
        }
        _ => "resource".to_owned(),
    };
    if count == 1 { noun } else { format!("{noun}s") }
}

pub(crate) fn headline(overview: &UsageOverview) -> Option<Headline> {
    let harnesses = overview.harnesses.as_slice();
    let loading = loading_harnesses(harnesses);
    let largest = largest_harness(&loading)?;
    if let Some((context, meter)) = fullest_listing(harnesses) {
        return Some(Headline {
            title: format!(
                "{}’s skill list is {}",
                display_name(context.harness),
                meter.label
            ),
            detail: SKILL_LIST_NOTE.to_owned(),
            warning: true,
        });
    }
    let frees = loading
        .iter()
        .map(|context| suggested_tokens(context, &overview.candidates).iter().sum())
        .max()
        .unwrap_or(0_u64);
    if frees > 0 {
        let count = overview.candidate_count.max(overview.candidates.len());
        let when = match overview.window {
            ActivityWindow::Lifetime => String::new(),
            bounded => format!(" {}", period_phrase(bounded)),
        };
        return Some(Headline {
            title: format!(
                "{} {} you haven’t used{when} {} in every session",
                grouped(count as u64),
                candidates_noun(&overview.candidates, count),
                if count == 1 { "loads" } else { "load" }
            ),
            detail: format!(
                "Deleting {} frees up to {} tokens in every session",
                if count == 1 { "it" } else { "them" },
                short_count(frees)
            ),
            warning: false,
        });
    }
    let part = largest_part(largest);
    let (subject, verb) = PART_SUBJECTS[part];
    let amount = if part_tokens(largest)[part] == largest.idle_tokens {
        "all"
    } else if part_tokens(largest)[part] * 2 > largest.idle_tokens {
        "most"
    } else {
        "the largest part"
    };
    let span = |value: &dyn Fn(&HarnessContext) -> u64| {
        let values = loading.iter().map(|context| value(context));
        range_label(values.clone().min().unwrap_or(0), values.max().unwrap_or(0))
    };
    let place = match loading.as_slice() {
        [only] => format!("in {}", display_name(only.harness)),
        many => format!("in each of your {} harnesses", many.len()),
    };
    Some(Headline {
        title: format!("{subject} {verb} {amount} of what loads before you type"),
        detail: format!(
            "{} of {} tokens at session start {place}",
            span(&|context| part_tokens(context)[part]),
            span(&|context| context.idle_tokens),
        ),
        warning: false,
    })
}

pub(crate) const SUGGESTED_PART: &str = "Suggested to delete";

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarSegment {
    pub(crate) part: usize,
    pub(crate) suggested: bool,
    pub(crate) tokens: u64,
    pub(crate) fraction: f32,
    pub(crate) label: Option<String>,
    pub(crate) tip: String,
}

const LABELLED_SHARE: f32 = 0.08;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HarnessBar {
    pub(crate) harness: HarnessId,
    pub(crate) name: &'static str,
    pub(crate) total: String,
    pub(crate) fraction: f32,
    pub(crate) segments: Vec<BarSegment>,
    pub(crate) change: Option<ContextChange>,
    pub(crate) label: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LegendEntry {
    pub(crate) part: usize,
    pub(crate) suggested: bool,
    pub(crate) label: &'static str,
}

fn harness_bar(
    context: &HarnessContext,
    candidates: &[UsageRow],
    largest: u64,
    period: ActivityWindow,
) -> HarnessBar {
    let name = display_name(context.harness);
    let whole = part_tokens(context);
    let suggested = suggested_tokens(context, candidates);
    let meter = context.listing_budget.map(listing_meter);
    let fraction = ratio(context.idle_tokens, largest);
    let segments = (0..whole.len())
        .flat_map(|part| {
            [
                (part, false, whole[part] - suggested[part]),
                (part, true, suggested[part]),
            ]
        })
        .filter(|(_, _, tokens)| *tokens > 0)
        .map(|(part, suggested, tokens)| {
            let share = ratio(tokens, context.idle_tokens);
            let mut segment = BarSegment {
                part,
                suggested,
                tokens,
                fraction: share,
                label: (share * fraction >= LABELLED_SHARE).then(|| short_count(tokens)),
                tip: String::new(),
            };
            segment.tip = segment_label(&segment);
            if let Some(meter) = meter.as_ref().filter(|_| part == 1 && !suggested) {
                let _ = write!(segment.tip, ", {}", meter.label);
            }
            segment
        })
        .collect();
    let parts = (0..whole.len())
        .filter(|part| whole[*part] > 0)
        .map(|part| {
            let mut text = format!("{} {}", PART_LABELS[part], token_count(whole[part]));
            if suggested[part] > 0 {
                let _ = write!(
                    text,
                    " (about {} suggested to delete)",
                    token_count(suggested[part])
                );
            }
            text
        })
        .collect::<Vec<_>>()
        .join(", ");
    let change = change_line(
        context.idle_tokens,
        context.idle_tokens_at_window_start,
        period,
    );
    let mut label = format!("{name}, {}: {parts}", tokens_label(context.idle_tokens));
    if let Some(meter) = &meter {
        let _ = write!(label, ", skill list {}", meter.label);
    }
    if let Some(change) = &change {
        let _ = write!(label, ", {}", change.description);
    }
    HarnessBar {
        harness: context.harness,
        name,
        total: short_count(context.idle_tokens),
        fraction,
        segments,
        change,
        label,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextSummary {
    pub(crate) bars: Vec<HarnessBar>,
    pub(crate) legend: Vec<LegendEntry>,
}

pub(crate) fn context_summary(overview: &UsageOverview) -> Option<ContextSummary> {
    let mut loading = loading_harnesses(&overview.harnesses);
    let largest = largest_harness(&loading)?;
    let largest_idle = largest.idle_tokens;
    loading.sort_by_key(|context| std::cmp::Reverse(context.idle_tokens));
    let bars = loading
        .iter()
        .map(|context| harness_bar(context, &overview.candidates, largest_idle, overview.window))
        .collect::<Vec<HarnessBar>>();
    let drawn = |part: usize, suggested: bool| {
        bars.iter().any(|bar| {
            bar.segments
                .iter()
                .any(|segment| segment.part == part && segment.suggested == suggested)
        })
    };
    let mut legend = (0..PART_LABELS.len())
        .filter(|part| drawn(*part, false) || drawn(*part, true))
        .map(|part| LegendEntry {
            part,
            suggested: false,
            label: PART_LABELS[part],
        })
        .collect::<Vec<_>>();
    if let Some(part) = (0..PART_LABELS.len()).find(|part| drawn(*part, true)) {
        legend.push(LegendEntry {
            part,
            suggested: true,
            label: SUGGESTED_PART,
        });
    }
    Some(ContextSummary { bars, legend })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LinesMeter {
    pub(crate) fraction: f32,
    pub(crate) over: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InstructionRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) harnesses: String,
    pub(crate) lines: Option<LinesMeter>,
    pub(crate) length: Option<String>,
    pub(crate) tokens: String,
    pub(crate) label: String,
    pub(crate) evidence: String,
}

pub(crate) fn instruction_rows(rows: &[UsageRow], now_ms: i64) -> Vec<InstructionRow> {
    rows.iter()
        .map(|row| {
            let harnesses = join_names(
                &row.evidence
                    .harnesses
                    .iter()
                    .map(|report| display_name(report.harness))
                    .collect::<Vec<_>>(),
            );
            let label = [
                Some(row.name.clone()),
                Some(harnesses.clone()).filter(|names| !names.is_empty()),
                row.instruction_lines.map(lines_label),
                Some(format!("{} every session", tokens_label(row.idle_tokens))),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            InstructionRow {
                resource_id: row.resource_id.clone(),
                name: row.name.clone(),
                harnesses,
                lines: row.instruction_lines.map(|lines| LinesMeter {
                    fraction: ratio(lines, INSTRUCTION_LINES_GUIDANCE),
                    over: lines > INSTRUCTION_LINES_GUIDANCE,
                }),
                length: row.instruction_lines.map(|lines| {
                    format!("{} / {INSTRUCTION_LINES_GUIDANCE} lines", grouped(lines))
                }),
                tokens: token_count(row.idle_tokens),
                label,
                evidence: row_evidence(row, now_ms),
            }
        })
        .collect()
}

pub(crate) fn lines_label(lines: u64) -> String {
    if lines > INSTRUCTION_LINES_GUIDANCE {
        format!(
            "{} lines, guidance is under {INSTRUCTION_LINES_GUIDANCE}",
            grouped(lines)
        )
    } else {
        format!("{} of {INSTRUCTION_LINES_GUIDANCE} lines", grouped(lines))
    }
}

fn usage_text(row: &UsageRow) -> String {
    match &row.verdict {
        UsageVerdict::Used { loads, .. } => {
            let sessions = reported_sessions(&row.evidence);
            let mut text = if sessions < MIN_SESSIONS_FOR_VERDICT {
                capitalised(&times_used(*loads))
            } else if *loads >= sessions {
                "Every session".to_owned()
            } else {
                // One or two uses are counted, not read as a rate. Beyond that, sessions per use,
                // rounded half up; one in one is most, not every, session.
                match (*loads, (sessions + loads / 2) / loads) {
                    (1, _) => format!("Once in {}", sessions_label(sessions)),
                    (2, _) => format!("Twice in {}", sessions_label(sessions)),
                    (_, 0 | 1) => "Most sessions".to_owned(),
                    (_, every) => format!("1 in {} sessions", grouped(every)),
                }
            };
            if is_fading(&row.load_buckets) {
                text.push_str(", fading");
            }
            text
        }
        UsageVerdict::Candidate(candidate) => match most_offered(row) {
            Some(offered) if offered > 0 => format!(
                "{} in {}",
                if *candidate == DeletionCandidate::NeverUsed {
                    "Never"
                } else {
                    "Not"
                },
                sessions_label(offered)
            ),
            _ => "Never used".to_owned(),
        },
        UsageVerdict::HeldBack(held) => {
            if let Some((harness, sessions)) =
                strongest_unused_evidence(row).filter(|_| likely_unused(row))
            {
                return format!(
                    "No uses in {} {} sessions",
                    grouped(sessions),
                    display_name(harness)
                );
            }
            match (held, most_offered(row)) {
                (HeldBack::Unknown, _) => UNREPORTED.to_owned(),
                (HeldBack::ProjectScope, _) => "Not tracked in projects yet".to_owned(),
                (_, Some(offered)) if offered > 0 => {
                    format!("No uses in {}", sessions_label(offered))
                }
                _ => "Not offered yet".to_owned(),
            }
        }
    }
}

fn most_offered(row: &UsageRow) -> Option<u64> {
    row.evidence
        .harnesses
        .iter()
        .filter_map(|report| match report.report {
            HarnessReport::Reported { offered, .. } => Some(offered.sessions),
            HarnessReport::Unreported => None,
        })
        .max()
}

fn trim_note(row: &UsageRow) -> Option<String> {
    match &row.verdict {
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { used_origin, .. }) => Some(format!(
            "same name as the one from {}",
            origin_label(*used_origin)
        )),
        _ => None,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TrimDetail {
    text: String,
    harness: Option<HarnessId>,
    spoken: String,
}

fn group_of(row: &UsageRow) -> TrimGroupKind {
    TrimGroupKind::ALL
        .into_iter()
        .find(|kind| kind.holds(row))
        .unwrap_or(TrimGroupKind::TooEarly)
}

fn trim_detail(row: &UsageRow, now_ms: i64) -> TrimDetail {
    let plain = |text: String| TrimDetail {
        text,
        harness: None,
        spoken: usage_text(row),
    };
    match (&row.verdict, group_of(row)) {
        (UsageVerdict::Candidate(DeletionCandidate::LastUsed { at_ms }), _) => {
            let ago = ago(*at_ms, now_ms, AgoStyle::Days);
            TrimDetail {
                text: capitalised(&ago),
                harness: None,
                spoken: format!("last used {ago}"),
            }
        }
        (UsageVerdict::Candidate(_), _) => TrimDetail {
            text: "Never".to_owned(),
            harness: None,
            spoken: "never used".to_owned(),
        },
        (UsageVerdict::Used { loads, .. }, _) => {
            let sessions = reported_sessions(&row.evidence);
            let mut text = if sessions == 0 {
                times_used(*loads)
            } else if *loads >= sessions {
                "All".to_owned()
            } else if *loads <= 2 || sessions < MIN_SESSIONS_FOR_VERDICT {
                format!("{} of {}", grouped(*loads), grouped(sessions))
            } else {
                match (sessions + loads / 2) / loads {
                    0 | 1 => "Most".to_owned(),
                    every => format!("1 in {}", grouped(every)),
                }
            };
            if is_fading(&row.load_buckets) {
                text.push_str(", fading");
            }
            plain(text)
        }
        (_, TrimGroupKind::LikelyUnused) => match strongest_unused_evidence(row) {
            Some((harness, sessions)) => TrimDetail {
                text: grouped(sessions),
                harness: Some(harness),
                spoken: usage_text(row),
            },
            None => plain(usage_text(row)),
        },
        (UsageVerdict::HeldBack(HeldBack::Unknown), _) => plain("Not reported".to_owned()),
        (UsageVerdict::HeldBack(HeldBack::ProjectScope), _) => plain("Projects only".to_owned()),
        (UsageVerdict::HeldBack(_), _) => plain(grouped(most_offered(row).unwrap_or(0))),
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn loads(row: &UsageRow) -> u64 {
    match row.verdict {
        UsageVerdict::Used { loads, .. } => loads,
        _ => row
            .evidence
            .harnesses
            .iter()
            .map(|report| match report.report {
                HarnessReport::Reported { loads, .. } => loads,
                HarnessReport::Unreported => 0,
            })
            .sum(),
    }
}

fn times_used(loads: u64) -> String {
    match loads {
        0 => "not used".to_owned(),
        1 => "used once".to_owned(),
        _ => format!("used {} times", grouped(loads)),
    }
}

/// "Used 12 times", "Never used", "Last used 40 days ago", or why it isn't judged.
pub(crate) fn verdict_label(verdict: &UsageVerdict, now_ms: i64) -> String {
    match verdict {
        UsageVerdict::Used { loads, .. } => {
            let mut used = times_used(*loads);
            used.replace_range(..1, &used[..1].to_uppercase());
            used
        }
        UsageVerdict::Candidate(DeletionCandidate::NeverUsed) => "Never used".to_owned(),
        UsageVerdict::Candidate(DeletionCandidate::LastUsed { at_ms }) => {
            format!("Last used {}", ago(*at_ms, now_ms, AgoStyle::Days))
        }
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { .. }) => {
            "Not used, but a copy of it was".to_owned()
        }
        UsageVerdict::HeldBack(held) => held_back_label(*held).to_owned(),
    }
}

pub(crate) const fn held_back_label(held: HeldBack) -> &'static str {
    match held {
        HeldBack::Unknown => UNREPORTED,
        HeldBack::New => "Added recently",
        HeldBack::TooFewSessions => "Not enough history yet",
        HeldBack::ShortHistory => "History doesn’t cover this period",
        HeldBack::ProjectScope => "Project resource, not judged yet",
        HeldBack::Kept => "Kept",
        HeldBack::Off => "Off",
    }
}

pub(crate) fn evidence_text(evidence: &UsageEvidence) -> String {
    evidence
        .harnesses
        .iter()
        .map(|report| {
            let name = display_name(report.harness);
            match report.report {
                HarnessReport::Unreported => format!("{name} doesn’t report usage."),
                HarnessReport::Reported {
                    loads: 0,
                    offered,
                    coverage,
                    ..
                } => format!(
                    "{name}: {}{}.",
                    unused_phrase(offered),
                    coverage_suffix(coverage)
                ),
                HarnessReport::Reported {
                    loads,
                    sessions,
                    coverage,
                    ..
                } => format!(
                    "{name}: {} in {}{}.",
                    times_used(loads),
                    sessions_label(sessions),
                    coverage_suffix(coverage)
                ),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn unused_phrase(offered: OfferedSessions) -> String {
    match offered.grade {
        OfferGrade::Recorded if offered.sessions == 0 => {
            "not offered in any session yet".to_owned()
        }
        OfferGrade::Recorded => {
            format!("offered in {}, not used", sessions_label(offered.sessions))
        }
        OfferGrade::Inferred => format!(
            "in its folder for {}, not used",
            sessions_label(offered.sessions)
        ),
    }
}

fn row_evidence(row: &UsageRow, now_ms: i64) -> String {
    let verdict = verdict_label(&row.verdict, now_ms);
    let evidence = evidence_text(&row.evidence);
    if evidence.is_empty() {
        format!("{verdict}.")
    } else {
        format!("{verdict}. {evidence}")
    }
}

fn sessions_label(sessions: u64) -> String {
    if sessions == 1 {
        "1 session".to_owned()
    } else {
        format!("{} sessions", grouped(sessions))
    }
}

pub(crate) const fn coverage_suffix(coverage: ActivityCoverageStatus) -> &'static str {
    match coverage {
        ActivityCoverageStatus::Complete => "",
        ActivityCoverageStatus::Partial => ", with gaps in its history",
        ActivityCoverageStatus::Unavailable => ", history not read yet",
    }
}

pub(crate) fn footnote(harnesses: &[HarnessContext]) -> Option<String> {
    let (reporting, unreported): (Vec<_>, Vec<_>) = harnesses
        .iter()
        .partition(|context| context.support == UsageSupport::Supported);
    if reporting.is_empty() {
        return None;
    }
    let names = |contexts: &[&HarnessContext]| {
        join_names(
            &contexts
                .iter()
                .map(|context| display_name(context.harness))
                .collect::<Vec<_>>(),
        )
    };
    let recording = reporting
        .iter()
        .copied()
        .filter(|context| context.records_offered_skills)
        .collect::<Vec<_>>();
    let grades = if recording.is_empty() {
        "Each resource counts the sessions since Kitling first saw it.".to_owned()
    } else if recording.len() == reporting.len() {
        "Skills count the sessions that listed them; anything else counts the sessions since \
         Kitling first saw it."
            .to_owned()
    } else {
        format!(
            "Skills count the sessions that listed them in {}; anything else counts the \
             sessions since Kitling first saw it.",
            names(&recording)
        )
    };
    let based_on = format!(
        "Based on {} sessions on this Mac. {grades}",
        names(&reporting)
    );
    Some(match unreported.len() {
        0 => based_on,
        1 => format!("{based_on} {} doesn’t report usage.", names(&unreported)),
        _ => format!("{based_on} {} don’t report usage.", names(&unreported)),
    })
}

pub(crate) fn join_names(names: &[&str]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageNotice {
    Unavailable,
    NoSessionsYet,
    NotEnoughHistory,
}

impl UsageNotice {
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Unavailable => "Usage isn’t available",
            Self::NoSessionsYet => "No sessions recorded yet",
            Self::NotEnoughHistory => "Not enough history yet",
        }
    }

    pub(crate) fn description(self) -> String {
        match self {
            Self::Unavailable => {
                "None of your AI harnesses report what they load yet. Turn on one that does, such as Claude Code or Codex, in Settings › Harnesses."
                    .to_owned()
            }
            Self::NoSessionsYet => {
                "Use your skills in a connected AI harness, and usage will appear here as you work."
                    .to_owned()
            }
            Self::NotEnoughHistory => format!(
                "Fewer than {MIN_SESSIONS_FOR_VERDICT} sessions so far in this period. \
                 These numbers fill in as you work."
            ),
        }
    }
}

pub(crate) fn notice(overview: &UsageOverview) -> Option<UsageNotice> {
    let mut reporting = overview
        .harnesses
        .iter()
        .filter(|context| context.support == UsageSupport::Supported)
        .peekable();
    if reporting.peek().is_none() {
        let has_supported_harness = overview
            .harnesses
            .iter()
            .any(|context| runtime::harness_catalog::supports_usage(context.harness));
        return Some(if has_supported_harness {
            UsageNotice::NoSessionsYet
        } else {
            UsageNotice::Unavailable
        });
    }
    reporting
        .all(|context| context.sessions.unwrap_or(0) < MIN_SESSIONS_FOR_VERDICT)
        .then_some(UsageNotice::NotEnoughHistory)
}

pub(crate) const fn origin_label(origin: ResourceOrigin) -> &'static str {
    match origin {
        ResourceOrigin::Local => "Local",
        ResourceOrigin::Catalog => "Kitling catalog",
        ResourceOrigin::Git => "Git source",
        ResourceOrigin::Marketplace => "Marketplace",
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Trend {
    Bars(Vec<f32>),
    None,
}

/// Whether a column of What you can trim shows: one with nothing known on any row is left out
/// rather than drawn empty on every row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TrimColumn {
    Shown,
    Hidden,
}

impl TrimColumn {
    const fn when(known: bool) -> Self {
        if known { Self::Shown } else { Self::Hidden }
    }

    pub(crate) const fn is_shown(self) -> bool {
        matches!(self, Self::Shown)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TrimColumns {
    pub(crate) every_session: TrimColumn,
    pub(crate) usage: TrimColumn,
}

impl TrimColumns {
    #[cfg(test)]
    pub(crate) const ALL: Self = Self {
        every_session: TrimColumn::Shown,
        usage: TrimColumn::Shown,
    };

    fn for_rows<'a>(rows: impl IntoIterator<Item = &'a UsageRow> + Clone) -> Self {
        Self {
            every_session: TrimColumn::when(
                rows.clone().into_iter().any(|row| row.idle_tokens > 0),
            ),
            usage: TrimColumn::when(rows.into_iter().any(|row| usage_text(row) != UNREPORTED)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    pub(crate) resource_kind: ResourceKind,
    pub(crate) note: Option<String>,
    pub(crate) candidate: bool,
    pub(crate) listing: String,
    pub(crate) idle_tokens: u64,
    pub(crate) fraction: f32,
    pub(crate) detail: String,
    pub(crate) detail_harness: Option<HarnessId>,
    pub(crate) trend: Trend,
    pub(crate) trend_label: Option<String>,
    pub(crate) each_use: String,
    pub(crate) each_use_tokens: u64,
    pub(crate) label: String,
    pub(crate) detail_label: String,
    pub(crate) listing_label: String,
    pub(crate) each_use_label: String,
    pub(crate) evidence: String,
    pub(crate) edit: &'static str,
    /// The menu's item above Delete: "Turn off", or "Turn on" for a row held back because it
    /// is off; `None` for an Instruction, which is never off.
    pub(crate) turn_off: Option<&'static str>,
    pub(crate) off: bool,
}

fn period_phrase(period: ActivityWindow) -> String {
    match period {
        ActivityWindow::Lifetime => "so far".to_owned(),
        bounded => format!("in the last {}", period_label(bounded)),
    }
}

pub(crate) fn trim_row(
    row: &UsageRow,
    largest_idle_tokens: u64,
    period: ActivityWindow,
    now_ms: i64,
) -> TrimRow {
    let kind = kind_label(row.kind);
    let off = matches!(row.verdict, UsageVerdict::HeldBack(HeldBack::Off));
    let note = trim_note(row);
    let detail = trim_detail(row, now_ms);
    let (trend, trend_label) = match row.verdict {
        // Fewer loads than a trend needs draw no line: it would show no shape.
        UsageVerdict::Used {
            loads, last_at_ms, ..
        } if !row.load_buckets.is_empty() && loads >= MIN_LOADS_FOR_TREND => {
            let tallest = row.load_buckets.iter().copied().max().unwrap_or(0);
            (
                Trend::Bars(
                    row.load_buckets
                        .iter()
                        .map(|bucket| ratio(*bucket, tallest))
                        .collect(),
                ),
                Some(format!(
                    "{} {}, oldest first: {}. Last used {}.",
                    if loads == 1 {
                        "1 use".to_owned()
                    } else {
                        format!("{} uses", grouped(loads))
                    },
                    period_phrase(period),
                    row.load_buckets
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    ago(last_at_ms, now_ms, AgoStyle::Days)
                )),
            )
        }
        _ => (Trend::None, None),
    };
    let size = |tokens: Option<u64>| tokens.filter(|tokens| *tokens > 0);
    let listing = size(Some(row.idle_tokens));
    let each_use = size(row.per_use_tokens);
    let label = note
        .as_ref()
        .map_or_else(|| row.name.clone(), |note| format!("{}, {note}", row.name));
    let listing_label = listing.map_or_else(
        || "listing size not known".to_owned(),
        |tokens| format!("{} every session", tokens_label(tokens)),
    );
    let each_use_label = each_use.map_or_else(
        || "use size not known".to_owned(),
        |tokens| format!("{} each use", tokens_label(tokens)),
    );
    TrimRow {
        resource_id: row.resource_id.clone(),
        name: row.name.clone(),
        kind,
        resource_kind: row.kind,
        note,
        candidate: matches!(row.verdict, UsageVerdict::Candidate(_)),
        listing: listing.map_or_else(|| UNKNOWN_SIZE.to_owned(), token_count),
        idle_tokens: row.idle_tokens,
        fraction: ratio(row.idle_tokens, largest_idle_tokens),
        detail: detail.text,
        detail_harness: detail.harness,
        trend,
        trend_label,
        each_use: each_use.map_or_else(|| UNKNOWN_SIZE.to_owned(), token_count),
        each_use_tokens: each_use.unwrap_or(0),
        label,
        detail_label: detail.spoken,
        listing_label,
        each_use_label,
        evidence: row_evidence(row, now_ms),
        edit: if row.kind == ResourceKind::Instruction {
            EDIT
        } else {
            EDIT_DESCRIPTION
        },
        turn_off: (row.kind != ResourceKind::Instruction).then_some(turn_off_label(off)),
        off,
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum TrimGroupKind {
    Suggested,
    Used,
    LikelyUnused,
    TooEarly,
    Kept,
}

impl TrimGroupKind {
    pub(crate) const ALL: [Self; 5] = [
        Self::Suggested,
        Self::Used,
        Self::LikelyUnused,
        Self::TooEarly,
        Self::Kept,
    ];

    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Suggested => "Suggested to delete",
            Self::Used => "Used",
            Self::LikelyUnused => "Likely unused",
            Self::TooEarly => "Too early to tell",
            Self::Kept => "Kept",
        }
    }

    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Suggested => "suggested",
            Self::Used => "used",
            Self::LikelyUnused => "likely-unused",
            Self::TooEarly => "too-early",
            Self::Kept => "kept",
        }
    }

    pub(crate) const fn detail_column(self) -> &'static str {
        match self {
            Self::Suggested => LAST_USED_COLUMN,
            Self::Used => "Sessions used",
            Self::LikelyUnused => "Unused sessions",
            Self::TooEarly | Self::Kept => "Sessions offered",
        }
    }

    fn holds(self, row: &UsageRow) -> bool {
        match (self, &row.verdict) {
            (Self::Suggested, UsageVerdict::Candidate(_))
            | (Self::Used, UsageVerdict::Used { .. })
            | (Self::Kept, UsageVerdict::HeldBack(HeldBack::Kept)) => true,
            (Self::LikelyUnused, UsageVerdict::HeldBack(_)) => likely_unused(row),
            (Self::TooEarly, UsageVerdict::HeldBack(held)) => {
                *held != HeldBack::Kept && !likely_unused(row)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimGroup {
    pub(crate) kind: TrimGroupKind,
    pub(crate) heading: &'static str,
    pub(crate) count: String,
    pub(crate) title: String,
    pub(crate) description: Option<String>,
    pub(crate) reasons: Vec<String>,
    pub(crate) rows: Vec<TrimRow>,
    /// [`Self::rows`]' places by what each listing adds to every session, and by what one use
    /// loads, most first: sorted once as the page is derived, never on a frame.
    pub(crate) by_every_session: Vec<usize>,
    pub(crate) by_each_use: Vec<usize>,
    pub(crate) showing: Option<String>,
    pub(crate) show_all: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimSection {
    pub(crate) status: Option<String>,
    pub(crate) columns: TrimColumns,
    pub(crate) groups: Vec<TrimGroup>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UsageHistory {
    Reading { still: Vec<HarnessId> },
    Read,
}

#[cfg(test)]
impl UsageHistory {
    pub(crate) const fn reading() -> Self {
        Self::Reading { still: Vec::new() }
    }
}

pub(crate) const READING_HISTORY: &str =
    "Reading your sessions. Unused resources appear when it’s done.";

fn reading_status(still: &[HarnessId]) -> String {
    if still.is_empty() {
        return READING_HISTORY.to_owned();
    }
    format!(
        "Still reading {} sessions. Unused resources appear when it’s done.",
        join_names(
            &still
                .iter()
                .map(|harness| display_name(*harness))
                .collect::<Vec<_>>()
        )
    )
}

fn too_early_reasons(counts: &HeldBackCounts, period: ActivityWindow) -> Vec<String> {
    let added = format!("added {}", period_phrase(period));
    let too_few = format!(
        "offered in fewer than {MIN_SESSIONS_FOR_VERDICT} sessions or with gaps in a harness’s \
         history"
    );
    [
        (counts.new, added.as_str()),
        (counts.too_few_sessions, too_few.as_str()),
        (
            counts.short_history,
            "on a harness with less history than this period",
        ),
        (counts.unknown, "not on a harness that reports usage"),
        (counts.project_scope, "only in projects"),
    ]
    .into_iter()
    .filter(|(count, _)| *count > 0)
    .map(|(count, reason)| format!("{} {reason}", grouped(count as u64)))
    .collect()
}

fn places_by(rows: &[TrimRow], key: fn(&TrimRow) -> u64) -> Vec<usize> {
    let mut places = (0..rows.len()).collect::<Vec<_>>();
    places.sort_by_key(|&place| std::cmp::Reverse(key(&rows[place])));
    places
}

/// What you can trim: suggested deletions, then the used rows (most used first), the likely
/// unused, those too early to tell, and the kept, each group only when it holds anything. While
/// history is read only the used rows show, under a status line. `None` when nothing is listed.
pub(crate) fn trim_section(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> Option<TrimSection> {
    if overview.listed.is_empty() && overview.candidates.is_empty() {
        return None;
    }
    let counts = &overview.listed_counts;
    let largest = overview
        .listed
        .iter()
        .chain(&overview.candidates)
        .map(|row| row.idle_tokens)
        .max()
        .unwrap_or(0);
    let columns = TrimColumns::for_rows(overview.listed.iter().chain(&overview.candidates));
    let groups = TrimGroupKind::ALL
        .into_iter()
        .filter(|kind| *history == UsageHistory::Read || *kind == TrimGroupKind::Used)
        .filter_map(|kind| {
            let (count, description) = match kind {
                TrimGroupKind::Suggested => (
                    overview.candidate_count,
                    Some(format!(
                        "Not used {}. {NOT_USED_HINT}",
                        period_phrase(overview.window)
                    )),
                ),
                TrimGroupKind::Used => (counts.used, None),
                TrimGroupKind::LikelyUnused => (
                    counts.likely_unused,
                    Some(format!(
                        "No uses in {MIN_SESSIONS_FOR_VERDICT} or more sessions of a harness, but \
                     not every harness can confirm it yet"
                    )),
                ),
                TrimGroupKind::TooEarly => {
                    (counts.not_judged.total() - counts.not_judged.kept, None)
                }
                TrimGroupKind::Kept => (
                    counts.not_judged.kept,
                    Some(kept_description(counts.not_judged.kept).to_owned()),
                ),
            };
            if count == 0 {
                return None;
            }
            let source = if kind == TrimGroupKind::Suggested {
                &overview.candidates
            } else {
                &overview.listed
            };
            let mut rows = source
                .iter()
                .filter(|row| kind.holds(row))
                .collect::<Vec<_>>();
            if kind == TrimGroupKind::Used {
                rows.sort_by_key(|row| std::cmp::Reverse(loads(row)));
            }
            let heading = if *history == UsageHistory::Read {
                kind.heading()
            } else {
                "Used so far"
            };
            let count_text = grouped(count as u64);
            let shown = rows.len();
            let rows = rows
                .into_iter()
                .map(|row| trim_row(row, largest, overview.window, now_ms))
                .collect::<Vec<_>>();
            Some(TrimGroup {
                kind,
                heading,
                title: format!("{heading} · {count_text}"),
                count: count_text,
                description,
                reasons: if kind == TrimGroupKind::TooEarly {
                    too_early_reasons(&counts.not_judged, overview.window)
                } else {
                    Vec::new()
                },
                show_all: show_all_label(shown, count),
                showing: (count > shown).then(|| {
                    format!(
                        "Showing {} of {}",
                        grouped(shown as u64),
                        grouped(count as u64)
                    )
                }),
                by_every_session: places_by(&rows, |row| row.idle_tokens),
                by_each_use: places_by(&rows, |row| row.each_use_tokens),
                rows,
            })
        })
        .collect();
    Some(TrimSection {
        status: match history {
            UsageHistory::Reading { still } => Some(reading_status(still)),
            UsageHistory::Read => None,
        },
        columns,
        groups,
    })
}

pub(crate) fn segment_label(segment: &BarSegment) -> String {
    let part = PART_LABELS.get(segment.part).copied().unwrap_or(SKILL_LIST);
    if segment.suggested {
        format!(
            "{part}, suggested to delete: about {}",
            tokens_label(segment.tokens)
        )
    } else {
        format!("{part}: {}", tokens_label(segment.tokens))
    }
}

pub(crate) fn sort_label(column: &str, active: bool) -> String {
    if active {
        format!("Sorted by {column}, largest first")
    } else {
        format!("Sort by {column}, largest first")
    }
}

pub(crate) fn select_row_label(name: &str) -> String {
    format!("Select {name}")
}

pub(crate) fn more_label(name: &str) -> String {
    format!("More for {name}")
}

pub(crate) fn edit_label(name: &str) -> String {
    format!("Edit {name}")
}

pub(crate) fn selection_summary(count: usize, idle_tokens: u64) -> String {
    format!(
        "{count} selected · frees {} a session",
        tokens_label(idle_tokens)
    )
}

pub(crate) fn show_all_label(shown: usize, total: usize) -> String {
    if shown < total {
        format!(
            "Show {} of {}",
            grouped(shown as u64),
            grouped(total as u64)
        )
    } else {
        format!("Show all {}", grouped(shown as u64))
    }
}

pub(crate) fn delete_count_label(count: usize) -> String {
    format!("Delete {count}")
}

fn named_or_counted(names: &[&str]) -> String {
    if names.len() <= 3 {
        join_names(names)
    } else {
        format!("these {} resources", names.len())
    }
}

/// The bulk Delete sheet's line naming the harnesses that can't report whether they use the
/// Resources, or `None` when every harness can.
pub(crate) fn unreported_line(unreported: &[&str]) -> Option<String> {
    match unreported {
        [] => None,
        [only] => Some(format!("Kitling can’t see whether {only} uses them.")),
        _ => Some(format!(
            "Kitling can’t see whether {} use them.",
            join_names(unreported)
        )),
    }
}

pub(crate) fn deletion_report(
    deleted: &[String],
    skipped: &[(String, DeletionSkip)],
    left: &[String],
    reason: Option<&str>,
) -> String {
    let names =
        |names: &[String]| named_or_counted(&names.iter().map(String::as_str).collect::<Vec<_>>());
    let mut report = Vec::new();
    if !deleted.is_empty() {
        report.push(format!("Deleted {}.", names(deleted)));
    }
    let mut skipped = skipped.iter().collect::<Vec<_>>();
    skipped.sort_by_key(|(_, why)| match why {
        DeletionSkip::Changed => 0,
        DeletionSkip::PlanExpired => 1,
    });
    for group in skipped.chunk_by(|(_, left), (_, right)| left == right) {
        let group_names = group
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>();
        if let Some((_, why)) = group.first() {
            report.push(skipped_line(&group_names, *why));
        }
    }
    if !left.is_empty() {
        report.push(format!("Didn’t delete {}.", names(left)));
    }
    report.extend(reason.map(str::to_owned));
    report.join(" ")
}

fn skipped_line(names: &[&str], why: DeletionSkip) -> String {
    let one = names.len() == 1;
    let why = match why {
        DeletionSkip::Changed if one => "it changed since you confirmed",
        DeletionSkip::Changed => "they changed since you confirmed",
        DeletionSkip::PlanExpired if one => "its check expired, so delete it again",
        DeletionSkip::PlanExpired => "their checks expired, so delete them again",
    };
    format!("Didn’t delete {}: {why}.", named_or_counted(names))
}

pub(crate) fn kept_notice(names: &[&str]) -> String {
    match names {
        [] => "Kept".to_owned(),
        _ if names.len() <= 3 => format!("Kept {}", join_names(names)),
        _ => format!("Kept {} resources", names.len()),
    }
}

pub(crate) const fn keep_failed(count: usize) -> &'static str {
    if count == 1 {
        "Couldn’t keep it. Try again."
    } else {
        "Couldn’t keep them. Try again."
    }
}

pub(crate) const fn kept_description(count: usize) -> &'static str {
    if count == 1 {
        "Usage won’t suggest deleting it until it changes."
    } else {
        "Usage won’t suggest deleting them until they change."
    }
}

pub(crate) fn not_kept_line(names: &[&str]) -> String {
    let changed = if names.len() == 1 {
        "it changed since it was shown"
    } else {
        "they changed since they were shown"
    };
    format!("Didn’t keep {}: {changed}.", named_or_counted(names))
}

pub(crate) fn read_failure(error: &str) -> &'static str {
    tracing::warn!(action = "load usage", error, "operation failed");
    LOAD_FAILED
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsagePage {
    pub(crate) notice: Option<UsageNotice>,
    pub(crate) headline: Option<Headline>,
    pub(crate) context: Option<ContextSummary>,
    pub(crate) trim: Option<TrimSection>,
    pub(crate) instructions: Vec<InstructionRow>,
    pub(crate) footnote: Option<String>,
}

pub(crate) fn usage_page(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> UsagePage {
    // "Fewer than 10 sessions so far" can't be said while the sessions are still being read.
    let notice = notice(overview).filter(|notice| {
        *history == UsageHistory::Read
            || !matches!(
                notice,
                UsageNotice::NotEnoughHistory | UsageNotice::NoSessionsYet
            )
    });
    UsagePage {
        notice,
        headline: headline(overview),
        context: context_summary(overview),
        trim: trim_section(overview, history, now_ms),
        instructions: instruction_rows(&overview.instructions, now_ms),
        footnote: footnote(&overview.harnesses),
    }
}

/// `value` as a share of `max`, 0 to 1; a non-zero value never draws as nothing.
fn ratio(value: u64, max: u64) -> f32 {
    if max == 0 || value == 0 {
        return 0.;
    }
    #[allow(
        clippy::cast_precision_loss,
        reason = "a bar length needs no more than f32 precision"
    )]
    let fraction = value as f32 / max as f32;
    fraction.clamp(0.02, 1.)
}

#[cfg(test)]
#[path = "usage_presenters_tests.rs"]
pub(crate) mod tests;
