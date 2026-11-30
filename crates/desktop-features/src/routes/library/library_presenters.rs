use crate::routes::library::library_route::LibraryCollectionView;
use crate::routes::resources::resource_presenters::{
    NOT_INSTALLED_ANYWHERE_PHRASE, OFF, harness_resource_status_label,
    resource_description_summary, resource_kind_label, turn_off_label,
};
use desktop_ui::tokens::RESOURCE_GRID_COLUMNS;
use domain::harness::HarnessId;
use engine::{
    insights::{
        activity::{ActivityWindow, ResourceInsightSummary},
        resource_ordering::ResourceSort,
    },
    queries::ResourceScope,
    read_models::{ResourceListEntry, ResourcePage},
};
use gpui::SharedString;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceListPresentation {
    Compact,
    FullCanvas,
    MasterDetail,
}

impl ResourceListPresentation {
    pub(crate) const fn collection_view(
        self,
        preferred: LibraryCollectionView,
    ) -> LibraryCollectionView {
        // Beside the details there is no room for cards, and the view switcher is hidden; the
        // collection alone (a full canvas, or a narrow window's one pane) shows any view.
        match (self, preferred) {
            (Self::MasterDetail, LibraryCollectionView::Grid) => LibraryCollectionView::List,
            _ => preferred,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GridNavigation {
    Left,
    Right,
    Up,
    Down,
}

pub(crate) const fn resource_grid_row_count(item_count: usize) -> usize {
    item_count.div_ceil(RESOURCE_GRID_COLUMNS)
}

/// Moves within a grid of `columns` columns without wrapping; moves off an edge stay put.
pub(crate) fn grid_navigation_index(
    index: usize,
    item_count: usize,
    columns: usize,
    direction: GridNavigation,
) -> usize {
    if item_count == 0 {
        return 0;
    }
    match direction {
        GridNavigation::Left if !index.is_multiple_of(columns) => index - 1,
        GridNavigation::Right if index % columns + 1 < columns && index + 1 < item_count => {
            index + 1
        }
        GridNavigation::Up if index >= columns => index - columns,
        GridNavigation::Down => (index + columns).min(item_count - 1),
        GridNavigation::Left | GridNavigation::Right | GridNavigation::Up => index,
    }
}

pub const fn activity_window_label(window: ActivityWindow) -> &'static str {
    match window {
        ActivityWindow::Days7 => "Last 7 days",
        ActivityWindow::Days30 => "Last 30 days",
        ActivityWindow::Days90 => "Last 90 days",
        ActivityWindow::Lifetime => "All time",
    }
}

pub(crate) const fn resource_sort_label(sort: ResourceSort) -> &'static str {
    match sort {
        ResourceSort::Name => "Name",
        ResourceSort::LastObservedNewest => "Recently used",
        ResourceSort::LastObservedOldest => "Least recently used",
        ResourceSort::LoadsDescending => "Most used",
        ResourceSort::LoadsAscending => "Least used",
        ResourceSort::AverageTokensDescending => "Highest avg. tokens",
        ResourceSort::AverageTokensAscending => "Lowest avg. tokens",
        ResourceSort::ContextImpactDescending => "Highest impact",
        ResourceSort::CurrentFootprintDescending => "Largest footprint",
    }
}

pub(crate) const fn resource_sort_uses_activity(sort: ResourceSort) -> bool {
    matches!(
        sort,
        ResourceSort::LastObservedNewest
            | ResourceSort::LastObservedOldest
            | ResourceSort::LoadsDescending
            | ResourceSort::LoadsAscending
            | ResourceSort::AverageTokensDescending
            | ResourceSort::AverageTokensAscending
            | ResourceSort::ContextImpactDescending
    )
}

pub(crate) fn resource_list_insight_label(insights: &ResourceInsightSummary) -> String {
    resource_list_insight_parts(insights).join(" · ")
}

pub(crate) fn resource_list_insight_parts(insights: &ResourceInsightSummary) -> Vec<String> {
    let mut parts: Vec<String> = resource_recency_part(insights).into_iter().collect();
    if insights.last_observed_at_ms.is_some() && insights.load_count > 0 {
        parts.push(format!(
            "{} {}",
            insights.load_count,
            if insights.load_count == 1 {
                "use"
            } else {
                "uses"
            }
        ));
    }
    parts
}

/// When the Resource was last used, without the count the usage bars already show.
fn resource_recency_part(insights: &ResourceInsightSummary) -> Option<String> {
    insights.last_observed_at_ms.map_or_else(
        || {
            (insights.coverage.status
                == engine::insights::activity::ActivityCoverageStatus::Complete)
                .then(|| "No observed uses".to_owned())
        },
        |used_at_ms| Some(format!("Used {}", used_recency_label(used_at_ms))),
    )
}

pub(crate) fn resource_count_label(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 { "resource" } else { "resources" }
    )
}

