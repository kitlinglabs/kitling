//! Every word and number the Usage page shows. The engine classifies and counts; these turn its
//! overview into copy, so the renderer only lays it out.

use crate::features::relative_time::{AgoStyle, ago};
use crate::routes::resources::resource_presenters::{resource_kind_label, turn_off_label};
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

/// The period the page opens on.
pub(crate) const DEFAULT_PERIOD: ActivityWindow = ActivityWindow::Days30;
/// The periods the page offers, in the segmented control's order.
pub(crate) const PERIODS: [ActivityWindow; 3] = [
    ActivityWindow::Days7,
    ActivityWindow::Days30,
    ActivityWindow::Days90,
];
/// The skill list's fill, in percent, from which its meter is drawn as a warning.
pub(crate) const LISTING_WARNING_PERCENT: u64 = 85;

pub(crate) const PAGE_TITLE: &str = "Usage";
pub(crate) const LOADING: &str = "Loading usage";
pub(crate) const UPDATING: &str = "Updating";
/// A refresh failed while the last answer still shows, where "Updating…" sits.
pub(crate) const REFRESH_FAILED: &str = "Couldn’t refresh";
/// The full-page error's title when the first read fails; its button says Try again.
pub(crate) const LOAD_FAILED: &str = "Couldn’t load usage";
/// The full-page error's one line: a failed read changed nothing.
pub(crate) const LOAD_FAILED_DESCRIPTION: &str = "Nothing in your Library changed.";
pub(crate) const TRIM_HEADING: &str = "What you can trim";
/// The section's heading while no harness reports usage: it shows what each item costs when
/// used, which needs no sessions, and promises nothing to trim.
pub(crate) const COST_HEADING: &str = "What each one costs";
pub(crate) const COST_DESCRIPTION: &str = "Tokens each one adds when it’s used";
pub(crate) const TRIM_DESCRIPTION: &str =
    "Everything listed in every session, and how much it’s used";
pub(crate) const EVERY_SESSION_COLUMN: &str = "Every session";
pub(crate) const LAST_USED_COLUMN: &str = "Last used";
pub(crate) const NAME_COLUMN: &str = "Name";
pub(crate) const TYPE_COLUMN: &str = "Type";
/// The trim table's ⋯ column, named for screen readers only.
pub(crate) const ACTIONS_COLUMN: &str = "Actions";
pub(crate) const INSTRUCTIONS_DESCRIPTION: &str = "Applied in full at the start of every session";
/// The trim list's per-use column: its numbers are tokens, as each cell's words say.
pub(crate) const EACH_USE_COLUMN: &str = "Tokens each use";
pub(crate) const LENGTH_COLUMN: &str = "Length";
/// An unknown size, in a number column.
pub(crate) const UNKNOWN_SIZE: &str = "—";
pub(crate) const UNREPORTED: &str = "Usage not reported";
pub(crate) const INSTRUCTIONS: &str = "Instructions";
pub(crate) const SKILL_LIST: &str = "Skill list";
pub(crate) const AGENTS: &str = "Agents";
pub(crate) const SKILL_LIST_NOTE: &str = "Past the limit, skills trigger less often.";
pub(crate) const NOT_USED_HINT: &str =
    "A skill can go unused when its description doesn’t match how you ask.";
pub(crate) const EDIT_DESCRIPTION: &str = "Edit description";
pub(crate) const SHOW_FEWER: &str = "Show fewer";
/// What you can trim rows shown before Show all.
pub(crate) const TRIM_ROWS_SHOWN: usize = 8;
pub(crate) const TRY_AGAIN: &str = "Try again";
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

/// A token count as the page prints it: "4,180" below 100,000, then "289k" and "1.2M".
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

/// "4,180 tokens", "1 token".
pub(crate) fn tokens_label(count: u64) -> String {
    if count == 1 {
        "1 token".to_owned()
    } else {
        format!("{} tokens", token_count(count))
    }
}

/// A count as the headline prints it: "640", "2k", "15.5k", then as [`token_count`] from 100k.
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

/// "15.4k–15.6k", or one number when both ends read the same.
pub(crate) fn range_label(low: u64, high: u64) -> String {
    let (low, high) = (short_count(low), short_count(high));
    if low == high {
        low
    } else {
        format!("{low}–{high}")
    }
}

