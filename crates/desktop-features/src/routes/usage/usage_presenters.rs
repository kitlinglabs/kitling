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
    DeletionCandidate, HarnessContext, HarnessReport, HeldBack, INSTRUCTION_LINES_GUIDANCE,
    ListingBudget, MIN_SESSIONS_FOR_VERDICT, OfferGrade, OfferedSessions, ResourceOrigin,
    UsageEvidence, UsageOverview, UsageRow, UsageVerdict, is_fading, likely_unused,
    reported_sessions, strongest_unused_evidence,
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
pub(crate) const CONTEXT_HEADING: &str = "Loaded at session start";
/// The heading of the loaded list when there's nothing Kitling could suggest yet.
pub(crate) const EVERYTHING_HEADING: &str = "Everything that loads";
pub(crate) const EVERY_SESSION_COLUMN: &str = "Per session";
pub(crate) const NAME_COLUMN: &str = "Name";
pub(crate) const HARNESSES_COLUMN: &str = "Harnesses";
pub(crate) const ACTIONS_COLUMN: &str = "Actions";
pub(crate) const LINES_COLUMN: &str = "Lines";
pub(crate) const UNKNOWN_SIZE: &str = "-";
pub(crate) const UNREPORTED: &str = "Usage not reported";
pub(crate) const INSTRUCTIONS: &str = "Instructions";
pub(crate) const SKILL_LIST: &str = "Skill list";
pub(crate) const AGENTS: &str = "Agents";
pub(crate) const EDIT_DESCRIPTION: &str = "Edit description";
pub(crate) const SHOW_FEWER: &str = "Show fewer";
/// A group shows this many rows until asked for all of them.
pub(crate) const ROWS_SHOWN: usize = 8;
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

pub(crate) const SUGGESTED_PART: &str = "Suggested to delete";

/// One stretch of a harness's bar. Its `label` is the short count the renderer prints inside
/// it when the stretch is wide enough to hold it; the tooltip and the bar's words always say it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarSegment {
    pub(crate) part: usize,
    pub(crate) suggested: bool,
    pub(crate) tokens: u64,
    pub(crate) fraction: f32,
    pub(crate) label: String,
    pub(crate) tip: String,
}

/// One row of Loaded at session start: one harness, or several that load exactly the same.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HarnessBar {
    pub(crate) harnesses: Vec<HarnessId>,
    pub(crate) name: String,
    pub(crate) total: String,
    pub(crate) fraction: f32,
    pub(crate) segments: Vec<BarSegment>,
    pub(crate) change: Option<ContextChange>,
    /// "Skill list 92% full" once a skill list nears its limit; past it, skills trigger less
    /// often.
    pub(crate) warning: Option<String>,
    pub(crate) label: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LegendEntry {
    pub(crate) part: usize,
    pub(crate) suggested: bool,
    pub(crate) label: &'static str,
}

