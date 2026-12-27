//! What the Usage page shows below the chart once usage can be judged, in place of every list.
//!
//! Each fix opens its own list, a review, in place of the summary (the lists themselves are
//! [`LoadGroup`]s, drawn as the page draws its groups), or the one Instruction to trim in the
//! editor.

use super::usage_presenters::{
    GroupKind, KindFilter, LoadGroup, LoadRow, LoadsIntro, LoadsSection, RowAction, edit_label,
    how_often, kind_filters, period_phrase, short_count, token_count, usage_text,
};
use crate::features::resource_components::kind_label;
use crate::presenters::grouped_count as grouped;
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use engine::insights::usage_overview::{
    INSTRUCTION_LINES_GUIDANCE, UsageOverview, UsageRow, UsageVerdict, earns_its_place,
};
use std::collections::HashMap;

pub(crate) const BACK: &str = "Back to Usage";
pub(crate) const USED_COLUMN_NAME: &str = "Name";
pub(crate) const USED_COLUMN_KIND: &str = "Kind";
pub(crate) const USED_COLUMN_HOW_OFTEN: &str = "How often";
pub(crate) const USED_COLUMN_TREND: &str = "Trend";
pub(crate) const USED_COLUMN_AT_START: &str = "Tokens at start";
pub(crate) const USED_COLUMN_PER_USE: &str = "Tokens / use";
/// An at-start cell whose listing size isn't known.
pub(crate) const UNKNOWN_SIZE: &str = "—";
pub(crate) const FIXES_HEADING: &str = "What to fix";
/// A review whose list emptied while open: everything in it was fixed.
pub(crate) const REVIEW_EMPTY: &str = "Nothing left here.";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Review {
    Unused,
    StillLoading,
    Copies,
}

impl Review {
    pub(crate) const fn slug(self) -> &'static str {
        match self {
            Self::Unused => "unused",
            Self::StillLoading => "still-loading",
            Self::Copies => "copies",
        }
    }

    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Unused => "Unused",
            Self::StillLoading => "Still loading while off",
            Self::Copies => "Unused copies",
        }
    }
}

/// What a fix's button opens: the list that fixes it, or the one Resource to edit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FixOpen {
    Review(Review),
    Edit(ResourceId),
}

/// One fix, on one line: what's wrong, said with its count, what it costs, and what fixes it.
/// Why it's wrong is said by the list it opens.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FixCard {
    pub(crate) open: FixOpen,
    /// "122 resources went unused".
    pub(crate) title: String,
    /// "264 lines", "60 more had too few sessions to judge": what the title leaves out.
    pub(crate) note: Option<String>,
    /// "Up to 14.7k per session"; `None` when fixing it saves nothing at session start.
    pub(crate) saves: Option<String>,
    /// "Review 122", "Edit CLAUDE.md".
    pub(crate) action: String,
    tokens: u64,
}

impl FixCard {
    /// Unique among the summary's fixes: "unused", "edit-<resource id>".
    pub(crate) fn slug(&self) -> String {
        match &self.open {
            FixOpen::Review(review) => review.slug().to_owned(),
            FixOpen::Edit(resource_id) => format!("edit-{}", resource_id.as_str()),
        }
    }
}

/// A Resource used in the period: how often, its trend, and what it costs. Its cells hold bare
/// values; the table's column headings say what they count.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsedRow {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) resource_kind: ResourceKind,
    pub(crate) kind: &'static str,
    /// "Once", "12 times", "Kept"; see [`how_often`].
    pub(crate) how_often: String,
    /// Loads in each slice of the period, oldest first, as a share of the busiest; empty when
    /// its harnesses don't time their loads.
    pub(crate) trend: Vec<f32>,
    /// "92"; [`UNKNOWN_SIZE`] when its listing size isn't known.
    pub(crate) startup: String,
    /// "1,420".
    pub(crate) per_use: Option<String>,
    /// The whole row in words, with the units and trend the cells leave to the headings and the
    /// bars: "review, Skill, Used 12 times, fading, 92 tokens at start, 1,420 per use".
    pub(crate) label: String,
    /// Where its row is among those of the page's Used group, whose actions its menu offers.
    pub(crate) earning: Option<usize>,
    loads: u64,
    idle_tokens: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum UsedSort {
    #[default]
    MostUsed,
    CostAtStart,
}

