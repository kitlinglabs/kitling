//! Every word and number the Usage page shows. The engine classifies and counts; these turn its
//! overview into copy, so the renderer only lays it out.
//!
//! The page tells one story: what a harness starts every session with, how much of it wasn't
//! picked up, then each thing that wasn't, with the one question only the person can answer
//! about it (should the model reach for it on its own?). What earns its place and what Kitling
//! can't judge yet follow, folded.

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
    UsageEvidence, UsageOverview, UsageRow, UsageVerdict, earns_its_place, is_fading,
    not_picked_up, reported_sessions, strongest_unused_evidence,
};
use engine::mutations::DeletionSkip;
use engine::usage::UsageSupport;
use runtime::harness_catalog::{display_name, hides_without_automatic_invocation};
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
pub(crate) const STARTUP_HEADING: &str = "At session start";
pub(crate) const EVERY_SESSION_COLUMN: &str = "Per session";
pub(crate) const NAME_COLUMN: &str = "Name";
pub(crate) const HARNESSES_COLUMN: &str = "Harnesses";
pub(crate) const ACTIONS_COLUMN: &str = "Actions";
pub(crate) const LINES_COLUMN: &str = "Lines";
pub(crate) const UNKNOWN_SIZE: &str = "-";
pub(crate) const UNREPORTED: &str = "Usage not reported";
pub(crate) const ALWAYS_LOADED: &str = "Always loaded";
pub(crate) const ALWAYS_LOADED_NOTE: &str = "Instructions can’t be turned off, only trimmed";
pub(crate) const EDIT_DESCRIPTION: &str = "Edit description";
pub(crate) const SHOW_FEWER: &str = "Show fewer";
/// A group shows this many rows until asked for all of them.
pub(crate) const ROWS_SHOWN: usize = 8;
pub(crate) const KEEP: &str = "Keep";
pub(crate) const KEEP_LISTED: &str = "Keep listed";
pub(crate) const ONLY_WHEN_I_ASK: &str = "Only when I ask";
pub(crate) const DECIDE: &str = "Decide";
pub(crate) const DELETE_COPY: &str = "Delete copy";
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

/// What a stretch of a harness's bar counts, in the order the bar draws them.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum BarPart {
    /// Instructions, loaded whole every session.
    Instructions,
    /// Listings of what earns its place: used this period, or kept.
    PickedUp,
    /// Listings of what wasn't picked up.
    NotPickedUp,
    /// Listings Kitling can't judge yet, or all of them in a harness that doesn't report usage.
    CantTell,
}

impl BarPart {
    pub(crate) const ALL: [Self; 4] = [
        Self::Instructions,
        Self::PickedUp,
        Self::NotPickedUp,
        Self::CantTell,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Instructions => "Instructions",
            Self::PickedUp => "Picked up",
            Self::NotPickedUp => "Not picked up",
            Self::CantTell => "Can’t tell yet",
        }
    }
}

/// A harness's load in each [`BarPart`]. While session history is read, what wasn't picked up
/// isn't known yet, so it counts as can't tell; a harness that doesn't report usage can't tell
/// any of its listings.
fn bar_parts(context: &HarnessContext, reading: bool) -> [u64; 4] {
    let listed = context.skill_tokens.saturating_add(context.agent_tokens);
    let (picked, not_picked) = if context.support == UsageSupport::Supported {
        let picked = context.picked_up_tokens.min(listed);
        let not_picked = if reading {
            0
        } else {
            context.not_picked_up_tokens.min(listed - picked)
        };
        (picked, not_picked)
    } else {
        (0, 0)
    };
    [
        context.instruction_tokens,
        picked,
        not_picked,
        listed - picked - not_picked,
    ]
}

fn loading_harnesses(harnesses: &[HarnessContext]) -> Vec<&HarnessContext> {
    harnesses
        .iter()
        .filter(|context| context.idle_tokens > 0)
        .collect()
}

/// The harness the page leads with: the one loading the most among those that report usage,
/// else the one loading the most.
fn lead_harness(overview: &UsageOverview) -> Option<&HarnessContext> {
    let loading = loading_harnesses(&overview.harnesses);
    let largest = |supported: bool| {
        loading
            .iter()
            .copied()
            .filter(|context| !supported || context.support == UsageSupport::Supported)
            .reduce(|largest, context| {
                if context.idle_tokens > largest.idle_tokens {
                    context
                } else {
                    largest
                }
            })
    };
    largest(true).or_else(|| largest(false))
}

