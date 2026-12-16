//! What the Usage page shows below the chart once usage can be judged, in place of every list:
//! the fixes that apply (most saving first), what was used with how often and its trend, and
//! one line to the rest. Each fix and link opens its own list, a review, in place of the
//! summary; the lists themselves are [`LoadGroup`]s, drawn as the page draws its groups.

use super::usage_presenters::{
    AlwaysLoaded, BarPart, GroupKind, LoadGroup, LoadRow, LoadsIntro, LoadsSection, RowAction,
    cant_tell_reasons_with, period_phrase, short_count, token_count, usage_text,
};
use crate::features::resource_components::kind_label;
use crate::presenters::grouped_count as grouped;
use domain::identifiers::ResourceId;
use engine::insights::usage_overview::{
    INSTRUCTION_LINES_GUIDANCE, UsageOverview, UsageRow, UsageVerdict, earns_its_place,
};

/// How many used rows show before "Show all".
pub(crate) const USED_SHOWN: usize = 5;
pub(crate) const BACK: &str = "Back to Usage";
pub(crate) const FIXES_HEADING: &str = "What to fix";
pub(crate) const REVIEW_INSTRUCTIONS: &str = "Instructions";
/// A review whose list emptied while open: everything in it was fixed.
pub(crate) const REVIEW_EMPTY: &str = "Nothing left here.";

/// A list the summary opens in its place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Review {
    Unused,
    StillLoading,
    Copies,
    Instructions,
    NotEnoughData,
}

impl Review {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Unused => "unused",
            Self::StillLoading => "still-loading",
            Self::Copies => "copies",
            Self::Instructions => "instructions",
            Self::NotEnoughData => "not-enough-data",
        }
    }
}

/// One fix: what's wrong, said with its count, what it costs, and the list that fixes it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FixCard {
    pub(crate) review: Review,
    /// "122 resources went unused".
    pub(crate) title: String,
    pub(crate) body: String,
    /// "Up to 14.7k per session"; `None` when fixing it saves nothing at session start.
    pub(crate) saves: Option<String>,
    /// "Review 122".
    pub(crate) action: String,
    tokens: u64,
}

/// A Resource used in the period: how often, its trend, and what it costs.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsedRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) kind: &'static str,
    /// "1 in 3 sessions", "Once in 19 sessions", "Kept, so it isn’t suggested until it changes".
    pub(crate) usage: String,
    /// Loads in each slice of the period, oldest first, as a share of the busiest; empty when
    /// its harnesses don't time their loads.
    pub(crate) trend: Vec<f32>,
    /// "92 at start".
    pub(crate) startup: Option<String>,
    /// "1,420 per use".
    pub(crate) per_use: Option<String>,
    pub(crate) label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsedSection {
    /// "Used in the last 7 days".
    pub(crate) heading: String,
    /// "3 resources, 250 per session".
    pub(crate) meta: String,
    /// Every used row the engine sent, most used first; the first [`USED_SHOWN`] show until the
    /// section is opened in place.
    pub(crate) rows: Vec<UsedRow>,
    /// "Showing 15 of 18" when the engine sent fewer rows than were used.
    pub(crate) capped: Option<String>,
}

/// A chart legend entry that opens the list behind its stretch of the bars, for the lists the
/// summary has no fix for: the Instructions, and what Kitling can't judge yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LegendLink {
    pub(crate) part: BarPart,
    pub(crate) review: Review,
    /// "Not enough data yet (34)".
    pub(crate) label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Summary {
    pub(crate) fixes: Vec<FixCard>,
    /// "Everything that loads was used in the last 30 days." when there's nothing to fix.
    pub(crate) all_clear: Option<String>,
    pub(crate) used: Option<UsedSection>,
    /// What the person set aside: "74 resources turned off, 4 run only when you ask".
    pub(crate) set_aside: Option<String>,
    pub(crate) legend: Vec<LegendLink>,
    /// The lists the summary opens that aren't one of the page's groups whole.
    reviews: Vec<(Review, LoadGroup)>,
}