/// `count` with thousands separators.
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Which way a harness's idle context moved over the period.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeDirection {
    /// It loads less than at the window start: drawn in the success colour.
    Fewer,
    /// Unchanged: muted.
    Same,
    /// It loads more: muted, since growth isn't an error.
    More,
}

/// The change under a harness's tokens: "↓ 180", "↑ 40" or "No change", with the words a
/// screen reader announces instead of the arrow and colour.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContextChange {
    /// "↓ 180".
    pub(crate) label: String,
    /// "180 fewer tokens than 30 days ago".
    pub(crate) description: String,
    pub(crate) direction: ChangeDirection,
}

/// "30 days ago", or the start of the history for all time.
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

/// The skill list's meter: how full it is and whether that is a warning.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ListingMeter {
    /// "92% full".
    pub(crate) label: String,
    /// The bar's fill, 0 to 1.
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

/// What a harness loads at session start, in the bar's order.
const fn part_tokens(context: &HarnessContext) -> [u64; 3] {
    [
        context.instruction_tokens,
        context.skill_tokens,
        context.agent_tokens,
    ]
}

const PART_LABELS: [&str; 3] = [INSTRUCTIONS, SKILL_LIST, AGENTS];
/// How the headline names each part, and the verb that agrees with it.
const PART_SUBJECTS: [(&str, &str); 3] = [
    ("Your instructions", "are"),
    ("Your skill list", "is"),
    ("Your agents", "are"),
];

/// The harnesses that load anything at session start; the rest have nothing to show.
fn loading_harnesses(harnesses: &[HarnessContext]) -> Vec<&HarnessContext> {
    harnesses
        .iter()
        .filter(|context| context.idle_tokens > 0)
        .collect()
}

/// The harness that loads the most, the first of equals.
fn largest_harness<'a>(loading: &[&'a HarnessContext]) -> Option<&'a HarnessContext> {
    loading.iter().copied().reduce(|largest, context| {
        if context.idle_tokens > largest.idle_tokens {
            context
        } else {
            largest
        }
    })
}

/// The index of the part that loads the most, the first of equals.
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

/// A skill list at or past [`LISTING_WARNING_PERCENT`], the fullest first.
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

/// The part of session start a Resource's listing is in, as an index into [`part_tokens`].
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

/// The page's first answer: what loads before you type that could go, or what loads the most.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Headline {
    /// "61 skills you haven’t used in the last 30 days load in every session".
    pub(crate) title: String,
    /// "Deleting them frees up to 6.1k tokens in every session".
    pub(crate) detail: String,
    /// A skill list near its limit: drawn in the warning colour.
    pub(crate) warning: bool,
}

/// "skill"/"skills", "agent"/"agents", or "resource"/"resources" for a mix.
fn candidates_noun(candidates: &[UsageRow], count: usize) -> String {
    let noun = match candidates.first().map(|row| row.kind) {
        Some(kind) if candidates.iter().all(|row| row.kind == kind) => {
            resource_kind_label(kind).to_lowercase()
        }
        _ => "resource".to_owned(),
    };
    if count == 1 { noun } else { format!("{noun}s") }
}

/// The headline: a skill list near its limit first; then the suggested deletions and what
/// deleting them frees; else the part of the context that loads the most in the harness that
/// loads the most. `None` when nothing loads.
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
    let amount = if part_tokens(largest)[part] * 2 > largest.idle_tokens {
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

/// The legend's name for the suggested deletions within a part.
pub(crate) const SUGGESTED_PART: &str = "Suggested to delete";

/// One stretch of a harness's bar: a part, or the suggested deletions within it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarSegment {
    /// Instructions, skill list or Agents, as an index into the parts: its colour.
    pub(crate) part: usize,
    /// The suggested deletions within the part: drawn lighter.
    pub(crate) suggested: bool,
    pub(crate) tokens: u64,
    /// Its share of the harness's bar, 0 to 1.
    pub(crate) fraction: f32,
    /// "15.2k", printed inside the stretch when it is wide enough to hold it.
    pub(crate) label: Option<String>,
    /// Its part and tokens in words, and for the skill list how full it is: its tooltip.
    pub(crate) tip: String,
}