/// A harness's bar, and the short words after its name a row of several harnesses says, since
/// their exact counts differ by a few tokens.
fn harness_bar(
    context: &HarnessContext,
    candidates: &[UsageRow],
    largest: u64,
    period: ActivityWindow,
) -> (HarnessBar, String) {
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
                label: short_count(tokens),
                tip: String::new(),
            };
            segment.tip = segment_label(&segment);
            if let Some(meter) = meter.as_ref().filter(|_| part == 1 && !suggested) {
                let _ = write!(segment.tip, ", {}", meter.label);
            }
            segment
        })
        .collect();
    let parts = |count: fn(u64) -> String| {
        (0..whole.len())
            .filter(|part| whole[*part] > 0)
            .map(|part| {
                let mut text = format!("{} {}", PART_LABELS[part], count(whole[part]));
                if suggested[part] > 0 {
                    let _ = write!(
                        text,
                        " (about {} suggested to delete)",
                        count(suggested[part])
                    );
                }
                text
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let change = change_line(
        context.idle_tokens,
        context.idle_tokens_at_window_start,
        period,
    );
    let mut facts = format!(
        "{}: {}",
        tokens_label(context.idle_tokens),
        parts(token_count)
    );
    let mut short_facts = format!(
        "about {} tokens each: {}",
        short_count(context.idle_tokens),
        parts(rough_count)
    );
    for text in [&mut facts, &mut short_facts] {
        if let Some(meter) = &meter {
            let _ = write!(text, ", skill list {}", meter.label);
        }
        if let Some(change) = &change {
            let _ = write!(text, ", {}", change.description);
        }
    }
    let name = display_name(context.harness);
    let bar = HarnessBar {
        harnesses: vec![context.harness],
        name: name.to_owned(),
        total: short_count(context.idle_tokens),
        fraction,
        segments,
        change,
        warning: meter
            .filter(|meter| meter.warning)
            .map(|meter| format!("{SKILL_LIST} {}", meter.label)),
        label: format!("{name}, {facts}"),
    };
    (bar, short_facts)
}

/// A count said as roughly as a row of several harnesses can: hundreds under a thousand, then
/// as short as the chart's totals.
fn rough_count(count: u64) -> String {
    match count {
        0 => "0".to_owned(),
        1..=999 => ((count + 50) / 100).max(1).saturating_mul(100).to_string(),
        _ => short_count(count),
    }
}

/// Whether two rows of the chart would look the same: the same total, the same stretches each
/// within 1% of the bar, the same warning and change. Harnesses that look the same share a row.
fn reads_the_same(left: &HarnessBar, right: &HarnessBar) -> bool {
    let whole = |bar: &HarnessBar| {
        bar.segments
            .iter()
            .map(|segment| segment.tokens)
            .sum::<u64>()
    };
    let tolerance = whole(left).max(whole(right)) / 100;
    left.total == right.total
        && left.segments.len() == right.segments.len()
        && left
            .segments
            .iter()
            .zip(&right.segments)
            .all(|(left, right)| {
                left.part == right.part
                    && left.suggested == right.suggested
                    && left.tokens.abs_diff(right.tokens) <= tolerance
            })
        && left.warning == right.warning
        && left.change.as_ref().map(|change| &change.label)
            == right.change.as_ref().map(|change| &change.label)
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
    // Harnesses whose rows would read the same share one, so the chart shows only differences.
    let mut merged: Vec<(HarnessBar, String)> = Vec::new();
    for context in &loading {
        let (bar, short_facts) =
            harness_bar(context, &overview.candidates, largest_idle, overview.window);
        match merged
            .iter_mut()
            .find(|(shown, _)| reads_the_same(shown, &bar))
        {
            Some((shown, _)) => shown.harnesses.extend(bar.harnesses),
            None => merged.push((bar, short_facts)),
        }
    }
    let bars = merged
        .into_iter()
        .map(|(mut bar, short_facts)| {
            // Several harnesses' counts differ by a few tokens, so their row says them roughly.
            if bar.harnesses.len() > 1 {
                bar.name = join_names(
                    &bar.harnesses
                        .iter()
                        .map(|harness| display_name(*harness))
                        .collect::<Vec<_>>(),
                );
                bar.label = format!("{}, {short_facts}", bar.name);
                for segment in &mut bar.segments {
                    segment.tip = rough_segment_label(segment);
                }
            }
            bar
        })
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

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct InstructionRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) harnesses: String,
    /// "117 of 200"; `None` while its length isn't known.
    pub(crate) length: Option<String>,
    /// Longer than the guidance: the length shows as a warning.
    pub(crate) over: bool,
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
                length: row
                    .instruction_lines
                    .map(|lines| format!("{} of {INSTRUCTION_LINES_GUIDANCE}", grouped(lines))),
                over: row
                    .instruction_lines
                    .is_some_and(|lines| lines > INSTRUCTION_LINES_GUIDANCE),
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

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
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
        HeldBack::TooFewSessions => "Too few sessions yet",
        HeldBack::ShortHistory => "History doesn’t cover this period",
        HeldBack::ProjectScope => "Only in projects",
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

pub(crate) fn join_names(names: &[&str]) -> String {
    match names.split_last() {
        None => String::new(),
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
    }
}

/// The one line under the toolbar, only while the whole page is limited: nothing can be
/// suggested yet. Harnesses whose use Kitling can't see while others report it are said on
/// Not judged yet instead, beside the rows they hold back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageNotice {
    Unavailable,
    NoSessionsYet,
    NotEnoughHistory,
}

impl UsageNotice {
    pub(crate) fn text(self) -> String {
        match self {
            Self::Unavailable => {
                "None of your AI harnesses report usage. Claude Code and Codex do.".to_owned()
            }
            Self::NoSessionsYet => {
                "No sessions recorded yet. Usage appears as you work.".to_owned()
            }
            Self::NotEnoughHistory => format!(
                "Fewer than {MIN_SESSIONS_FOR_VERDICT} sessions in this period. Suggestions \
                 appear as you work."
            ),
        }
    }

    /// Only turning on another harness changes it, so it leads to Settings' Harnesses page.
    pub(crate) const fn offers_setup(self) -> bool {
        matches!(self, Self::Unavailable)
    }

    /// Without any session there is nothing a period could change.
    pub(crate) const fn hides_period(self) -> bool {
        matches!(self, Self::Unavailable | Self::NoSessionsYet)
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

/// While other harnesses report usage, the ones that don't, on Not judged yet: "Kitling can't
/// see whether Cursor, Pi or Gemini CLI use what they load." `None` when every harness reports,
/// when no row is held back for it, or while the page's notice already says nothing reports.
fn unreported_harnesses_line(overview: &UsageOverview) -> Option<String> {
    if notice(overview).is_some() || overview.listed_counts.not_judged.unknown == 0 {
        return None;
    }
    let names = overview
        .harnesses
        .iter()
        .filter(|context| context.support != UsageSupport::Supported)
        .map(|context| display_name(context.harness))
        .collect::<Vec<_>>();
    match names.split_last()? {
        (only, []) => Some(format!(
            "Kitling can’t see whether {only} uses what it loads."
        )),
        (last, rest) => Some(format!(
            "Kitling can’t see whether {} or {last} use what they load.",
            rest.join(", ")
        )),
    }
}

pub(crate) const fn origin_label(origin: ResourceOrigin) -> &'static str {
    match origin {
        ResourceOrigin::Local => "Local",
        ResourceOrigin::Catalog => "Kitling catalog",
        ResourceOrigin::Git => "Git source",
        ResourceOrigin::Marketplace => "Marketplace",
    }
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

pub(crate) const READING_HISTORY: &str = "Reading sessions";

fn reading_status(still: &[HarnessId]) -> String {
    if still.is_empty() {
        return READING_HISTORY.to_owned();
    }
    format!(
        "Reading {} sessions",
        join_names(
            &still
                .iter()
                .map(|harness| display_name(*harness))
                .collect::<Vec<_>>()
        )
    )
}

/// A group of Everything that loads, in the order the page lists them: the suggestions, safest
/// to delete first (a copy of one you use loses nothing, one never used was offered and never
/// picked, one not used recently was picked once), then what Kitling can't judge yet, then what
/// you use.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum GroupKind {
    Copies,
    NeverUsed,
    NotRecently,
    NotJudged,
    Used,
}

impl GroupKind {
    pub(crate) const SUGGESTIONS: [Self; 3] = [Self::Copies, Self::NeverUsed, Self::NotRecently];
    const ALL: [Self; 5] = [
        Self::Copies,
        Self::NeverUsed,
        Self::NotRecently,
        Self::NotJudged,
        Self::Used,
    ];

    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::Copies => "Copies of ones you use",
            Self::NeverUsed => "Never used",
            Self::NotRecently => "Not used recently",
            Self::NotJudged => "Not judged yet",
            Self::Used => "Used",
        }
    }

    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Copies => "copies",
            Self::NeverUsed => "never-used",
            Self::NotRecently => "not-recently",
            Self::NotJudged => "not-judged",
            Self::Used => "used",
        }
    }

    /// A suggestion can be kept, so Usage stops suggesting it.
    pub(crate) const fn is_suggestion(self) -> bool {
        matches!(self, Self::Copies | Self::NeverUsed | Self::NotRecently)
    }

    const fn of(verdict: &UsageVerdict) -> Self {
        match verdict {
            UsageVerdict::Candidate(DeletionCandidate::CopyOf { .. }) => Self::Copies,
            UsageVerdict::Candidate(DeletionCandidate::NeverUsed) => Self::NeverUsed,
            UsageVerdict::Candidate(DeletionCandidate::LastUsed { .. }) => Self::NotRecently,
            UsageVerdict::HeldBack(_) => Self::NotJudged,
            UsageVerdict::Used { .. } => Self::Used,
        }
    }
}