impl UsedSort {
    pub(crate) const ALL: [Self; 2] = [Self::MostUsed, Self::CostAtStart];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::MostUsed => "Most used",
            Self::CostAtStart => "Cost at start",
        }
    }
}

/// Everything used in the period, as one table: every row shows, and its heading counts the
/// rows it holds.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsedSection {
    /// "Used in the last 7 days".
    pub(crate) heading: String,
    /// "18": how many rows the table holds.
    pub(crate) count: String,
    /// Every used row, most used first.
    pub(crate) rows: Vec<UsedRow>,
    /// A filter per kind, after All; none while every row is one kind.
    pub(crate) kinds: Vec<KindFilter>,
}

impl UsedSection {
    /// The places in `rows` of the rows of `kind` (every row for `None`), in `sort`'s order;
    /// rows that tie keep the most used first.
    pub(crate) fn shown(&self, sort: UsedSort, kind: Option<ResourceKind>) -> Vec<usize> {
        let mut places = (0..self.rows.len())
            .filter(|place| kind.is_none_or(|kind| self.rows[*place].resource_kind == kind))
            .collect::<Vec<_>>();
        if sort == UsedSort::CostAtStart {
            places.sort_by_key(|place| std::cmp::Reverse(self.rows[*place].idle_tokens));
        }
        places
    }