impl Summary {
    /// The list `review` opens; `None` for Instructions, which open as their own table, and for
    /// a list with nothing in it.
    pub(crate) fn group<'a>(
        &'a self,
        loads: &'a LoadsSection,
        review: Review,
    ) -> Option<&'a LoadGroup> {
        let whole = |kind: GroupKind| loads.groups.iter().find(|group| group.kind == kind);
        match review {
            Review::Unused => whole(GroupKind::NotPickedUp),
            Review::Instructions => None,
            review => self
                .reviews
                .iter()
                .find(|(kind, _)| *kind == review)
                .map(|(_, group)| group),
        }
    }
}

/// The summary, once usage can be judged: `None` while sessions are read, while Kitling
/// watches for enough sessions, and when a notice says why nothing can be judged; the page
/// shows its lists then.
pub(crate) fn summary(
    overview: &UsageOverview,
    loads: &LoadsSection,
    always: Option<&AlwaysLoaded>,
    set_aside: Option<String>,
    now_ms: i64,
) -> Option<Summary> {
    if matches!(
        loads.intro,
        Some(LoadsIntro::Reading | LoadsIntro::Watching { .. })
    ) || loads.status.is_some()
    {
        return None;
    }
    let group = |kind: GroupKind| loads.groups.iter().find(|group| group.kind == kind);
    let mut fixes = Vec::new();
    let mut reviews = Vec::new();

    if let Some(unused) = group(GroupKind::NotPickedUp).filter(|group| !group.rows.is_empty()) {
        unused_fixes(overview, unused, &mut fixes, &mut reviews);
    }
    if let Some(cant_tell) = group(GroupKind::CantTell) {
        held_back_fixes(overview, cant_tell, &mut fixes, &mut reviews);
    }
    fixes.extend(always.and_then(instructions_fix));
    // Most saving first; a fix that saves nothing at session start last.
    fixes.sort_by_key(|fix| std::cmp::Reverse(fix.tokens));
    Some(finish(
        overview, loads, always, set_aside, fixes, reviews, now_ms,
    ))
}

/// What went unused, and the copies of used ones among it.
fn unused_fixes(
    overview: &UsageOverview,
    unused: &LoadGroup,
    fixes: &mut Vec<FixCard>,
    reviews: &mut Vec<(Review, LoadGroup)>,
) {
    let tokens = sum(&unused.rows);
    fixes.push(FixCard {
        review: Review::Unused,
        title: format!("{} went unused", resources(&unused.count)),
        body: format!(
            "None of them was used {}. Turn off what you don’t need, or have it run only \
                 when you ask.",
            period_phrase(overview.window)
        ),
        saves: saves(tokens, unused.capped.is_some()),
        action: format!("Review {}", unused.count),
        tokens,
    });
    let copies = unused
        .rows
        .iter()
        .filter(|row| row.action == Some(RowAction::DeleteCopy))
        .cloned()
        .collect::<Vec<_>>();
    if !copies.is_empty() {
        let tokens = sum(&copies);
        let count = grouped(copies.len() as u64);
        fixes.push(FixCard {
            review: Review::Copies,
            title: if copies.len() == 1 {
                "1 unused copy of one you use".to_owned()
            } else {
                format!("{count} unused copies of ones you use")
            },
            body: "Each has the same name as one you used. Delete the copy and keep the one \
                       you use."
                .to_owned(),
            saves: saves(tokens, false),
            action: format!("Review {count}"),
            tokens,
        });
        reviews.push((
            Review::Copies,
            part_of(
                unused,
                "Unused copies",
                copies,
                Some("Each has the same name as one you used.".to_owned()),
                Vec::new(),
            ),
        ));
    }
}