/// One stretch of a harness's bar. Its `label` is the short count the renderer prints inside
/// it when the stretch is wide enough to hold it; the tooltip and the bar's words always say it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BarSegment {
    pub(crate) part: BarPart,
    pub(crate) tokens: u64,
    pub(crate) fraction: f32,
    pub(crate) label: String,
    pub(crate) tip: String,
}

/// One row of the chart: one harness, or several that load exactly the same.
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

/// A harness's bar, and the short words after its name a row of several harnesses says, since
/// their exact counts differ by a few tokens.
fn harness_bar(
    context: &HarnessContext,
    largest: u64,
    period: ActivityWindow,
    reading: bool,
) -> (HarnessBar, String) {
    let parts = bar_parts(context, reading);
    let meter = context.listing_budget.map(listing_meter);
    let segments = BarPart::ALL
        .into_iter()
        .zip(parts)
        .filter(|(_, tokens)| *tokens > 0)
        .map(|(part, tokens)| {
            let mut segment = BarSegment {
                part,
                tokens,
                fraction: ratio(tokens, context.idle_tokens),
                label: short_count(tokens),
                tip: String::new(),
            };
            segment.tip = segment_label(&segment);
            segment
        })
        .collect();
    let described = |count: fn(u64) -> String| {
        BarPart::ALL
            .into_iter()
            .zip(parts)
            .filter(|(_, tokens)| *tokens > 0)
            .map(|(part, tokens)| format!("{} {}", part.label(), count(tokens)))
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
        described(token_count)
    );
    let mut short_facts = format!(
        "about {} tokens each: {}",
        short_count(context.idle_tokens),
        described(rough_count)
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
        fraction: ratio(context.idle_tokens, largest),
        segments,
        change,
        warning: meter
            .filter(|meter| meter.warning)
            .map(|meter| format!("Skill list {}", meter.label)),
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
                left.part == right.part && left.tokens.abs_diff(right.tokens) <= tolerance
            })
        && left.warning == right.warning
        && left.change.as_ref().map(|change| &change.label)
            == right.change.as_ref().map(|change| &change.label)
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ContextSummary {
    pub(crate) bars: Vec<HarnessBar>,
    /// The parts some bar draws, in the bars' order.
    pub(crate) legend: Vec<BarPart>,
}

pub(crate) fn context_summary(overview: &UsageOverview, reading: bool) -> Option<ContextSummary> {
    let mut loading = loading_harnesses(&overview.harnesses);
    let largest = loading.iter().map(|context| context.idle_tokens).max()?;
    loading.sort_by_key(|context| std::cmp::Reverse(context.idle_tokens));
    // Harnesses whose rows would read the same share one, so the chart shows only differences.
    let mut merged: Vec<(HarnessBar, String)> = Vec::new();
    for context in &loading {
        let (bar, short_facts) = harness_bar(context, largest, overview.window, reading);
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
    let legend = BarPart::ALL
        .into_iter()
        .filter(|part| {
            bars.iter()
                .any(|bar| bar.segments.iter().any(|segment| segment.part == *part))
        })
        .collect();
    Some(ContextSummary { bars, legend })
}

/// What leads the page: what one harness starts every session with, and what of it wasn't
/// picked up.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Headline {
    /// "Claude Code starts every session with 27.1k tokens".
    pub(crate) title: String,
    /// "8.4k of it wasn’t picked up in the last 30 days · 3.1k more tokens than 30 days ago".
    pub(crate) facts: Option<String>,
}

fn headline(overview: &UsageOverview, reading: bool) -> Option<Headline> {
    let lead = lead_harness(overview)?;
    let name = display_name(lead.harness);
    let parts = bar_parts(lead, reading);
    let mut facts = Vec::new();
    if lead.support != UsageSupport::Supported {
        // One that can report but has no session yet is the notice's to say.
        if !runtime::harness_catalog::supports_usage(lead.harness) {
            facts.push(format!(
                "{name} doesn’t report which skills it uses, so Kitling shows its cost but not \
                 what it picks up"
            ));
        }
    } else if !reading && parts[2] > 0 {
        facts.push(format!(
            "{} of it wasn’t picked up {}",
            short_count(parts[2]),
            period_phrase(overview.window)
        ));
    } else if !reading && parts[1] > 0 && parts[3] == 0 {
        facts.push(format!(
            "All it lists was picked up {}",
            period_phrase(overview.window)
        ));
    }
    if let Some(change) = change_line(
        lead.idle_tokens,
        lead.idle_tokens_at_window_start,
        overview.window,
    ) {
        facts.push(if facts.is_empty() {
            change.description
        } else {
            lowercase_first(&change.description)
        });
    }
    Some(Headline {
        title: format!(
            "{name} starts every session with {} tokens",
            short_count(lead.idle_tokens)
        ),
        facts: (!facts.is_empty()).then(|| facts.join(" · ")),
    })
}