/// What a row's cost counts: what it adds to every session, or, while no listing size is known
/// for any row, what one use loads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CostUnit {
    Session,
    Use,
}

impl CostUnit {
    fn for_rows<'a>(mut rows: impl Iterator<Item = &'a UsageRow>) -> Self {
        if rows.any(|row| row.idle_tokens > 0) {
            Self::Session
        } else {
            Self::Use
        }
    }

    fn tokens(self, row: &UsageRow) -> u64 {
        match self {
            Self::Session => row.idle_tokens,
            Self::Use => row.per_use_tokens.unwrap_or(0),
        }
    }
}

/// One row of Everything that loads, alike in every group.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) resource_kind: ResourceKind,
    /// Its kind, then only what its group doesn't say: "Skill", "Skill. Last used 57 days
    /// ago", "Agent. Usage not reported", "Skill. 1 in 35 sessions".
    pub(crate) detail: String,
    /// "477 / session", or "1,944 / use" while no listing size is known.
    pub(crate) cost: String,
    /// The cost on the scale of the largest row of the list, for its bar.
    pub(crate) fraction: f32,
    pub(crate) label: String,
    pub(crate) evidence: String,
    pub(crate) edit: &'static str,
    /// The actions' item above Delete: "Turn off", or "Turn on" for a row held back because it
    /// is off; `None` for an Instruction, which is never off.
    pub(crate) turn_off: Option<&'static str>,
    pub(crate) off: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadGroup {
    pub(crate) kind: GroupKind,
    /// "Used", or "Used so far" while session history is read.
    pub(crate) heading: &'static str,
    pub(crate) count: String,
    /// "Never used (114)".
    pub(crate) title: String,
    /// What every row of the group shares, said once beside its heading instead of on each row:
    /// "Last used 57 days ago". Only for a group the engine sent whole.
    pub(crate) note: Option<String>,
    /// A line under the heading: on Not judged yet, the harnesses whose use Kitling can't see.
    pub(crate) explainer: Option<String>,
    /// Most costly first.
    pub(crate) rows: Vec<LoadRow>,
    /// "Showing 200 of 224" when the engine sent fewer rows than the group holds.
    pub(crate) capped: Option<String>,
}