/// The least share of the longest bar a stretch needs to print its tokens inside: about 40px
/// of the page's bar track, room for "15.2k".
const LABELLED_SHARE: f32 = 0.08;

/// One harness's bar of what loads at session start.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HarnessBar {
    pub(crate) harness: HarnessId,
    pub(crate) name: &'static str,
    /// "18.9k".
    pub(crate) total: String,
    /// The bar's length against the harness that loads the most, 0 to 1: every bar is on one
    /// scale.
    pub(crate) fraction: f32,
    pub(crate) segments: Vec<BarSegment>,
    /// Since the period began, when the harness has a baseline then.
    pub(crate) change: Option<ContextChange>,
    /// The bar in words: "Cursor, 19,200 tokens: Instructions 2,025, Skill list 15,563 (about
    /// 410 suggested to delete), Agents 1,612", then its skill list's fill and its change when
    /// known.
    pub(crate) label: String,
}

/// One legend entry: a part, or the suggested deletions.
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

/// Under the headline: one bar per harness on one scale, the largest first, each part's tokens
/// printed in its stretch.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextSummary {
    pub(crate) bars: Vec<HarnessBar>,
    /// What the bars' colours mean: the parts drawn, then the suggested deletions when any.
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

/// An Instruction's length against [`INSTRUCTION_LINES_GUIDANCE`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LinesMeter {
    /// The bar's fill, 0 to 1: full at the guidance and past it.
    pub(crate) fraction: f32,
    /// Past the guidance: drawn in the warning colour.
    pub(crate) over: bool,
}

/// One Instruction, on one table row.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InstructionRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    /// "Claude Code and Codex": the harnesses that load it.
    pub(crate) harnesses: String,
    /// `None` when its length is unknown.
    pub(crate) lines: Option<LinesMeter>,
    /// "117 / 200 lines"; `None` when its length is unknown.
    pub(crate) length: Option<String>,
    /// What it adds to every session: "1,764".
    pub(crate) tokens: String,
    /// The row in words, for its accessible name.
    pub(crate) label: String,
    /// The row's verdict and per-harness evidence, for its tooltip.
    pub(crate) evidence: String,
}

/// Instructions: each one's idle cost, the harnesses that load it, and its length against the
/// guidance.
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

/// "117 of 200 lines", and past the guidance "264 lines, guidance is under 200": the length in
/// words, for a row's accessible name.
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

/// What a listed row's Use column says: a rate against the sessions it had ("1 in 17
/// sessions", "Every session"), the count when the sessions are too few for a rate, or how many
/// sessions it went unused in, naming the harness when that is the evidence it is likely
/// unused.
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

/// The most sessions a reporting harness offered the row in: the denominator its verdict used.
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

/// A suggested copy's second line, under its name: which copy was used instead. Other rows say
/// everything in their columns.
fn trim_note(row: &UsageRow) -> Option<String> {
    match &row.verdict {
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { used_origin, .. }) => Some(format!(
            "same name as the one from {}",
            origin_label(*used_origin)
        )),
        _ => None,
    }
}

/// A row's detail cell: short, since its column names what it counts, and the words a screen
/// reader says instead.
#[derive(Clone, Debug, Eq, PartialEq)]
struct TrimDetail {
    /// "Never", "35 days ago", "1 in 4", "2 of 197", "148", "Not reported".
    text: String,
    /// The harness a count is from, drawn as its icon before it: Likely unused names the harness
    /// whose sessions show no use.
    harness: Option<HarnessId>,
    /// "last used 35 days ago", "1 in 4 sessions", "No uses in 148 Claude Code sessions".
    spoken: String,
}

/// The group `row` is in.
fn group_of(row: &UsageRow) -> TrimGroupKind {
    TrimGroupKind::ALL
        .into_iter()
        .find(|kind| kind.holds(row))
        .unwrap_or(TrimGroupKind::TooEarly)
}

/// A row's detail, as its group's column counts it: when a suggested row was last used, how
/// many sessions a used row was used in, how many sessions of one harness show no use, or how
/// many sessions offered a row too early to tell.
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

/// `text` with its first letter upper case.
fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// Loads in the window: the verdict's count, else the reporting harnesses' sum.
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