/// What the person set aside, said once: what's turned off and what has automatic invocation
/// off.
/// `None` when nothing is.
fn set_aside_line(overview: &UsageOverview) -> Option<String> {
    let resources = |count: usize| {
        if count == 1 {
            "1 resource".to_owned()
        } else {
            format!("{} resources", grouped(count as u64))
        }
    };
    let off = overview.held_back.off;
    let manual = overview.held_back.automatic_invocation_off;
    match (off, manual) {
        (0, 0) => None,
        (off, 0) => Some(format!("{} turned off", resources(off))),
        (0, manual) => Some(format!(
            "{} run only when you ask, so they load nothing until called",
            resources(manual)
        )),
        (off, manual) => Some(format!(
            "{} turned off · {} run only when you ask",
            resources(off),
            grouped(manual as u64)
        )),
    }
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

/// The Instructions, folded under Always loaded: they load whole every session, so they can
/// only be trimmed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AlwaysLoaded {
    /// "Instructions · 2,400 per session".
    pub(crate) meta: String,
    pub(crate) rows: Vec<InstructionRow>,
}

fn always_loaded(overview: &UsageOverview, now_ms: i64) -> Option<AlwaysLoaded> {
    if overview.instructions.is_empty() {
        return None;
    }
    let tokens = overview
        .instructions
        .iter()
        .fold(0_u64, |total, row| total.saturating_add(row.idle_tokens));
    Some(AlwaysLoaded {
        meta: format!("Instructions · {} per session", token_count(tokens)),
        rows: instruction_rows(&overview.instructions, now_ms),
    })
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
        UsageVerdict::Candidate(_) => not_picked_up_text(row),
        UsageVerdict::HeldBack(held) => {
            if not_picked_up(row) {
                return not_picked_up_text(row);
            }
            match (held, most_offered(row)) {
                (HeldBack::Unknown, _) => UNREPORTED.to_owned(),
                (HeldBack::ProjectScope, _) => "Not tracked in projects yet".to_owned(),
                (HeldBack::Kept, _) => "Kept, so it isn’t suggested until it changes".to_owned(),
                (HeldBack::Off, _) => "Off, but a harness still has your own copy".to_owned(),
                (HeldBack::AutomaticInvocationOff, _) => held_back_label(*held).to_owned(),
                (_, Some(offered)) if offered > 0 => {
                    format!("No uses in {}", sessions_label(offered))
                }
                _ => "Not offered yet".to_owned(),
            }
        }
    }
}

/// "0 of 190 Claude Code sessions", the strongest evidence it wasn't picked up, then when it
/// last was: "0 of 45 sessions · never used", "· last used 105 days ago".
fn not_picked_up_text(row: &UsageRow) -> String {
    let sessions = strongest_unused_evidence(row).map_or_else(
        || match most_offered(row) {
            Some(offered) if offered > 0 => format!("0 of {}", sessions_label(offered)),
            _ => "Never offered yet".to_owned(),
        },
        |(harness, sessions)| {
            format!(
                "0 of {} {} sessions",
                grouped(sessions),
                display_name(harness)
            )
        },
    );
    match &row.verdict {
        UsageVerdict::Candidate(DeletionCandidate::NeverUsed) => format!("{sessions} · never used"),
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { used_origin, .. }) => format!(
            "{sessions} · same name as the one from {}, which was used",
            origin_label(*used_origin)
        ),
        _ => sessions,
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

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn lowercase_first(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_lowercase().chain(chars).collect()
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
        HeldBack::AutomaticInvocationOff => "Only when you ask",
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

/// The one line under the toolbar, only while nothing can be judged at all: no harness reports
/// usage, or none has a session yet. Without any session there is nothing a period could
/// change, so the period hides while it shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageNotice {
    Unavailable,
    NoSessionsYet,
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
        }
    }

    /// Only turning on another harness changes it, so it leads to Settings' Harnesses page.
    pub(crate) const fn offers_setup(self) -> bool {
        matches!(self, Self::Unavailable)
    }
}