/// What deleting every suggestion frees, in the harness it frees the most in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CleanupAmount {
    /// "6.4k tokens", or "At least 6.4k tokens" past the rows the engine sent.
    pub(crate) frees: String,
    /// "of 18.5k loaded before you type come from 111 skills and agents you haven't used in
    /// the last 30 days".
    pub(crate) rest: String,
    pub(crate) before: String,
    pub(crate) after: String,
    /// What stays, as a share of what loads now.
    pub(crate) kept_fraction: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CleanupSummary {
    /// `None` when no harness's load includes the suggestions: the subject says it alone.
    pub(crate) amount: Option<CleanupAmount>,
    /// "111 skills and agents you haven't used in the last 30 days".
    pub(crate) subject: String,
    pub(crate) label: String,
    pub(crate) review: String,
}

/// What leads the list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LoadsIntro {
    /// Session history is still read; what goes unused isn't known yet.
    Reading,
    /// Nothing to suggest, and why: `all_used` when everything was used.
    Note {
        text: String,
        all_used: bool,
    },
    Suggestions(CleanupSummary),
}

/// Everything that loads, one list: what deleting the suggestions frees, then every row grouped
/// by what Usage knows of it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadsSection {
    /// `None` while nothing can be suggested yet (no harness reports usage, or too few
    /// sessions), which the page's notice says.
    pub(crate) intro: Option<LoadsIntro>,
    /// While session history is read: "Reading sessions", shown in the toolbar.
    pub(crate) status: Option<String>,
    pub(crate) groups: Vec<LoadGroup>,
}