/// "Claude Code: used 3 times in 140 sessions. `OpenCode` doesn’t report usage." A harness that
/// loaded nothing says how many sessions offered the Resource and how that is known:
/// "Claude Code: offered in 140 sessions, not used." from a list the harness recorded, "Codex:
/// in its folder for 45 sessions, not used." from when Kitling first saw it there.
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

/// "offered in 140 sessions, not used", or "in its folder for 45 sessions, not used".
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

/// "Based on Claude Code and Codex sessions on this Mac. Skills count the sessions that listed
/// them; anything else counts the sessions since Kitling first saw it. `OpenCode` doesn’t report
/// usage." It names which reporting harnesses record the Skills each session offered, since the
/// rest are judged from when Kitling first saw a Resource. `None` when no harness reports usage:
/// the page says so in its notice instead.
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

/// Names in running text: "A", "A and B", "A, B and C".
pub(crate) fn join_names(names: &[&str]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// A page-wide note shown above the sections that still have data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageNotice {
    /// No harness reports usage.
    Unavailable,
    /// Every reporting harness saw fewer than [`MIN_SESSIONS_FOR_VERDICT`] sessions.
    NotEnoughHistory,
}

impl UsageNotice {
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Unavailable => "Usage isn’t available",
            Self::NotEnoughHistory => "Not enough history yet",
        }
    }

    pub(crate) fn description(self) -> String {
        match self {
            Self::Unavailable => {
                "None of your AI harnesses report what they load yet. Turn on one that does, such as Claude Code or Codex, in Settings › Harnesses."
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
        return Some(UsageNotice::Unavailable);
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

/// The shape of a used row's use over the period.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Trend {
    /// Its loads in equal slices of the period, oldest first, each against the tallest, 0 to 1.
    Bars(Vec<f32>),
    /// Nothing to draw: unused, too little evidence, or loads without their own times. The
    /// detail column says it in words.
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

/// Which of What you can trim's optional columns show.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TrimColumns {
    /// Every session: a listing size, with its bar.
    pub(crate) every_session: TrimColumn,
    /// The detail column: when last used, why too early, or how often used. Hidden when no
    /// row's use is reported, which the page's notice and the group's description already say
    /// once.
    pub(crate) usage: TrimColumn,
}

impl TrimColumns {
    /// Every column shows.
    #[cfg(test)]
    pub(crate) const ALL: Self = Self {
        every_session: TrimColumn::Shown,
        usage: TrimColumn::Shown,
    };

    /// The columns `rows` have something in.
    fn for_rows<'a>(rows: impl IntoIterator<Item = &'a UsageRow> + Clone) -> Self {
        Self {
            every_session: TrimColumn::when(
                rows.clone().into_iter().any(|row| row.idle_tokens > 0),
            ),
            usage: TrimColumn::when(rows.into_iter().any(|row| usage_text(row) != UNREPORTED)),
        }
    }
}

/// One row of What you can trim: what it costs every session, how often it's used, and what one
/// use loads.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    /// "Skill", in the Type column beside its icon.
    pub(crate) kind: &'static str,
    pub(crate) resource_kind: ResourceKind,
    /// Under the name, on a suggested copy only: "same name as the one from Git source".
    pub(crate) note: Option<String>,
    /// Suggested for deletion: Keep and the selection apply to it, and its Use stands out.
    pub(crate) candidate: bool,
    /// Tokens listed every session: "759", or [`UNKNOWN_SIZE`].
    pub(crate) listing: String,
    pub(crate) idle_tokens: u64,
    /// The listing bar's length against the largest listing on the list, 0 to 1.
    pub(crate) fraction: f32,
    /// The detail column, short since its group's column name says what it counts: "Never",
    /// "35 days ago", "1 in 4", "2 of 197", "148", "Not reported".
    pub(crate) detail: String,
    /// The harness the detail counts sessions of, drawn as its icon: Likely unused only.
    pub(crate) detail_harness: Option<HarnessId>,
    pub(crate) trend: Trend,
    /// The trend in words, for its tooltip: "9 uses in the last 30 days, oldest first: 0, 1,
    /// …". `None` with nothing drawn.
    pub(crate) trend_label: Option<String>,
    /// Tokens one use loads: "2,939", or [`UNKNOWN_SIZE`].
    pub(crate) each_use: String,
    /// The same as a number for sorting; 0 when unknown.
    pub(crate) each_use_tokens: u64,
    /// The name cell's accessible name: the name, then its note.
    pub(crate) label: String,
    /// The detail cell in words: "last used 35 days ago", "1 in 4 sessions, fading".
    pub(crate) detail_label: String,
    /// The Every session cell in words: "759 tokens every session".
    pub(crate) listing_label: String,
    /// The Each use cell in words: "2,939 tokens each use".
    pub(crate) each_use_label: String,
    /// The row's verdict and per-harness evidence, for its tooltip.
    pub(crate) evidence: String,
    /// The menu's edit item: "Edit description" for what a harness picks by its description,
    /// "Edit" for an Instruction.
    pub(crate) edit: &'static str,
    /// The menu's item above Delete: "Turn off", or "Turn on" for a row held back because it
    /// is off; `None` for an Instruction, which is never off.
    pub(crate) turn_off: Option<&'static str>,
    /// Whether the row's Resource is off.
    pub(crate) off: bool,
}

