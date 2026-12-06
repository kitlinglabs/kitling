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

pub(crate) fn resource_list_label(scope: &str, count: usize) -> String {
    format!(
        "{scope}, {count} {}",
        if count == 1 { "item" } else { "items" }
    )
}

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

pub(crate) const fn resource_usage_bars(count: u64) -> usize {
    match count {
        0 => 0,
        1..=9 => 1,
        10..=49 => 2,
        _ => 3,
    }
}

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

pub(crate) fn resource_row_metadata_label(row: &ResourceListEntry) -> Option<String> {
    harness_resource_status_label(row.harness_source_status, row.harness_installation_status)
        .map(str::to_owned)
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ResourceRowLabels {
    pub name: SharedString,
    pub description: SharedString,
    pub full_description: SharedString,
    pub accessibility_id: SharedString,
    /// The row's accessible name, which also carries the badge the name otherwise overrides.
    pub accessible_label: SharedString,
    pub metadata: Option<SharedString>,
    pub usage: SharedString,
    pub installed_nowhere: bool,
    pub off: bool,
    pub edit_lead: Option<SharedString>,
}

/// The row's lead for an edit `row` took in from a harness ("Edited in Claude Code · just now");
/// `None` otherwise. `now_ms` is the clock the time reads against.
pub(crate) fn edit_lead(row: &ResourceListEntry, now_ms: i64) -> Option<SharedString> {
    row.edited_in.as_ref().map(|edited| {
        format!(
            "Edited in {} · {}",
            runtime::harness_catalog::display_name(edited.harness),
            crate::features::relative_time::ago(
                edited.at_ms,
                now_ms,
                crate::features::relative_time::AgoStyle::Words
            )
        )
        .into()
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

pub(crate) fn show_more_label(total: usize, loaded: usize) -> String {
    format!("Show {} more", total.saturating_sub(loaded))
}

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
                accessible_label.push_str(&lead.replace(" · ", ", "));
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
                Some(lead) => row_description(&full_description, lead),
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SelectionBarLabels {
    pub(crate) summary: String,
    pub(crate) select_all: Option<String>,
    pub(crate) turn_off: Option<String>,
    pub(crate) delete: String,
}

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