/// What Kitling can't judge: the turned-off ones a harness still loads are a fix; the rest open
/// from the summary's last line.
fn held_back_fixes(
    overview: &UsageOverview,
    cant_tell: &LoadGroup,
    fixes: &mut Vec<FixCard>,
    reviews: &mut Vec<(Review, LoadGroup)>,
) {
    let (off, waiting): (Vec<LoadRow>, Vec<LoadRow>) =
        cant_tell.rows.iter().cloned().partition(|row| row.off);
    let off_count = off.len().max(overview.listed_counts.not_judged.off);
    if off_count > 0 {
        let tokens = sum(&off);
        let count = grouped(off_count as u64);
        fixes.push(FixCard {
            review: Review::StillLoading,
            title: format!("{count} you turned off still load"),
            body: "A harness keeps its own copy of each, so they still load at the start of \
                       every session."
                .to_owned(),
            saves: saves(tokens, off.len() < off_count),
            action: format!("Review {count}"),
            tokens,
        });
        reviews.push((
            Review::StillLoading,
            part_of(
                cant_tell,
                "Still loading while off",
                off,
                Some("Turned off in Kitling, but a harness keeps its own copy of each.".to_owned()),
                Vec::new(),
            ),
        ));
    }
    // The engine's count, past the rows it sent: what it can't judge less what is off.
    let held = &overview.listed_counts.not_judged;
    let waiting_count = held
        .total()
        .saturating_sub(held.kept + held.automatic_invocation_off + held.off)
        .max(waiting.len());
    if waiting_count > 0 {
        let mut list = part_of(
            cant_tell,
            GroupKind::CantTell.heading(),
            waiting,
            None,
            cant_tell_reasons_with(overview, false),
        );
        list.count = grouped(waiting_count as u64);
        list.title = format!("{} ({})", list.heading, list.count);
        reviews.push((Review::NotEnoughData, list));
    }
}

/// Instructions longer than the guidance: they can only be trimmed, so they save nothing here.
fn instructions_fix(always: &AlwaysLoaded) -> Option<FixCard> {
    let over = always
        .rows
        .iter()
        .filter(|row| row.over)
        .collect::<Vec<_>>();
    over.first().map(|first| FixCard {
        review: Review::Instructions,
        title: if over.len() == 1 {
            format!("{} is over {INSTRUCTION_LINES_GUIDANCE} lines", first.name)
        } else {
            format!(
                "{} Instructions are over {INSTRUCTION_LINES_GUIDANCE} lines",
                grouped(over.len() as u64)
            )
        },
        body: "Instructions load in full at the start of every session, so shorter ones \
                       leave more room for the work."
            .to_owned(),
        saves: None,
        action: "Review".to_owned(),
        tokens: 0,
    })
}