/// The resource list's name: what it shows and how many, "Library, 1 item".
pub(crate) fn resource_list_label(scope: &str, count: usize) -> String {
    format!(
        "{scope}, {count} {}",
        if count == 1 { "item" } else { "items" }
    )
}

/// How long ago `used_at_ms` was: "just now", "5m ago", "9h ago", "3d ago".
pub(crate) fn used_recency_label(used_at_ms: i64) -> String {
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_u128, |duration| duration.as_millis());
    let used_at_ms = u128::try_from(used_at_ms).unwrap_or(0);
    let elapsed_minutes = now_ms.saturating_sub(used_at_ms) / 60_000;
    match elapsed_minutes {
        0 => "just now".to_owned(),
        1..=59 => format!("{elapsed_minutes}m ago"),
        60..=1_439 => format!("{}h ago", elapsed_minutes / 60),
        _ => format!("{}d ago", elapsed_minutes / 1_440),
    }
}

pub(crate) fn resource_row_accessible_label(
    harness: Option<HarnessId>,
    row: &ResourceListEntry,
    kind: &str,
) -> String {
    let status =
        harness_resource_status_label(row.harness_source_status, row.harness_installation_status);
    let mut label = harness.map_or_else(
        || format!("{}, {} in the Library", row.name, kind),
        |harness| {
            let base = format!(
                "{}, {} in {}",
                row.name,
                kind,
                runtime::harness_catalog::display_name(harness)
            );
            match status {
                Some(status) => format!("{base}, {status}"),
                None => base,
            }
        },
    );
    let insight_label = resource_list_insight_label(&row.insights);
    if !insight_label.is_empty() {
        label.push_str(", ");
        label.push_str(&insight_label);
        label.push_str(", ");
        label.push_str(activity_window_label(row.insights.window));
    }
    label
}

/// Stable activity levels within the selected reporting window.
pub(crate) const fn resource_usage_bars(count: u64) -> usize {
    match count {
        0 => 0,
        1..=9 => 1,
        10..=49 => 2,
        _ => 3,
    }
}

/// The short count beside the usage meter, so the bars say what they measure; `None` when
/// nothing was used, where the empty bars say enough. Counts past 999 stay short.
pub(crate) fn resource_usage_caption(count: u64) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 use".to_owned()),
        2..=999 => Some(format!("{count} uses")),
        _ => Some("999+ uses".to_owned()),
    }
}

/// The usage meter's level, 0 to 3, or `None` when nothing reports this Resource's usage: an
/// empty meter there would look like "never used" when it only means "not known".
pub(crate) fn resource_usage_level(insights: &ResourceInsightSummary) -> Option<usize> {
    (insights.load_count > 0
        || insights.coverage.status
            != engine::insights::activity::ActivityCoverageStatus::Unavailable)
        .then(|| resource_usage_bars(insights.load_count))
}

pub(crate) const fn resource_sort_shows_usage(sort: ResourceSort) -> bool {
    matches!(
        sort,
        ResourceSort::LastObservedNewest
            | ResourceSort::LastObservedOldest
            | ResourceSort::LoadsDescending
            | ResourceSort::LoadsAscending
    )
}

/// Whether rows show the kind icon. An "is" kind filter makes every row the same kind, so the
/// icon would repeat without saying anything.
pub(crate) fn rows_show_kind_icon(
    filter: crate::routes::library::library_projection::KindFilter,
    operator: engine::queries::ResourceFilterOperator,
) -> bool {
    filter == crate::routes::library::library_projection::KindFilter::All
        || operator == engine::queries::ResourceFilterOperator::IsNot
}

pub(crate) fn resource_usage_label(insights: &ResourceInsightSummary) -> String {
    let count = insights.load_count;
    let usage = if count == 0 {
        "No recorded uses".to_owned()
    } else {
        format!(
            "{count} recorded {}",
            if count == 1 { "use" } else { "uses" }
        )
    };
    let usage = format!("{usage} · {}", activity_window_label(insights.window));
    // Only an observed use adds recency; "No observed uses" would repeat "No recorded uses".
    match insights
        .last_observed_at_ms
        .and_then(|_| resource_recency_part(insights))
    {
        Some(recency) => format!("{recency} · {usage}"),
        None => usage,
    }
}