/// "in the last 30 days", or "so far" for all time.
fn period_phrase(period: ActivityWindow) -> String {
    match period {
        ActivityWindow::Lifetime => "so far".to_owned(),
        bounded => format!("in the last {}", period_label(bounded)),
    }
}

/// One row; each cell carries its own words for a screen reader.
pub(crate) fn trim_row(
    row: &UsageRow,
    largest_idle_tokens: u64,
    period: ActivityWindow,
    now_ms: i64,
) -> TrimRow {
    let kind = resource_kind_label(row.kind);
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

/// The groups of What you can trim, in the order they show: what to act on and what has evidence
/// first, what has too little to go on last.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum TrimGroupKind {
    Suggested,
    Used,
    LikelyUnused,
    TooEarly,
    Kept,
}

impl TrimGroupKind {
    /// Every group, in the order they show.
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

    /// For element ids: "likely-unused".
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Suggested => "suggested",
            Self::Used => "used",
            Self::LikelyUnused => "likely-unused",
            Self::TooEarly => "too-early",
            Self::Kept => "kept",
        }
    }

    /// The detail column's name in this group.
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

/// One group of What you can trim.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimGroup {
    pub(crate) kind: TrimGroupKind,
    /// "Likely unused", or "Used so far" while history is read.
    pub(crate) heading: &'static str,
    /// "41".
    pub(crate) count: String,
    /// "Likely unused · 41": the group's name for screen readers.
    pub(crate) title: String,
    /// What the group means; `None` when the rows or [`Self::reasons`] say it.
    pub(crate) description: Option<String>,
    /// Why rows have no verdict, one short line each reason that holds (Too early to tell).
    pub(crate) reasons: Vec<String>,
    pub(crate) rows: Vec<TrimRow>,
    /// [`Self::rows`]' places by what each listing adds to every session, and by what one use
    /// loads, most first: sorted once as the page is derived, never on a frame.
    pub(crate) by_every_session: Vec<usize>,
    pub(crate) by_each_use: Vec<usize>,
    /// "Showing 200 of 340" when the engine capped the list.
    pub(crate) showing: Option<String>,
    /// "Show all 19", or "Show 200 of 234" when the engine capped the list.
    pub(crate) show_all: String,
}

/// What you can trim: its groups, each with rows, on one scale.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TrimSection {
    /// [`READING_HISTORY`] while session history is first read.
    pub(crate) status: Option<String>,
    pub(crate) columns: TrimColumns,
    pub(crate) groups: Vec<TrimGroup>,
}

/// Whether the Library's session history has been read once through.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum UsageHistory {
    /// The first read is still running: a use found stays found, but "no use yet" may change.
    /// `still` names the harnesses a pass still had to read; empty before one has said.
    Reading {
        still: Vec<HarnessId>,
    },
    Read,
}

#[cfg(test)]
impl UsageHistory {
    /// Reading, before any pass has said which harnesses are left.
    pub(crate) const fn reading() -> Self {
        Self::Reading { still: Vec::new() }
    }
}

pub(crate) const READING_HISTORY: &str =
    "Reading your sessions. Unused resources appear when it’s done.";