pub(crate) fn notice(overview: &UsageOverview) -> Option<UsageNotice> {
    let mut reporting = overview
        .harnesses
        .iter()
        .filter(|context| context.support == UsageSupport::Supported)
        .peekable();
    if reporting.peek().is_some() {
        return None;
    }
    let has_supported_harness = overview
        .harnesses
        .iter()
        .any(|context| runtime::harness_catalog::supports_usage(context.harness));
    Some(if has_supported_harness {
        UsageNotice::NoSessionsYet
    } else {
        UsageNotice::Unavailable
    })
}

/// The most sessions any harness that reports usage has in the period, while every one of them
/// has fewer than a verdict needs; `None` once one has enough.
fn sessions_short_of_a_verdict(overview: &UsageOverview) -> Option<u64> {
    let sessions = overview
        .harnesses
        .iter()
        .filter(|context| context.support == UsageSupport::Supported)
        .map(|context| context.sessions.unwrap_or(0))
        .max()?;
    (sessions < MIN_SESSIONS_FOR_VERDICT).then_some(sessions)
}

/// The harnesses that can't report usage at all ("Pi and Gemini CLI"), when every harness that
/// isn't reporting is one of them. `None` while one that can report has no session yet: what it
/// reaches may be waiting on it.
fn unreported_harness_names(overview: &UsageOverview) -> Option<(String, usize)> {
    let silent = overview
        .harnesses
        .iter()
        .filter(|context| context.support != UsageSupport::Supported)
        .map(|context| context.harness)
        .collect::<Vec<_>>();
    if silent
        .iter()
        .any(|harness| runtime::harness_catalog::supports_usage(*harness))
    {
        return None;
    }
    let names = silent.into_iter().map(display_name).collect::<Vec<_>>();
    (!names.is_empty()).then(|| (join_names(&names), names.len()))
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

/// A group of the list, in the order the page shows them: what wasn't picked up, what earns its
/// place, then what Kitling can't judge yet.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum GroupKind {
    NotPickedUp,
    Earning,
    CantTell,
}

impl GroupKind {
    const ALL: [Self; 3] = [Self::NotPickedUp, Self::Earning, Self::CantTell];

    pub(crate) const fn heading(self) -> &'static str {
        match self {
            Self::NotPickedUp => "Not picked up",
            Self::Earning => "Earning their place",
            Self::CantTell => "Can’t tell yet",
        }
    }

    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::NotPickedUp => "not-picked-up",
            Self::Earning => "earning",
            Self::CantTell => "cant-tell",
        }
    }

    /// Whether its rows can be folded away: what wasn't picked up is the page's point, so it
    /// always shows.
    pub(crate) const fn folds(self) -> bool {
        !matches!(self, Self::NotPickedUp)
    }

    fn of(row: &UsageRow) -> Self {
        if not_picked_up(row) {
            Self::NotPickedUp
        } else if earns_its_place(row) {
            Self::Earning
        } else {
            Self::CantTell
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

/// The action beside a row that wasn't picked up: Turn off, or Delete copy for a copy of one
/// that was used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowAction {
    TurnOff,
    DeleteCopy,
}

impl RowAction {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::TurnOff => turn_off_label(false),
            Self::DeleteCopy => DELETE_COPY,
        }
    }
}

/// One answer to "Should the model reach for this on its own?".
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChoiceKind {
    /// No: turn it off.
    TurnOff,
    /// Only when I ask: turn automatic invocation off, leaving it out of the startup list.
    TurnOffAutomaticInvocation,
    /// Yes: keep it listed, and stop suggesting it.
    Keep,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Choice {
    pub(crate) kind: ChoiceKind,
    pub(crate) title: &'static str,
    pub(crate) body: String,
    /// What it does at session start: "−410 per session in Claude Code and Codex".
    pub(crate) effect: String,
    pub(crate) action: &'static str,
}

/// The question a row that wasn't picked up asks, opened by Decide.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Decision {
    pub(crate) question: String,
    pub(crate) choices: Vec<Choice>,
}