/// Whether a list row shows the "Not installed anywhere" badge. Availability is only
/// Library-wide in the Library lens; a project lens counts that project's copies alone.
pub(crate) fn resource_row_not_installed_anywhere(
    row: &ResourceListEntry,
    scope: &ResourceScope,
) -> bool {
    // `available_harnesses` lists harnesses with a present source or an active installation;
    // `plugin_harnesses` those whose enabled plugin loads the Skill, though Kitling keeps no copy.
    *scope == ResourceScope::User
        && row.source_count > 0
        && row.available_harnesses.is_empty()
        && row.plugin_harnesses.is_empty()
}

/// A list row's metadata line: the harness status alone. Usage lives in the usage bars' tooltip.
pub(crate) fn resource_row_metadata_label(row: &ResourceListEntry) -> Option<String> {
    harness_resource_status_label(row.harness_source_status, row.harness_installation_status)
        .map(str::to_owned)
}

/// The display strings of one Resource list row or grid card, derived once per projected page
/// so rendering a visible row only clones shared strings.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceRowLabels {
    pub name: SharedString,
    /// The one-line description, led by where the Resource came from when another row on the
    /// page shares its name.
    pub description: SharedString,
    /// The whole description (same lead), for the description's tooltip.
    pub full_description: SharedString,
    /// The stable accessibility id, `resource-{id}`.
    pub accessibility_id: SharedString,
    /// The row's accessible name, which also carries the badge the name otherwise overrides.
    pub accessible_label: SharedString,
    pub metadata: Option<SharedString>,
    pub usage: SharedString,
    /// Whether the row shows the "Not installed anywhere" badge.
    pub installed_nowhere: bool,
    /// The Resource is off: its description leads with "Off" and its kind icon dims.
    pub off: bool,
    /// What became of an edit made in a harness folder, shown before the description.
    pub edit_lead: Option<EditLead>,
}

/// A row's word on an edit made in a harness folder (docs/library-control-plan.md, Phase 5).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditLead {
    /// "Edited in Claude Code · just now", or "Needs you · Claude Code's copy was changed".
    pub text: SharedString,
    /// The edit waits for the user: the lead reads in the warning colour beside a warning icon.
    pub needs_you: bool,
}

/// The row's lead for an edit `row` took in from a harness, or one that waits for the user;
/// `None` for neither. `now_ms` is the clock the time reads against.
pub(crate) fn edit_lead(row: &ResourceListEntry, now_ms: i64) -> Option<EditLead> {
    if let Some(harness) = row.waiting_edit {
        return Some(EditLead {
            text: format!(
                "Needs you · {}'s copy was changed",
                runtime::harness_catalog::display_name(harness)
            )
            .into(),
            needs_you: true,
        });
    }
    row.edited_in.as_ref().map(|edited| EditLead {
        text: format!(
            "Edited in {} · {}",
            runtime::harness_catalog::display_name(edited.harness),
            crate::features::relative_time::ago(
                edited.at_ms,
                now_ms,
                crate::features::relative_time::AgoStyle::Words
            )
        )
        .into(),
        needs_you: false,
    })
}

/// A row's description with where it came from first, so truncation keeps the source.
pub(crate) fn row_description(description: &str, plugin: &str) -> String {
    if description.is_empty() {
        plugin.to_owned()
    } else {
        format!("{plugin} · {description}")
    }
}

/// The collection footer's button: "Show 12 more", the rows stored but not yet loaded.
pub(crate) fn show_more_label(total: usize, loaded: usize) -> String {
    format!("Show {} more", total.saturating_sub(loaded))
}

/// Where a row's Resource came from, for telling rows that share a name apart: the folder of
/// its first native source, or its Library id when Kitling holds the only copy.
fn resource_row_origin(row: &ResourceListEntry) -> String {
    row.origin_summary.as_deref().map_or_else(
        || format!("Kitling copy {}", row.id),
        |folder| {
            format!(
                "From {}",
                crate::routes::settings::agents_settings::display_path(std::path::Path::new(
                    folder
                ))
            )
        },
    )
}