/// The reading status: [`READING_HISTORY`], naming the harnesses still to read once known.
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

/// "98 added in the last 30 days", "16 offered in fewer than 10 sessions or with gaps in a
/// harness’s history": why the rows too early to tell have no verdict, each reason that holds,
/// one line each.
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

/// `rows`' places by `key`, largest first; ties keep their listed order.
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

/// A bar stretch's tooltip: "Skill list: 9,208 tokens", "Skill list, suggested to delete: about
/// 6,100 tokens".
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

/// A sortable column's button: "Sort by Each use", or "Sorted by Each use" once it is.
pub(crate) fn sort_label(column: &str, active: bool) -> String {
    if active {
        format!("Sorted by {column}, largest first")
    } else {
        format!("Sort by {column}, largest first")
    }
}

/// "Select review", a row checkbox's accessible name.
pub(crate) fn select_row_label(name: &str) -> String {
    format!("Select {name}")
}

/// "More for review", a row's ⋯ menu button.
pub(crate) fn more_label(name: &str) -> String {
    format!("More for {name}")
}

/// "Edit review".
pub(crate) fn edit_label(name: &str) -> String {
    format!("Edit {name}")
}

/// "2 selected · frees 1,200 tokens a session".
pub(crate) fn selection_summary(count: usize, idle_tokens: u64) -> String {
    format!(
        "{count} selected · frees {} a session",
        tokens_label(idle_tokens)
    )
}

/// "Show all 19" when every row is listed, else "Show 200 of 234": the listed rows of the total.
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

/// "Delete 3".
pub(crate) fn delete_count_label(count: usize) -> String {
    format!("Delete {count}")
}

/// Names in running text, at most three; more are counted: "these 5 resources".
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

/// How a run of deletes ended: "Deleted a and b", then the Resources it skipped, grouped by why
/// ("Didn’t delete c and d: they changed since you confirmed."), then the ones a stopped run
/// left, with why.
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

/// The Resources a run of deletes skipped for one reason: "Didn’t delete review: it changed
/// since you confirmed."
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

/// "Kept review", "Kept 4 resources": Keep's notice, which offers Undo.
pub(crate) fn kept_notice(names: &[&str]) -> String {
    match names {
        [] => "Kept".to_owned(),
        _ if names.len() <= 3 => format!("Kept {}", join_names(names)),
        _ => format!("Kept {} resources", names.len()),
    }
}

/// Keep changed nothing.
pub(crate) const fn keep_failed(count: usize) -> &'static str {
    if count == 1 {
        "Couldn’t keep it. Try again."
    } else {
        "Couldn’t keep them. Try again."
    }
}

/// What Keep means, under its notice.
pub(crate) const fn kept_description(count: usize) -> &'static str {
    if count == 1 {
        "Usage won’t suggest deleting it until it changes."
    } else {
        "Usage won’t suggest deleting them until they change."
    }
}

/// Under a Keep's notice when some of the rows changed (or left the Library) since they were
/// shown, so they stay suggested: "Didn’t keep review: it changed since it was shown."
pub(crate) fn not_kept_line(names: &[&str]) -> String {
    let changed = if names.len() == 1 {
        "it changed since it was shown"
    } else {
        "they changed since they were shown"
    };
    format!("Didn’t keep {}: {changed}.", named_or_counted(names))
}

/// The read failed: logs the technical cause, as the shared failure copy does, and gives
/// [`LOAD_FAILED`].
pub(crate) fn read_failure(error: &str) -> &'static str {
    tracing::warn!(action = "load usage", error, "operation failed");
    LOAD_FAILED
}

/// Everything the page shows for one overview.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsagePage {
    pub(crate) notice: Option<UsageNotice>,
    pub(crate) headline: Option<Headline>,
    pub(crate) context: Option<ContextSummary>,
    pub(crate) trim: Option<TrimSection>,
    pub(crate) instructions: Vec<InstructionRow>,
    pub(crate) footnote: Option<String>,
}

/// The page for `overview`.
pub(crate) fn usage_page(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> UsagePage {
    // "Fewer than 10 sessions so far" can't be said while the sessions are still being read.
    let notice = notice(overview).filter(|notice| {
        *history == UsageHistory::Read || *notice != UsageNotice::NotEnoughHistory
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
