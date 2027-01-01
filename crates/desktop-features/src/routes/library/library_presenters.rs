use crate::features::relative_time::{AgoStyle, ago};
use crate::features::resource_components::kind_label;
use crate::routes::library::library_projection::KindFilter;
use crate::routes::resources::resource_presenters::{
    NOT_INSTALLED_ANYWHERE_PHRASE, OFF, harness_resource_status_label,
    resource_description_summary, turn_off_label,
};
use desktop_app::preferences::LibraryLayout;
use desktop_app::setup_stage::SetupStage;
use domain::harness::HarnessId;
use domain::resource::ResourceKind;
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
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceListPresentation {
    Compact,
    FullCanvas,
    MasterDetail,
}

impl ResourceListPresentation {
    pub(crate) const fn collection_view(self, preferred: LibraryLayout) -> LibraryLayout {
        // Beside the details there is no room for cards; the collection alone (a full canvas, or
        // a narrow window's one pane) shows any layout.
        match (self, preferred) {
            (Self::MasterDetail, LibraryLayout::Grid) => LibraryLayout::List,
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

pub(crate) const fn resource_grid_row_count(item_count: usize, columns: usize) -> usize {
    item_count.div_ceil(columns)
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
        ResourceSort::LoadsDescending => "Most used",
        ResourceSort::CurrentFootprintDescending => "Largest footprint",
    }
}

pub(crate) const fn resource_sort_uses_activity(sort: ResourceSort) -> bool {
    matches!(
        sort,
        ResourceSort::LastObservedNewest | ResourceSort::LoadsDescending
    )
}

pub(crate) fn resource_list_insight_label(
    insights: &ResourceInsightSummary,
    now_ms: i64,
) -> String {
    resource_list_insight_parts(insights, now_ms).join(", ")
}

pub(crate) fn resource_list_insight_parts(
    insights: &ResourceInsightSummary,
    now_ms: i64,
) -> Vec<String> {
    let mut parts: Vec<String> = resource_recency_part(insights, now_ms)
        .into_iter()
        .collect();
    if insights.last_observed_at_ms.is_some() && insights.load_count > 0 {
        parts.push(crate::presenters::counted(
            insights.load_count,
            "use",
            "uses",
        ));
    }
    parts
}

fn resource_recency_part(insights: &ResourceInsightSummary, now_ms: i64) -> Option<String> {
    insights.last_observed_at_ms.map_or_else(
        || {
            (insights.coverage.status
                == engine::insights::activity::ActivityCoverageStatus::Complete)
                .then(|| "No observed uses".to_owned())
        },
        |used_at_ms| Some(format!("Used {}", ago(used_at_ms, now_ms, AgoStyle::Short))),
    )
}

pub(crate) fn resource_count_label(count: usize) -> String {
    crate::presenters::counted(count, "resource", "resources")
}

/// What the page lists, one and several: "skill" and "skills" on Skills, "resource" and
/// "resources" on a page of several kinds.
pub(crate) const fn kind_nouns(kind: KindFilter) -> (&'static str, &'static str) {
    match kind {
        KindFilter::Skill => ("skill", "skills"),
        KindFilter::Agent => ("agent", "agents"),
        KindFilter::Command => ("command", "commands"),
        KindFilter::Instruction => ("instruction", "instructions"),
        KindFilter::All => ("resource", "resources"),
    }
}

/// A count in the page's own noun: "128 skills" on Skills.
pub(crate) fn kind_count_label(kind: KindFilter, count: usize) -> String {
    let (one, many) = kind_nouns(kind);
    crate::presenters::counted(count, one, many)
}

pub(crate) fn resource_list_label(scope: &str, count: usize) -> String {
    format!(
        "{scope}, {}",
        crate::presenters::counted(count, "item", "items")
    )
}

pub(crate) fn resource_row_accessible_label(
    harness: Option<HarnessId>,
    row: &ResourceListEntry,
    kind: &str,
    now_ms: i64,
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
    let insight_label = resource_list_insight_label(&row.insights, now_ms);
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

pub(crate) fn rows_show_kind_icon(
    filter: crate::routes::library::library_projection::KindFilter,
) -> bool {
    filter == crate::routes::library::library_projection::KindFilter::All
}

pub(crate) fn resource_usage_label(insights: &ResourceInsightSummary, now_ms: i64) -> String {
    let count = insights.load_count;
    let usage = if count == 0 {
        "No recorded uses".to_owned()
    } else {
        format!(
            "{count} recorded {}",
            if count == 1 { "use" } else { "uses" }
        )
    };
    let usage = format!("{usage} ({})", activity_window_label(insights.window));
    // Only an observed use adds recency; "No observed uses" would repeat "No recorded uses".
    match insights
        .last_observed_at_ms
        .and_then(|_| resource_recency_part(insights, now_ms))
    {
        Some(recency) => format!("{recency}, {usage}"),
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
    /// What needs the person ("Cursor has something else with this name"): the warning icon's
    /// tooltip, or the line itself where the page lists only what needs a decision.
    pub problem: Option<SharedString>,
    /// The name harnesses use, where it is not the title.
    pub full_name: Option<SharedString>,
    /// Whether the search matched `full_name` and nothing else the row shows.
    pub found_by_full_name: bool,
}

/// What the Filter menu calls the rows [`name_taken_problem`] says something about.
pub(crate) const NEEDS_DECISION: &str = "Needs a decision";

/// "4 skills need a decision", above the list.
pub(crate) fn decisions_line(kind: KindFilter, count: usize) -> String {
    let need = if count == 1 { "needs" } else { "need" };
    format!("{} {need} a decision", kind_count_label(kind, count))
}

/// "Cursor has something else with this name", for harnesses the row waits in; the thing itself
/// once the page read it.
fn name_taken_problem(row: &ResourceListEntry) -> Option<SharedString> {
    if row.off || row.name_taken_in.is_empty() {
        return None;
    }
    let (harnesses, has) = harnesses_have(&row.name_taken_in);
    Some(
        match row.name_clashes.as_slice() {
            [] => format!("{harnesses} {has} something else with this name"),
            [clash] => clash_reason(clash),
            clashes => format!("{} different things have this name", clashes.len()),
        }
        .into(),
    )
}

fn harnesses_have(harnesses: &[HarnessId]) -> (String, &'static str) {
    let names = harnesses
        .iter()
        .map(|harness| runtime::harness_catalog::display_name(*harness))
        .collect::<Vec<_>>();
    (
        crate::routes::resources::resource_presenters::some_harnesses(&names),
        if names.len() == 1 { "has" } else { "have" },
    )
}

fn clash_reason(clash: &engine::read_models::NameClash) -> String {
    use engine::read_models::TakenCopyReason;
    let (harnesses, has) = harnesses_have(&clash.harnesses);
    match &clash.copy.reason {
        TakenCopyReason::NameTaken { .. } => format!("{harnesses} {has} a different version"),
        TakenCopyReason::NameInUse(other) => {
            let name = domain::trust::visible_text(&other.name);
            if other.is_duplicate {
                format!(
                    "{harnesses} {has} the same {} as “{name}”",
                    kind_label(other.kind).to_lowercase()
                )
            } else {
                format!(
                    "{harnesses} {has} the {} “{name}” in its place",
                    kind_label(other.kind).to_lowercase()
                )
            }
        }
        _ => format!("{harnesses} {has} something else with this name"),
    }
}

/// A way on for a row that needs a decision, in the order its buttons show.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RowFix {
    /// The harnesses' version becomes the Library's, or the Library's replaces theirs: the other
    /// one stays in Version history.
    Use {
        label: &'static str,
        mutation: Box<engine::mutations::LibraryMutation>,
    },
    DeleteDuplicate {
        resource_id: domain::identifiers::ResourceId,
        name: String,
        kind: ResourceKind,
    },
    /// The details, which say more and offer every choice.
    Review,
}

impl RowFix {
    pub(crate) const fn label(&self) -> &'static str {
        match self {
            Self::Use { label, .. } => label,
            Self::DeleteDuplicate { .. } => "Delete duplicate",
            Self::Review => "Review",
        }
    }
}

pub(crate) const USE_THEIRS: &str = "Use theirs";
pub(crate) const USE_MINE: &str = "Use mine";

/// What `row`'s buttons offer where the page lists only what needs a decision. More than one
/// thing in the way, or one no single button settles, is decided in the details.
pub(crate) fn row_fixes(row: &ResourceListEntry) -> Vec<RowFix> {
    use engine::{mutations::LibraryMutation, read_models::TakenCopyReason};
    let ([clash], Some(head)) = (row.name_clashes.as_slice(), &row.head) else {
        return vec![RowFix::Review];
    };
    match &clash.copy.reason {
        TakenCopyReason::NameTaken { .. } => {
            let theirs = clash
                .copy
                .version
                .as_ref()
                .filter(|version| version.can_use)
                .zip(clash.copy.target_ids.first())
                .map(|(version, target_id)| RowFix::Use {
                    label: USE_THEIRS,
                    mutation: Box::new(LibraryMutation::UseHarnessCopy {
                        resource_id: row.id.clone(),
                        target_id: target_id.clone(),
                        digest: version.digest.clone(),
                        expected_head_revision_id: head.revision_id.clone(),
                    }),
                });
            theirs
                .into_iter()
                .chain([RowFix::Use {
                    label: USE_MINE,
                    mutation: Box::new(LibraryMutation::SyncCopies {
                        resource_id: row.id.clone(),
                        target_ids: clash.copy.target_ids.clone(),
                    }),
                }])
                .collect()
        }
        TakenCopyReason::NameInUse(other) if other.is_duplicate => {
            vec![RowFix::DeleteDuplicate {
                resource_id: other.resource_id.clone(),
                name: other.name.clone(),
                kind: other.kind,
            }]
        }
        _ => vec![RowFix::Review],
    }
}

fn found_by_full_name(row: &ResourceListEntry, full_name: &str, query: &str) -> bool {
    let Some(searched) = engine::plugin_name::searched_name(query) else {
        return false;
    };
    let shown = |text: &str| text.to_lowercase().contains(&searched);
    shown(full_name)
        && !shown(&row.name)
        && !shown(&row.description)
        && !row.plugin.as_deref().is_some_and(shown)
        && !row.tags.iter().any(|tag| shown(tag))
}

/// The row's lead for an edit `row` took in from a harness ("Edited in Claude Code just now");
/// `None` otherwise. `now_ms` is the clock the time reads against.
pub(crate) fn edit_lead(row: &ResourceListEntry, now_ms: i64) -> Option<SharedString> {
    row.edited_in.as_ref().map(|edited| {
        format!(
            "Edited in {} {}",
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
        format!("{plugin}. {description}")
    }
}

pub(crate) fn show_more_label(total: usize, loaded: usize) -> String {
    format!("Show {} more", total.saturating_sub(loaded))
}

/// Where a row sharing its name came from: its folder, or for one with no folder of its own (made
/// in Kitling, or from a source), the identifier harnesses call it by, which no two share.
fn resource_row_origin(row: &ResourceListEntry, home: Option<&str>) -> String {
    row.origin_summary.as_deref().map_or_else(
        || format!("Identifier {}", row.slug),
        |folder| {
            format!(
                "From {}",
                crate::routes::resources::resource_presenters::home_shortened(folder, home)
            )
        },
    )
}

/// A page's row labels, each made the first time its row draws: a page of hundreds of rows
/// labels only the few a window shows.
#[derive(Default)]
pub struct ResourceRows {
    page: Option<Arc<ResourcePage>>,
    lens: Option<HarnessId>,
    now_ms: i64,
    /// Names (lowercased) more than one row of the same plugin, or of none, carries; those rows
    /// also say where they came from. The plugin a row shows tells the others apart.
    shared_names: std::collections::HashSet<(String, Option<String>)>,
    /// The home folder their paths are shortened against.
    home: Option<Rc<str>>,
    labels: Box<[std::cell::OnceCell<ResourceRowLabels>]>,
}

impl std::fmt::Debug for ResourceRows {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ResourceRows")
            .field("len", &self.labels.len())
            .field("lens", &self.lens)
            .finish_non_exhaustive()
    }
}

/// Two label sets are equal when they label the same rows the same way: the same page, lens,
/// and minute (row times read in minutes at the finest).
impl PartialEq for ResourceRows {
    fn eq(&self, other: &Self) -> bool {
        self.lens == other.lens
            && self.now_ms / 60_000 == other.now_ms / 60_000
            && match (&self.page, &other.page) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right) || left == right,
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for ResourceRows {}

impl ResourceRows {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.labels.len()
    }

    /// The labels of the row at `index`, made now if it has not drawn before.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&ResourceRowLabels> {
        let page = self.page.as_ref()?;
        let row = page.entries.get(index)?;
        Some(self.labels.get(index)?.get_or_init(|| {
            let origin = self
                .shared_names
                .contains(&shared_name(row))
                .then(|| resource_row_origin(row, self.home.as_deref()));
            row_labels(row, page, self.lens, self.now_ms, origin.as_deref())
        }))
    }
}

fn shared_name(row: &ResourceListEntry) -> (String, Option<String>) {
    (row.name.to_lowercase(), row.plugin.clone())
}

pub(crate) fn resource_row_labels(
    page: &Arc<ResourcePage>,
    lens: Option<HarnessId>,
    now_ms: i64,
    home: Option<Rc<str>>,
) -> Rc<ResourceRows> {
    let mut name_counts = std::collections::HashMap::<_, usize>::new();
    for row in &page.entries {
        *name_counts.entry(shared_name(row)).or_default() += 1;
    }
    let shared_names = name_counts
        .into_iter()
        .filter_map(|(name, count)| (count > 1).then_some(name))
        .collect();
    Rc::new(ResourceRows {
        page: Some(Arc::clone(page)),
        lens,
        now_ms,
        shared_names,
        home,
        labels: page
            .entries
            .iter()
            .map(|_| std::cell::OnceCell::new())
            .collect(),
    })
}

fn row_labels(
    row: &ResourceListEntry,
    page: &ResourcePage,
    lens: Option<HarnessId>,
    now_ms: i64,
    origin: Option<&str>,
) -> ResourceRowLabels {
    // An Off row is in no harness on purpose, and says Off instead.
    let installed_nowhere = !row.off && resource_row_not_installed_anywhere(row, &page.scope);
    let mut accessible_label =
        resource_row_accessible_label(lens, row, kind_label(row.kind), now_ms);
    if let Some(origin) = origin {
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
        accessible_label.push_str(lead);
    }
    let problem = name_taken_problem(row);
    if let Some(problem) = &problem {
        accessible_label.push_str(", ");
        accessible_label.push_str(problem);
    }
    // On a Project's page every item is delivered by its slug.
    let plugin = row
        .plugin
        .as_deref()
        .filter(|_| page.scope.project_id().is_none());
    let full_name = crate::routes::resources::run_with::row_delivered_name(
        row.kind,
        row.slug.as_str(),
        plugin,
        &row.loaded_paths,
    )
    .filter(|name| *name != row.name);
    let summary = resource_description_summary(&row.description);
    let (description, full_description) = match origin {
        Some(origin) => (
            row_description(&summary, origin),
            row_description(&row.description, origin),
        ),
        None => (summary, row.description.clone()),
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
        usage: SharedString::from(resource_usage_label(&row.insights, now_ms)),
        installed_nowhere,
        off: row.off,
        edit_lead,
        problem,
        found_by_full_name: full_name
            .as_deref()
            .is_some_and(|name| found_by_full_name(row, name, &page.query)),
        full_name: full_name.map(SharedString::from),
    }
}

#[cfg(test)]
mod row_description_tests {
    use super::row_description;

    #[test]
    fn a_plugin_leads_the_description_so_truncation_keeps_it() {
        assert_eq!(
            row_description("Writes notes", "From plugin tools"),
            "From plugin tools. Writes notes"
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

/// What an empty Library page says about Setup, when the page is empty because of where Setup
/// is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupEmptyState {
    /// Setup is not confirmed, so nothing came in from the harnesses: Finish setup leads, with
    /// New `new_kind` beside it on a kind's page.
    FinishSetup { new_kind: Option<ResourceKind> },
    /// No harness is chosen: the kind's page says its items stay in the Library, with New
    /// `kind`.
    LibraryOnly { kind: ResourceKind },
}

impl SetupEmptyState {
    pub(crate) fn title(self) -> String {
        match self {
            Self::FinishSetup { .. } => crate::presenters::CHOOSE_YOUR_HARNESSES.to_owned(),
            Self::LibraryOnly { kind } => format!("No {}s yet", kind_label(kind).to_lowercase()),
        }
    }

    pub(crate) fn description(self) -> String {
        match self {
            Self::FinishSetup { .. } => crate::presenters::CHOOSE_YOUR_HARNESSES_DETAIL.to_owned(),
            Self::LibraryOnly { kind } => library_only_detail(kind),
        }
    }
}

/// "Skills you create or install stay in your Library until you choose an AI harness."
pub(crate) fn library_only_detail(kind: ResourceKind) -> String {
    format!(
        "{}s you create or install stay in your Library until you choose an AI harness.",
        kind_label(kind)
    )
}

/// "New skill".
pub(crate) fn new_kind_label(kind: ResourceKind) -> String {
    format!("New {}", kind_label(kind).to_lowercase())
}

/// What an empty page shows for `stage`, or `None` when it shows its usual empty state.
///
/// Only a page filled from the harnesses' folders (a skill, agent or command page, or a
/// Project's) is empty because Setup is not confirmed; only a kind's page says it stays in the
/// Library while no harness is chosen. A page with anything on it says nothing about Setup.
pub(crate) fn setup_empty_state(
    stage: SetupStage,
    page_kind: Option<ResourceKind>,
    page_is_empty: bool,
    on_project_page: bool,
) -> Option<SetupEmptyState> {
    if !page_is_empty {
        return None;
    }
    if on_project_page {
        return (stage == SetupStage::NotSetUp)
            .then_some(SetupEmptyState::FinishSetup { new_kind: None });
    }
    let kind = page_kind.filter(|kind| {
        matches!(
            kind,
            ResourceKind::Skill | ResourceKind::Agent | ResourceKind::Command
        )
    })?;
    match stage {
        SetupStage::NotSetUp => Some(SetupEmptyState::FinishSetup {
            new_kind: Some(kind),
        }),
        SetupStage::LibraryOnly => Some(SetupEmptyState::LibraryOnly { kind }),
        SetupStage::Delivering => None,
    }
}

#[cfg(test)]
#[path = "library_presenters_tests.rs"]
mod tests;