/// One row of the list, alike in every group.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) resource_kind: ResourceKind,
    pub(crate) kind: &'static str,
    /// Why it's in its group: "0 of 190 Claude Code sessions · never used", "Once in 58
    /// sessions", "Added recently".
    pub(crate) detail: String,
    /// "−477" for one not picked up (what turning it off saves), "753" otherwise, "1,944 / use"
    /// while no listing size is known.
    pub(crate) cost: String,
    /// Whether `cost` is what turning it off saves.
    pub(crate) saving: bool,
    pub(crate) label: String,
    pub(crate) evidence: String,
    pub(crate) edit: &'static str,
    /// The action beside a row that wasn't picked up; `None` on the other groups' rows.
    pub(crate) action: Option<RowAction>,
    /// What Decide opens on a row that wasn't picked up.
    pub(crate) decision: Option<Decision>,
    /// The actions' item above Delete: "Turn off", or "Turn on" for a row still loading though
    /// off; `None` for an Instruction, which is never off.
    pub(crate) turn_off: Option<&'static str>,
    pub(crate) off: bool,
    /// Whether turning its automatic invocation off (Only when I ask) saves anything.
    pub(crate) saves_without_automatic_invocation: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadGroup {
    pub(crate) kind: GroupKind,
    /// "Earning their place", or "Used so far" while session history is read.
    pub(crate) heading: &'static str,
    pub(crate) count: String,
    /// "Not picked up (12)".
    pub(crate) title: String,
    /// "up to −8.4k per session" or "13.2k per session".
    pub(crate) meta: Option<String>,
    /// A line under the heading.
    pub(crate) explainer: Option<String>,
    /// On Can't tell yet, why, one line per reason: "14 were added in the last 30 days".
    pub(crate) reasons: Vec<String>,
    /// Most costly first.
    pub(crate) rows: Vec<LoadRow>,
    /// "Showing 200 of 224" when the engine sent fewer rows than the group holds.
    pub(crate) capped: Option<String>,
    /// Whether its rows show before it is opened.
    pub(crate) open: bool,
}

/// What leads the list in place of what wasn't picked up, when nothing is or can't be yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum LoadsIntro {
    /// Session history is still read; what goes unused isn't known yet.
    Reading,
    /// Every harness that reports usage has fewer sessions than a verdict needs.
    Watching {
        progress: String,
        fraction: f32,
        text: String,
    },
    /// Nothing wasn't picked up, and why: `all_used` when everything earns its place.
    Note { text: String, all_used: bool },
}

pub(crate) const WATCHING_HEADING: &str = "Watching what gets picked up";

/// The list: what wasn't picked up (or why nothing is shown as such), what earns its place,
/// and what Kitling can't judge yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadsSection {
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

/// Where Only when I ask saves a row's listing: the harnesses it reaches that leave such a
/// Resource out of the startup list.
fn hiding_harnesses(row: &UsageRow) -> Vec<&'static str> {
    if !matches!(row.kind, ResourceKind::Skill | ResourceKind::Command) {
        return Vec::new();
    }
    row.evidence
        .harnesses
        .iter()
        .filter(|report| hides_without_automatic_invocation(report.harness, row.kind))
        .map(|report| display_name(report.harness))
        .collect()
}

fn decision(row: &UsageRow, tokens: u64) -> Decision {
    let saves = |names: &str| {
        if tokens == 0 {
            format!("Leaves it out of the startup list in {names}")
        } else if names.is_empty() {
            format!("−{} per session", token_count(tokens))
        } else {
            format!("−{} per session in {names}", token_count(tokens))
        }
    };
    let reached = join_names(
        &row.evidence
            .harnesses
            .iter()
            .map(|report| display_name(report.harness))
            .collect::<Vec<_>>(),
    );
    let hiding = hiding_harnesses(row);
    let mut choices = vec![Choice {
        kind: ChoiceKind::TurnOff,
        title: "No, I don’t need it",
        body: "Turn it off everywhere. You can turn it back on from the Library at any time."
            .to_owned(),
        effect: saves(&reached),
        action: turn_off_label(false),
    }];
    if !hiding.is_empty() {
        choices.push(Choice {
            kind: ChoiceKind::TurnOffAutomaticInvocation,
            title: ONLY_WHEN_I_ASK,
            body: "Keep it, but leave it out of the startup list. It still runs when you call it \
                   by name."
                .to_owned(),
            effect: saves(&join_names(&hiding)),
            action: ONLY_WHEN_I_ASK,
        });
    }
    choices.push(Choice {
        kind: ChoiceKind::Keep,
        title: "Yes, keep it listed",
        body: "Usage stops suggesting it until it changes.".to_owned(),
        effect: "No change at session start".to_owned(),
        action: KEEP_LISTED,
    });
    Decision {
        question: format!("Should the model reach for {} on its own?", row.name),
        choices,
    }
}