    /// Whether the table shows a Kind column: only while it holds more than one kind.
    pub(crate) const fn mixed_kinds(&self) -> bool {
        !self.kinds.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Summary {
    pub(crate) fixes: Vec<FixCard>,
    /// "Everything that loads was used in the last 30 days." when there's nothing to fix.
    pub(crate) all_clear: Option<String>,
    pub(crate) used: Option<UsedSection>,
    /// What the person set aside: "74 resources turned off, 4 run only when you ask".
    pub(crate) set_aside: Option<String>,
    /// The lists the summary opens that aren't one of the page's groups whole.
    reviews: Vec<(Review, LoadGroup)>,
}

impl Summary {
    /// The list `review` opens; `None` for a list with nothing in it.
    pub(crate) fn group(&self, review: Review) -> Option<&LoadGroup> {
        self.reviews
            .iter()
            .find(|(kind, _)| *kind == review)
            .map(|(_, group)| group)
    }
}

/// The summary, once usage can be judged: `None` while sessions are read, while Kitling
/// watches for enough sessions, and when a notice says why nothing can be judged; the page
/// shows its lists then.
pub(crate) fn summary(
    overview: &UsageOverview,
    loads: &LoadsSection,
    set_aside: Option<String>,
    now_ms: i64,
) -> Option<Summary> {
    if matches!(loads.intro, Some(LoadsIntro::Reading)) || loads.status.is_some() {
        return None;
    }
    let group = |kind: GroupKind| loads.groups.iter().find(|group| group.kind == kind);
    let mut fixes = Vec::new();
    let mut reviews = Vec::new();

    if let Some(unused) = group(GroupKind::NotPickedUp).filter(|group| !group.rows.is_empty()) {
        unused_fixes(unused, &mut fixes, &mut reviews);
    }
    if let Some(cant_tell) = group(GroupKind::CantTell) {
        held_back_fixes(overview, cant_tell, &mut fixes, &mut reviews);
    }
    fixes.extend(instruction_fixes(overview));
    // Most saving first; a fix that saves nothing at session start last.
    fixes.sort_by_key(|fix| std::cmp::Reverse(fix.tokens));
    Some(finish(overview, loads, set_aside, fixes, reviews, now_ms))
}

/// What went unused, and the copies of used ones among it. Low-evidence rows (too few sessions
/// to be sure) are omitted so the list only asks the user to act on confident findings; how many
/// is said, since a shorter period leaves out more and would otherwise seem to find less unused.
fn unused_fixes(
    unused: &LoadGroup,
    fixes: &mut Vec<FixCard>,
    reviews: &mut Vec<(Review, LoadGroup)>,
) {
    let confident = unused
        .rows
        .iter()
        .filter(|row| !row.low_evidence)
        .cloned()
        .collect::<Vec<_>>();
    if confident.is_empty() {
        return;
    }
    let dropped = unused.rows.len().saturating_sub(confident.len());
    let total = unused
        .total_count
        .saturating_sub(dropped)
        .max(confident.len());
    let capped = confident.len() < total;
    let count = grouped(total as u64);
    let tokens = sum(&confident);
    let meta = saves(tokens, capped);
    let left_out = (dropped > 0).then(|| {
        format!(
            "{} more had too few sessions to judge",
            grouped(dropped as u64)
        )
    });
    let showing = capped.then(|| {
        format!(
            "Showing the largest {} of {count}",
            grouped(confident.len() as u64)
        )
    });
    let explainer = unused
        .explainer
        .iter()
        .cloned()
        .chain(
            [&left_out, &showing]
                .into_iter()
                .flatten()
                .map(|sentence| format!("{sentence}.")),
        )
        .collect::<Vec<_>>()
        .join(" ");
    fixes.push(FixCard {
        open: FixOpen::Review(Review::Unused),
        title: format!("{} went unused", resources(&count)),
        note: left_out,
        saves: meta.clone(),
        action: format!("Review {count}"),
        tokens,
    });
    reviews.push((
        Review::Unused,
        LoadGroup {
            kind: unused.kind,
            heading: unused.heading,
            title: format!("{} ({count})", unused.heading),
            count,
            total_count: total,
            meta,
            explainer: Some(explainer),
            reasons: unused.reasons.clone(),
            capped: None,
            rows: confident.clone(),
            open: true,
        },
    ));
    let copies = confident
        .iter()
        .filter(|row| row.action == Some(RowAction::DeleteCopy))
        .cloned()
        .collect::<Vec<_>>();
    if !copies.is_empty() {
        let tokens = sum(&copies);
        let count = grouped(copies.len() as u64);
        fixes.push(FixCard {
            open: FixOpen::Review(Review::Copies),
            title: if copies.len() == 1 {
                "1 unused copy of one you use".to_owned()
            } else {
                format!("{count} unused copies of ones you use")
            },
            note: None,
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

/// What Kitling can't judge: the turned-off ones a harness still loads are a fix.
fn held_back_fixes(
    overview: &UsageOverview,
    cant_tell: &LoadGroup,
    fixes: &mut Vec<FixCard>,
    reviews: &mut Vec<(Review, LoadGroup)>,
) {
    let off = cant_tell
        .rows
        .iter()
        .filter(|row| row.off)
        .cloned()
        .collect::<Vec<LoadRow>>();
    let off_count = off.len().max(overview.listed_counts.not_judged.off);
    if off_count > 0 {
        let tokens = sum(&off);
        let count = grouped(off_count as u64);
        fixes.push(FixCard {
            open: FixOpen::Review(Review::StillLoading),
            title: format!("{count} you turned off still load"),
            note: None,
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
                Some(
                    "Turned off in Kitling, but a harness still keeps its own copy. Trash the \
                     copy to stop it loading—it stays Off in your Library."
                        .to_owned(),
                ),
                Vec::new(),
            ),
        ));
    }
}

/// Each Instruction longer than the guidance, opened in the editor to trim: it loads in full
/// every session, so it saves nothing here.
fn instruction_fixes(overview: &UsageOverview) -> impl Iterator<Item = FixCard> + '_ {
    overview.instructions.iter().filter_map(|row| {
        let lines = row
            .instruction_lines
            .filter(|lines| *lines > INSTRUCTION_LINES_GUIDANCE)?;
        Some(FixCard {
            open: FixOpen::Edit(row.resource_id.clone()),
            title: format!("{} is over {INSTRUCTION_LINES_GUIDANCE} lines", row.name),
            note: Some(format!("{} lines", grouped(lines))),
            saves: None,
            action: edit_label(&row.name),
            tokens: 0,
        })
    })
}

fn finish(
    overview: &UsageOverview,
    loads: &LoadsSection,
    set_aside: Option<String>,
    fixes: Vec<FixCard>,
    reviews: Vec<(Review, LoadGroup)>,
    now_ms: i64,
) -> Summary {
    let all_clear = fixes
        .is_empty()
        .then(|| match &loads.intro {
            Some(LoadsIntro::Note { text, .. }) => Some(text.clone()),
            _ => None,
        })
        .flatten();

    Summary {
        fixes,
        all_clear,
        used: used_section(overview, loads, now_ms),
        set_aside,
        reviews,
    }
}

fn used_section(
    overview: &UsageOverview,
    loads_section: &LoadsSection,
    now_ms: i64,
) -> Option<UsedSection> {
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
    let earning = loads_section
        .groups
        .iter()
        .find(|group| group.kind == GroupKind::Earning)
        .into_iter()
        .flat_map(|group| &group.rows)
        .enumerate()
        .map(|(index, load)| (&load.resource_id, index))
        .collect::<HashMap<_, _>>();
    Some(UsedSection {
        heading: format!("Used {}", period_phrase(overview.window)),
        count: grouped(rows.len() as u64),
        kinds: kind_filters(rows.iter().map(|row| row.kind)),
        rows: rows
            .into_iter()
            .map(|row| used_row(row, earning.get(&row.resource_id).copied(), now_ms))
            .collect(),
    })
}

fn used_row(row: &UsageRow, earning: Option<usize>, now_ms: i64) -> UsedRow {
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
    let startup = (row.idle_tokens > 0).then(|| token_count(row.idle_tokens));
    let per_use = row
        .per_use_tokens
        .filter(|tokens| *tokens > 0)
        .map(token_count);
    let label = [
        Some(row.name.clone()),
        Some(kind_label(row.kind).to_owned()),
        Some(usage),
        Some(startup.as_ref().map_or_else(
            || "size at start unknown".to_owned(),
            |tokens| format!("{tokens} tokens at start"),
        )),
        per_use.as_ref().map(|tokens| format!("{tokens} per use")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(", ");
    UsedRow {
        resource_id: row.resource_id.clone(),
        name: row.name.clone(),
        resource_kind: row.kind,
        kind: kind_label(row.kind),
        how_often: how_often(row),
        trend,
        startup: startup.unwrap_or_else(|| UNKNOWN_SIZE.to_owned()),
        per_use,
        label,
        earning,
        loads: loads(row),
        idle_tokens: row.idle_tokens,
    }
}

const fn loads(row: &UsageRow) -> u64 {
    match row.verdict {
        UsageVerdict::Used { loads, .. } => loads,
        UsageVerdict::Candidate(_) | UsageVerdict::HeldBack(_) => 0,
    }
}

fn part_of(
    group: &LoadGroup,
    heading: &'static str,
    rows: Vec<LoadRow>,
    explainer: Option<String>,
    reasons: Vec<String>,
) -> LoadGroup {
    let total_count = rows.len();
    let count = grouped(total_count as u64);
    let tokens = sum(&rows);
    LoadGroup {
        kind: group.kind,
        heading,
        title: format!("{heading} ({count})"),
        count,
        total_count,
        meta: saves(tokens, false),
        explainer,
        reasons,
        rows,
        capped: None,
        open: true,
    }
}

/// What `rows` add to every session together.
fn sum(rows: &[LoadRow]) -> u64 {
    rows.iter()
        .fold(0_u64, |total, row| total.saturating_add(row.idle_tokens))
}

/// `count` is already written out.
fn resources(count: &str) -> String {
    if count == "1" {
        "1 resource".to_owned()
    } else {
        format!("{count} resources")
    }
}

/// "Saves up to 14.7k tokens / session": a row's cost is the most any harness it reaches loads,
/// so a sum is at most what one harness saves; "at least" when the engine sent only some of the
/// rows.
fn saves(tokens: u64, capped: bool) -> Option<String> {
    (tokens > 0).then(|| {
        format!(
            "Saves {} {} tokens / session",
            if capped { "at least" } else { "up to" },
            short_count(tokens)
        )
    })
}

#[cfg(test)]
#[path = "usage_summary_tests.rs"]
mod tests;