/// Derives every page row's labels for the harness `lens` (`Some` only for an "is" filter),
/// with relative times read against `now_ms`.
pub(crate) fn resource_row_labels(
    page: &ResourcePage,
    lens: Option<HarnessId>,
    now_ms: i64,
) -> Rc<[ResourceRowLabels]> {
    let mut name_counts = std::collections::HashMap::<String, usize>::new();
    for row in &page.entries {
        *name_counts.entry(row.name.to_lowercase()).or_default() += 1;
    }
    page.entries
        .iter()
        .map(|row| {
            // An Off row is in no harness on purpose, and says Off instead.
            let installed_nowhere =
                !row.off && resource_row_not_installed_anywhere(row, &page.scope);
            let mut accessible_label =
                resource_row_accessible_label(lens, row, resource_kind_label(row.kind));
            let origin = (name_counts
                .get(&row.name.to_lowercase())
                .copied()
                .unwrap_or_default()
                > 1)
            .then(|| resource_row_origin(row));
            if let Some(origin) = &origin {
                accessible_label.push_str(", ");
                accessible_label.push_str(origin);
            }
            if installed_nowhere {
                accessible_label.push_str(", ");
                accessible_label.push_str(NOT_INSTALLED_ANYWHERE_PHRASE);
            }
            if row.off {
                accessible_label.push_str(", ");
                accessible_label.push_str(OFF);
            }
            let edit_lead = edit_lead(row, now_ms);
            if let Some(lead) = &edit_lead {
                accessible_label.push_str(", ");
                accessible_label.push_str(&lead.text.replace(" · ", ", "));
            }
            let summary = resource_description_summary(&row.description);
            let (description, full_description) = match &origin {
                Some(origin) => (
                    row_description(&summary, origin),
                    row_description(&row.description, origin),
                ),
                None => (summary, row.description.clone()),
            };
            // "Off" leads, as a plugin's name does, so truncation keeps it.
            let (description, full_description) = if row.off {
                (
                    row_description(&description, OFF),
                    row_description(&full_description, OFF),
                )
            } else {
                (description, full_description)
            };
            // The tooltip leads with the edit too; the row draws it as its own coloured part.
            let full_description = match &edit_lead {
                Some(lead) => row_description(&full_description, &lead.text),
                None => full_description,
            };
            ResourceRowLabels {
                name: SharedString::from(row.name.clone()),
                description: SharedString::from(description),
                full_description: SharedString::from(full_description),
                accessibility_id: SharedString::from(format!("resource-{}", row.id)),
                accessible_label: SharedString::from(accessible_label),
                metadata: resource_row_metadata_label(row).map(SharedString::from),
                usage: SharedString::from(resource_usage_label(&row.insights)),
                installed_nowhere,
                off: row.off,
                edit_lead,
            }
        })
        .collect()
}

#[cfg(test)]
mod row_description_tests {
    use super::row_description;

    #[test]
    fn a_plugin_leads_the_description_so_truncation_keeps_it() {
        assert_eq!(
            row_description("Writes notes", "From plugin tools"),
            "From plugin tools · Writes notes"
        );
        assert_eq!(
            row_description("", "From plugin tools"),
            "From plugin tools"
        );
    }
}

/// The bar that replaces the collection's toolbar while several Resources are selected.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectionBarLabels {
    /// "3 selected", or "Select resources" with none.
    pub(crate) summary: String,
    /// "Select all 11", while a shown row is not selected.
    pub(crate) select_all: Option<String>,
    /// "Turn off", or "Turn on" when every selected Skill, Agent and Command is off; counted
    /// ("Turn off 2") when the selection holds an Instruction, which it leaves as it is. `None`
    /// while no Skill, Agent or Command is selected.
    pub(crate) turn_off: Option<String>,
    /// "Delete 3 skills" (the kind's noun; "resources" when kinds mix), or "Delete" with none.
    pub(crate) delete: String,
}

/// The selection bar's labels: `selected` Resources, of which `members` (each kind, and
/// whether it is off) can be deleted, over `shown` rows.
pub(crate) fn selection_bar_labels(
    selected: usize,
    members: &[(domain::resource::ResourceKind, bool)],
    shown: usize,
    all_shown_selected: bool,
) -> SelectionBarLabels {
    let kinds = members.iter().map(|(kind, _)| *kind).collect::<Vec<_>>();
    let switchable = members
        .iter()
        .filter(|(kind, _)| *kind != domain::resource::ResourceKind::Instruction)
        .collect::<Vec<_>>();
    let turn_off = (!switchable.is_empty()).then(|| {
        let label = turn_off_label(switchable.iter().all(|(_, off)| *off));
        if switchable.len() < members.len() {
            format!("{label} {}", switchable.len())
        } else {
            label.to_owned()
        }
    });
    SelectionBarLabels {
        summary: if selected == 0 {
            "Select resources".to_owned()
        } else {
            format!("{selected} selected")
        },
        select_all: (shown > 0 && !all_shown_selected).then(|| format!("Select all {shown}")),
        turn_off,
        delete: if kinds.is_empty() {
            "Delete".to_owned()
        } else {
            crate::routes::resources::delete_sheet_presenters::delete_count_label(&kinds)
        },
    }
}

#[cfg(test)]
#[path = "library_presenters_tests.rs"]
mod tests;