fn load_row(row: &UsageRow, group: GroupKind, unit: CostUnit, now_ms: i64) -> LoadRow {
    let kind = kind_label(row.kind);
    let detail = match group {
        GroupKind::NotPickedUp => not_picked_up_text(row),
        GroupKind::Earning => usage_text(row),
        GroupKind::CantTell => match &row.verdict {
            UsageVerdict::HeldBack(HeldBack::Off) => usage_text(row),
            UsageVerdict::HeldBack(held) => held_back_label(*held).to_owned(),
            _ => usage_text(row),
        },
    };
    let tokens = unit.tokens(row);
    let saving = group == GroupKind::NotPickedUp && unit == CostUnit::Session;
    let (cost, spoken) = match (unit, tokens) {
        (_, 0) => (UNKNOWN_SIZE.to_owned(), "size not known".to_owned()),
        (CostUnit::Session, tokens) if saving => (
            format!("−{}", token_count(tokens)),
            format!(
                "turning it off saves {} every session",
                tokens_label(tokens)
            ),
        ),
        (CostUnit::Session, tokens) => (
            token_count(tokens),
            format!("{} every session", tokens_label(tokens)),
        ),
        (CostUnit::Use, tokens) => (
            format!("{} / use", token_count(tokens)),
            format!("{} each use", tokens_label(tokens)),
        ),
    };
    let off = matches!(row.verdict, UsageVerdict::HeldBack(HeldBack::Off));
    let copy = matches!(
        row.verdict,
        UsageVerdict::Candidate(DeletionCandidate::CopyOf { .. })
    );
    let not_picked = group == GroupKind::NotPickedUp;
    LoadRow {
        resource_id: row.resource_id.clone(),
        name: row.name.clone(),
        resource_kind: row.kind,
        kind,
        label: format!("{}, {kind}, {detail}, {spoken}", row.name),
        detail,
        cost,
        saving,
        evidence: row_evidence(row, now_ms),
        edit: if row.kind == ResourceKind::Instruction {
            EDIT
        } else {
            EDIT_DESCRIPTION
        },
        action: not_picked.then_some(if copy {
            RowAction::DeleteCopy
        } else {
            RowAction::TurnOff
        }),
        decision: not_picked.then(|| decision(row, row.idle_tokens)),
        turn_off: (row.kind != ResourceKind::Instruction).then_some(turn_off_label(off)),
        off,
        saves_without_automatic_invocation: !hiding_harnesses(row).is_empty(),
    }
}

/// Why Kitling can't judge what it can't, one line per reason, the largest first.
fn cant_tell_reasons(overview: &UsageOverview) -> Vec<String> {
    let held = &overview.listed_counts.not_judged;
    let count = |count: usize| grouped(count as u64);
    let were = |count: usize| if count == 1 { "was" } else { "were" };
    let mut reasons = Vec::new();
    // While nothing reports at all, the page's notice says why.
    if held.unknown > 0 && notice(overview).is_none() {
        reasons.push((
            held.unknown,
            unreported_harness_names(overview).map_or_else(
                || {
                    format!(
                        "{} reach no harness with a session recorded yet",
                        count(held.unknown)
                    )
                },
                |(names, harnesses)| {
                    format!(
                        "{} only reach {names}, which {} report usage",
                        count(held.unknown),
                        if harnesses == 1 {
                            "doesn’t"
                        } else {
                            "don’t"
                        }
                    )
                },
            ),
        ));
    }
    if held.new > 0 {
        reasons.push((
            held.new,
            format!(
                "{} {} added {}",
                count(held.new),
                were(held.new),
                match overview.window {
                    ActivityWindow::Lifetime => "recently".to_owned(),
                    bounded => period_phrase(bounded),
                }
            ),
        ));
    }
    if held.too_few_sessions > 0 {
        reasons.push((
            held.too_few_sessions,
            format!(
                "{} {} offered in fewer than {MIN_SESSIONS_FOR_VERDICT} sessions",
                count(held.too_few_sessions),
                were(held.too_few_sessions)
            ),
        ));
    }
    if held.short_history > 0 {
        reasons.push((
            held.short_history,
            format!(
                "{} reach a harness whose history doesn’t cover this period",
                count(held.short_history)
            ),
        ));
    }
    if held.project_scope > 0 {
        reasons.push((
            held.project_scope,
            format!(
                "{} are only in projects, which aren’t tracked yet",
                count(held.project_scope)
            ),
        ));
    }
    if held.off > 0 {
        reasons.push((
            held.off,
            format!(
                "{} are off, but a harness still has your own copy",
                count(held.off)
            ),
        ));
    }
    reasons.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
    reasons.into_iter().map(|(_, reason)| reason).collect()
}