fn period_phrase(period: ActivityWindow) -> String {
    match period {
        ActivityWindow::Lifetime => "so far".to_owned(),
        bounded => format!("in the last {}", period_label(bounded)),
    }
}

/// "skills", "agents", or "skills and agents": the kinds among `rows`, plural.
fn kinds_noun(rows: &[UsageRow]) -> String {
    let mut kinds = [
        ResourceKind::Skill,
        ResourceKind::Agent,
        ResourceKind::Command,
        ResourceKind::Instruction,
    ]
    .into_iter()
    .filter(|kind| rows.iter().any(|row| row.kind == *kind))
    .map(|kind| format!("{}s", kind_label(kind).to_lowercase()))
    .collect::<Vec<_>>();
    if kinds.is_empty() {
        kinds.push("resources".to_owned());
    }
    join_names(&kinds.iter().map(String::as_str).collect::<Vec<_>>())
}

fn cleanup_amount(overview: &UsageOverview, subject: &str) -> Option<CleanupAmount> {
    let capped = overview.candidate_count > overview.candidates.len();
    let (context, frees) = loading_harnesses(&overview.harnesses)
        .into_iter()
        .map(|context| {
            let frees: u64 = suggested_tokens(context, &overview.candidates).iter().sum();
            (context, frees)
        })
        .filter(|(_, frees)| *frees > 0)
        .max_by_key(|(_, frees)| *frees)?;
    let total = context.idle_tokens;
    let after = total.saturating_sub(frees);
    let percent = (frees * 100 + total / 2) / total.max(1);
    Some(CleanupAmount {
        frees: format!(
            "{}{} tokens",
            if capped { "At least " } else { "" },
            short_count(frees)
        ),
        rest: format!(
            "of {} loaded before you type come from {subject}",
            short_count(total)
        ),
        before: format!("Before you type: {}", short_count(total)),
        after: format!("After cleanup: {} (−{percent}%)", short_count(after)),
        kept_fraction: ratio(after, total),
    })
}

fn cleanup_summary(overview: &UsageOverview) -> CleanupSummary {
    let count = overview.candidate_count.max(overview.candidates.len());
    let subject = format!(
        "{} {} you haven’t used {}",
        grouped(count as u64),
        kinds_noun(&overview.candidates),
        period_phrase(overview.window)
    );
    let amount = cleanup_amount(overview, &subject);
    let label = amount.as_ref().map_or_else(
        || capitalised(&subject),
        |amount| {
            format!(
                "{} {}. {}, {}.",
                amount.frees, amount.rest, amount.before, amount.after
            )
        },
    );
    CleanupSummary {
        amount,
        subject: capitalised(&subject),
        label,
        review: format!("Review {}", grouped(count as u64)),
    }
}

/// What the row's group doesn't already say: why a copy or an old one is suggested, how often
/// a used one is used, or what holds one back.
fn row_status(row: &UsageRow, now_ms: i64) -> Option<String> {
    match &row.verdict {
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { .. }) => {
            trim_note(row).map(|note| capitalised(&note))
        }
        UsageVerdict::Candidate(DeletionCandidate::LastUsed { at_ms }) => {
            Some(format!("Last used {}", ago(*at_ms, now_ms, AgoStyle::Days)))
        }
        UsageVerdict::Candidate(DeletionCandidate::NeverUsed) => None,
        UsageVerdict::Used { .. } => Some(usage_text(row)),
        UsageVerdict::HeldBack(held) => Some(if *held != HeldBack::Kept && likely_unused(row) {
            usage_text(row)
        } else {
            held_back_label(*held).to_owned()
        }),
    }
}