/// The summary around its fixes: what shows when there are none, what was used, and its last
/// line.
fn finish(
    overview: &UsageOverview,
    loads: &LoadsSection,
    always: Option<&AlwaysLoaded>,
    set_aside: Option<String>,
    fixes: Vec<FixCard>,
    reviews: Vec<(Review, LoadGroup)>,
    now_ms: i64,
) -> Summary {
    let group = |kind: GroupKind| loads.groups.iter().find(|group| group.kind == kind);
    let all_clear = fixes
        .is_empty()
        .then(|| match &loads.intro {
            Some(LoadsIntro::Note { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .flatten();

    let mut legend = Vec::new();
    if let Some(always) = always.filter(|always| !always.rows.is_empty()) {
        legend.push(LegendLink {
            part: BarPart::Instructions,
            review: Review::Instructions,
            label: format!(
                "{} ({})",
                BarPart::Instructions.label(),
                grouped(always.rows.len() as u64)
            ),
        });
    }
    if let Some((_, waiting)) = reviews
        .iter()
        .find(|(review, _)| *review == Review::NotEnoughData)
    {
        legend.push(LegendLink {
            part: BarPart::CantTell,
            review: Review::NotEnoughData,
            label: format!("{} ({})", BarPart::CantTell.label(), waiting.count),
        });
    }

    Summary {
        fixes,
        all_clear,
        used: used_section(overview, group(GroupKind::Earning), now_ms),
        set_aside,
        legend,
        reviews,
    }
}

fn used_section(
    overview: &UsageOverview,
    earning: Option<&LoadGroup>,
    now_ms: i64,
) -> Option<UsedSection> {
    let earning = earning?;
    let mut rows = overview
        .listed
        .iter()
        .filter(|row| earns_its_place(row))
        .collect::<Vec<_>>();
    if rows.is_empty() {
        return None;
    }
    // Most used first; what was kept rather than used after it.
    rows.sort_by_key(|row| std::cmp::Reverse(loads(row)));
    Some(UsedSection {
        heading: format!("Used {}", period_phrase(overview.window)),
        meta: earning.meta.as_ref().map_or_else(
            || resources(&earning.count),
            |meta| format!("{}, {meta}", resources(&earning.count)),
        ),
        capped: earning.capped.clone(),
        rows: rows.into_iter().map(|row| used_row(row, now_ms)).collect(),
    })
}

fn used_row(row: &UsageRow, now_ms: i64) -> UsedRow {
    let usage = usage_text(row, now_ms);
    let busiest = row.load_buckets.iter().copied().max().unwrap_or(0);
    #[allow(
        clippy::cast_precision_loss,
        reason = "a bar's height needs no more than f32 precision"
    )]
    let trend = if busiest == 0 {
        Vec::new()
    } else {
        row.load_buckets
            .iter()
            .map(|loads| *loads as f32 / busiest as f32)
            .collect()
    };
    let startup =
        (row.idle_tokens > 0).then(|| format!("{} at start", token_count(row.idle_tokens)));
    let per_use = row
        .per_use_tokens
        .filter(|tokens| *tokens > 0)
        .map(|tokens| format!("{} per use", token_count(tokens)));
    let label = [
        Some(row.name.clone()),
        Some(kind_label(row.kind).to_owned()),
        Some(usage.clone()),
        startup.clone(),
        per_use.clone(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    UsedRow {
        resource_id: row.resource_id.clone(),
        name: row.name.clone(),
        kind: kind_label(row.kind),
        usage,
        trend,
        startup,
        per_use,
        label,
    }
}

const fn loads(row: &UsageRow) -> u64 {
    match row.verdict {
        UsageVerdict::Used { loads, .. } => loads,
        UsageVerdict::Candidate(_) | UsageVerdict::HeldBack(_) => 0,
    }
}

/// Some of `group`'s rows as a list of their own, under `heading`.
fn part_of(
    group: &LoadGroup,
    heading: &'static str,
    rows: Vec<LoadRow>,
    explainer: Option<String>,
    reasons: Vec<String>,
) -> LoadGroup {
    let count = grouped(rows.len() as u64);
    let tokens = sum(&rows);
    LoadGroup {
        kind: group.kind,
        heading,
        title: format!("{heading} ({count})"),
        count,
        meta: (tokens > 0).then(|| format!("{} per session", short_count(tokens))),
        explainer,
        reasons,
        rows,
        capped: None,
        open: true,
    }
}

fn sum(rows: &[LoadRow]) -> u64 {
    rows.iter()
        .fold(0_u64, |total, row| total.saturating_add(row.tokens))
}

/// "1 resource", "122 resources", from a count already written out.
fn resources(count: &str) -> String {
    if count == "1" {
        "1 resource".to_owned()
    } else {
        format!("{count} resources")
    }
}

/// "Up to 14.7k per session": a row's cost is the most any harness it reaches loads, so a sum
/// is at most what one harness saves; "at least" when the engine sent only some of the rows.
fn saves(tokens: u64, capped: bool) -> Option<String> {
    (tokens > 0).then(|| {
        format!(
            "{} {} per session",
            if capped { "At least" } else { "Up to" },
            short_count(tokens)
        )
    })
}

#[cfg(test)]
#[path = "usage_summary_tests.rs"]
mod tests;