/// The list's groups and what leads them. While session history is read only the used rows
/// show, as used so far. `None` when nothing loads.
#[expect(
    clippy::too_many_lines,
    reason = "the list's groups and what leads them, decided together"
)]
pub(crate) fn loads_section(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> Option<LoadsSection> {
    if overview.listed.is_empty() && overview.candidates.is_empty() {
        return None;
    }
    let reading = *history != UsageHistory::Read;
    // The suggestions are whole in `candidates`; the rest come from `listed`, which holds the
    // suggestions too.
    let rows = {
        let mut seen = std::collections::BTreeSet::new();
        overview
            .candidates
            .iter()
            .chain(&overview.listed)
            .filter(|row| seen.insert(&row.resource_id))
            .collect::<Vec<_>>()
    };
    let unit = CostUnit::for_rows(rows.iter().copied());
    let counts = &overview.listed_counts;
    let held = &counts.not_judged;
    let short_of_verdict = sessions_short_of_a_verdict(overview);
    let group_count = |kind: GroupKind| match kind {
        GroupKind::NotPickedUp => {
            overview.candidate_count.max(overview.candidates.len()) + counts.likely_unused
        }
        GroupKind::Earning => counts.used + held.kept,
        GroupKind::CantTell => held
            .total()
            .saturating_sub(held.kept + held.automatic_invocation_off),
    };
    let shown = |kind: GroupKind| !reading || kind == GroupKind::Earning;
    let mut groups = GroupKind::ALL
        .into_iter()
        .filter(|kind| shown(*kind))
        .filter_map(|kind| {
            let mut members = rows
                .iter()
                .copied()
                .filter(|row| GroupKind::of(row) == kind)
                .collect::<Vec<_>>();
            let count = group_count(kind).max(members.len());
            if count == 0 {
                return None;
            }
            members.sort_by_key(|row| std::cmp::Reverse(unit.tokens(row)));
            let tokens = members
                .iter()
                .fold(0_u64, |total, row| total.saturating_add(row.idle_tokens));
            let capped = members.len() < count;
            let meta = (tokens > 0).then(|| match kind {
                GroupKind::NotPickedUp => format!(
                    "{} −{} per session",
                    if capped { "at least" } else { "up to" },
                    short_count(tokens)
                ),
                _ => format!(
                    "{}{} per session",
                    if capped { "at least " } else { "" },
                    short_count(tokens)
                ),
            });
            let count_text = grouped(count as u64);
            let heading = if reading {
                "Used so far"
            } else {
                kind.heading()
            };
            Some(LoadGroup {
                kind,
                heading,
                title: format!("{heading} ({count_text})"),
                meta,
                explainer: match kind {
                    GroupKind::NotPickedUp => Some(
                        "The model never reached for these, and you didn’t ask for them. Decide \
                         whether each still has a purpose."
                            .to_owned(),
                    ),
                    GroupKind::Earning if !reading => Some(format!(
                        "Picked up at least once {}, or kept",
                        period_phrase(overview.window)
                    )),
                    _ => None,
                },
                reasons: if kind == GroupKind::CantTell {
                    cant_tell_reasons(overview)
                } else {
                    Vec::new()
                },
                capped: capped
                    .then(|| format!("Showing {} of {count_text}", grouped(members.len() as u64))),
                count: count_text,
                rows: members
                    .iter()
                    .map(|row| load_row(row, kind, unit, now_ms))
                    .collect(),
                open: !kind.folds() || reading,
            })
        })
        .collect::<Vec<_>>();
    let not_picked = groups
        .iter()
        .any(|group| group.kind == GroupKind::NotPickedUp);
    let cant_tell = groups.iter().any(|group| group.kind == GroupKind::CantTell);
    let intro = if reading {
        Some(LoadsIntro::Reading)
    } else if notice(overview).is_some() {
        None
    } else if let Some(sessions) = short_of_verdict {
        Some(LoadsIntro::Watching {
            progress: format!(
                "{} of {MIN_SESSIONS_FOR_VERDICT} sessions",
                grouped(sessions)
            ),
            fraction: ratio(sessions, MIN_SESSIONS_FOR_VERDICT),
            text: format!(
                "After {MIN_SESSIONS_FOR_VERDICT} sessions in this period, Kitling shows what \
                 wasn’t picked up. Until then, here’s what costs the most."
            ),
        })
    } else if not_picked {
        None
    } else if cant_tell {
        Some(LoadsIntro::Note {
            text: format!(
                "Nothing to turn off yet. Kitling can’t judge {} of these yet.",
                grouped(group_count(GroupKind::CantTell) as u64)
            ),
            all_used: false,
        })
    } else {
        Some(LoadsIntro::Note {
            text: format!(
                "Everything that loads earns its place: each was picked up {}.",
                period_phrase(overview.window)
            ),
            all_used: true,
        })
    };
    // With nothing to decide, the groups left show what's there without opening them.
    if !reading && !not_picked {
        let only_earning = !cant_tell;
        for group in &mut groups {
            group.open |= match group.kind {
                GroupKind::Earning => only_earning,
                GroupKind::CantTell => short_of_verdict.is_some() || notice(overview).is_some(),
                GroupKind::NotPickedUp => true,
            };
        }
    }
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
    format!(
        "{}: about {} tokens each",
        segment.part.label(),
        rough_count(segment.tokens)
    )
}

pub(crate) fn segment_label(segment: &BarSegment) -> String {
    format!("{}: {}", segment.part.label(), tokens_label(segment.tokens))
}

pub(crate) fn select_row_label(name: &str) -> String {
    format!("Select {name}")
}

pub(crate) fn select_group_label(title: &str) -> String {
    format!("Select all {title}")
}

/// "Show 99 more" under a group showing its first rows.
pub(crate) fn show_more_label(hidden: usize) -> String {
    format!("Show {} more", grouped(hidden as u64))
}

pub(crate) fn more_label(name: &str) -> String {
    format!("More for {name}")
}

pub(crate) fn decide_label(name: &str) -> String {
    format!("Decide about {name}")
}

pub(crate) fn edit_label(name: &str) -> String {
    format!("Edit {name}")
}

pub(crate) fn selection_summary(count: usize, idle_tokens: u64) -> String {
    if idle_tokens == 0 {
        return format!("{count} selected");
    }
    format!(
        "{count} selected · saves {} per session",
        tokens_label(idle_tokens)
    )
}

pub(crate) fn delete_count_label(count: usize) -> String {
    format!("Delete {count}")
}

pub(crate) fn turn_off_count_label(count: usize) -> String {
    format!("Turn off {count}")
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
        "Usage won’t suggest it until it changes."
    } else {
        "Usage won’t suggest them until they change."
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

/// The notice after Only when I ask: "Only when you ask: base-ui-react".
pub(crate) fn automatic_invocation_off_notice(names: &[&str]) -> String {
    format!("Only when you ask: {}", named_or_counted(names))
}

pub(crate) const fn automatic_invocation_off_description(count: usize) -> &'static str {
    if count == 1 {
        "It’s left out of the startup list and still runs when you call it by name."
    } else {
        "They’re left out of the startup list and still run when you call them by name."
    }
}

pub(crate) const fn automatic_invocation_failed(count: usize) -> &'static str {
    if count == 1 {
        "Couldn’t change it. Try again."
    } else {
        "Couldn’t change them. Try again."
    }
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
    /// "9 resources turned off · 4 run only when you ask".
    pub(crate) set_aside: Option<String>,
    pub(crate) loads: Option<LoadsSection>,
    pub(crate) always_loaded: Option<AlwaysLoaded>,
}

pub(crate) fn usage_page(
    overview: &UsageOverview,
    history: &UsageHistory,
    now_ms: i64,
) -> UsagePage {
    let reading = *history != UsageHistory::Read;
    // "No sessions recorded yet" can't be said while the sessions are still being read.
    let notice =
        notice(overview).filter(|notice| !reading || *notice != UsageNotice::NoSessionsYet);
    UsagePage {
        notice,
        headline: headline(overview, reading),
        context: context_summary(overview, reading),
        set_aside: set_aside_line(overview),
        loads: loads_section(overview, history, now_ms),
        always_loaded: always_loaded(overview, now_ms),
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