fn load_row(
    row: &UsageRow,
    status: Option<String>,
    unit: CostUnit,
    largest: u64,
    now_ms: i64,
) -> LoadRow {
    let kind = kind_label(row.kind);
    let detail = status.map_or_else(|| kind.to_owned(), |status| format!("{kind}. {status}"));
    let tokens = unit.tokens(row);
    let (cost, spoken) = match (unit, tokens) {
        (_, 0) => (UNKNOWN_SIZE.to_owned(), "size not known".to_owned()),
        (CostUnit::Session, tokens) => (
            format!("{} / session", token_count(tokens)),
            format!("{} every session", tokens_label(tokens)),
        ),
        (CostUnit::Use, tokens) => (
            format!("{} / use", token_count(tokens)),
            format!("{} each use", tokens_label(tokens)),
        ),
    };
    let off = matches!(row.verdict, UsageVerdict::HeldBack(HeldBack::Off));
    LoadRow {
        resource_id: row.resource_id.clone(),
        name: row.name.clone(),
        resource_kind: row.kind,
        label: format!("{}, {detail}, {spoken}", row.name),
        detail,
        cost,
        fraction: ratio(tokens, largest),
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

/// Nothing to suggest yet, though suggestions are possible: everything was used, or Kitling
/// can't judge some of what loads.
fn nothing_to_suggest(overview: &UsageOverview) -> LoadsIntro {
    let counts = &overview.listed_counts;
    let not_judged = counts.likely_unused + counts.not_judged.total();
    let text = if not_judged == 0 {
        format!(
            "Everything that loads was used {}.",
            period_phrase(overview.window)
        )
    } else if counts.used == 0 {
        "Nothing to suggest deleting. Kitling can’t judge these yet.".to_owned()
    } else {
        format!(
            "Nothing to suggest deleting. Kitling can’t judge {} of these yet.",
            grouped(not_judged as u64)
        )
    };
    LoadsIntro::Note {
        text,
        all_used: not_judged == 0,
    }
}

/// One group of `count` rows, of which the engine sent `members`, most costly first. A status
/// every row of a whole group shares is said once, by the group, rather than on each row; a
/// shared "Usage not reported" is left to the explainer, which names the harnesses.
fn load_group(
    kind: GroupKind,
    heading: &'static str,
    members: &[&UsageRow],
    count: usize,
    explainer: Option<String>,
    row: impl Fn(&UsageRow, Option<String>) -> LoadRow,
    now_ms: i64,
) -> LoadGroup {
    let mut statuses = members
        .iter()
        .map(|member| row_status(member, now_ms))
        .collect::<Vec<_>>();
    let note = match statuses.split_first() {
        Some((Some(first), rest))
            if !rest.is_empty()
                && members.len() == count
                && rest.iter().all(|status| status.as_ref() == Some(first)) =>
        {
            Some(first.clone())
        }
        _ => None,
    };
    if note.is_some() {
        statuses.fill(None);
    }
    let note = note.filter(|note| !(explainer.is_some() && note == UNREPORTED));
    let count_text = grouped(count as u64);
    LoadGroup {
        kind,
        heading,
        title: format!("{heading} ({count_text})"),
        note,
        explainer,
        capped: (members.len() < count)
            .then(|| format!("Showing {} of {count_text}", grouped(members.len() as u64))),
        count: count_text,
        rows: members
            .iter()
            .zip(statuses)
            .map(|(member, status)| row(member, status))
            .collect(),
    }
}

/// Everything that loads as one list: the suggestions (what deleting them all frees, then by
/// how safe each is to delete), what Kitling can't judge yet, then what you use, each group
/// most costly first. While session history is read only the used rows show, as used so far.
/// `None` when nothing loads.
pub(crate) fn loads_section(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> Option<LoadsSection> {
    if overview.listed.is_empty() && overview.candidates.is_empty() {
        return None;
    }
    let reading = *history != UsageHistory::Read;
    let can_suggest = !overview.candidates.is_empty()
        || !matches!(
            notice(overview),
            Some(
                UsageNotice::Unavailable
                    | UsageNotice::NoSessionsYet
                    | UsageNotice::NotEnoughHistory
            )
        );
    let intro = can_suggest.then(|| {
        if reading {
            LoadsIntro::Reading
        } else if overview.candidates.is_empty() {
            nothing_to_suggest(overview)
        } else {
            LoadsIntro::Suggestions(cleanup_summary(overview))
        }
    });
    // The suggestions are whole in `candidates`; the rest come from `listed`, which holds the
    // suggestions too.
    let rows = overview.candidates.iter().chain(
        overview
            .listed
            .iter()
            .filter(|row| !matches!(row.verdict, UsageVerdict::Candidate(_))),
    );
    let unit = CostUnit::for_rows(rows.clone());
    let shown = |kind: GroupKind| !reading || kind == GroupKind::Used;
    let largest = rows
        .clone()
        .filter(|row| shown(GroupKind::of(&row.verdict)))
        .map(|row| unit.tokens(row))
        .max()
        .unwrap_or(0);
    let counts = &overview.listed_counts;
    let unreported = unreported_harnesses_line(overview);
    let groups = GroupKind::ALL
        .into_iter()
        .filter(|kind| shown(*kind))
        .filter_map(|kind| {
            let mut members = rows
                .clone()
                .filter(|row| GroupKind::of(&row.verdict) == kind)
                .collect::<Vec<_>>();
            let count = match kind {
                GroupKind::NotJudged => counts.likely_unused + counts.not_judged.total(),
                GroupKind::Used => counts.used,
                _ => members.len(),
            }
            .max(members.len());
            if count == 0 {
                return None;
            }
            members.sort_by_key(|row| std::cmp::Reverse(unit.tokens(row)));
            let heading = if reading {
                "Used so far"
            } else {
                kind.heading()
            };
            Some(load_group(
                kind,
                heading,
                &members,
                count,
                unreported.clone().filter(|_| kind == GroupKind::NotJudged),
                |row, status| load_row(row, status, unit, largest, now_ms),
                now_ms,
            ))
        })
        .collect();
    Some(LoadsSection {
        intro,
        status: match history {
            UsageHistory::Reading { still } => Some(reading_status(still)),
            UsageHistory::Read => None,
        },
        groups,
    })
}

fn rough_segment_label(segment: &BarSegment) -> String {
    let part = PART_LABELS.get(segment.part).copied().unwrap_or(SKILL_LIST);
    let about = rough_count(segment.tokens);
    if segment.suggested {
        format!("{part}, suggested to delete: about {about} tokens each")
    } else {
        format!("{part}: about {about} tokens each")
    }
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

pub(crate) fn select_row_label(name: &str) -> String {
    format!("Select {name}")
}

pub(crate) fn select_group_label(title: &str) -> String {
    format!("Select all {title}")
}

/// "Show 99 more" under a group of suggestions showing its first rows.
pub(crate) fn show_more_label(hidden: usize) -> String {
    format!("Show {} more", grouped(hidden as u64))
}

pub(crate) fn more_label(name: &str) -> String {
    format!("More for {name}")
}

pub(crate) fn edit_label(name: &str) -> String {
    format!("Edit {name}")
}

pub(crate) fn selection_summary(count: usize, idle_tokens: u64) -> String {
    format!(
        "{count} selected, frees {} a session",
        tokens_label(idle_tokens)
    )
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
    pub(crate) context: Option<ContextSummary>,
    pub(crate) loads: Option<LoadsSection>,
    pub(crate) instructions: Vec<InstructionRow>,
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
        context: context_summary(overview),
        loads: loads_section(overview, history, now_ms),
        instructions: instruction_rows(&overview.instructions, now_ms),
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
