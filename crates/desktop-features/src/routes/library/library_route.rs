#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResourcePageFailure {
    pub(crate) offset: usize,
}

pub(crate) const RESOURCE_PAGE_SIZE: usize = 256;
/// Extra rows the first read asks for, so a Library just over one page loads whole instead of
/// leaving a few rows behind a Show more button.
pub(crate) const RESOURCE_FIRST_PAGE_SLACK: usize = 64;
pub(crate) const RESOURCE_FIRST_PAGE_SIZE: usize = RESOURCE_PAGE_SIZE + RESOURCE_FIRST_PAGE_SLACK;
const _: () = assert!(RESOURCE_FIRST_PAGE_SIZE <= engine::queries::MAX_RESOURCE_PAGE_SIZE);
pub(crate) const DEFAULT_RESOURCE_SORT: ResourceSort = ResourceSort::Name;
pub(crate) const RESOURCE_LIST_CONTEXT: &str = "ResourceList";
pub(crate) const RESOURCE_GRID_CONTEXT: &str = "ResourceGrid";

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::debounce::Debounced;
use crate::routes::library::library_projection::{
    KindFilter, ResourceListView, project_resource_list_view,
};
use crate::routes::library::project_page_header::ProjectKinds;
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::pending_changes::PendingResources;
use desktop_app::preference_writer;
use desktop_app::preferences::LibraryLayout;
use desktop_app::workspace_selection::WorkspaceSelection;
use domain::{harness::HarnessId, library::Project};
use engine::{
    insights::{
        activity::{ActivityCoverageStatus, ActivityWindow},
        resource_ordering::ResourceSort,
    },
    queries::{ResourcePageRequest, ResourceScope},
    read_models::{LibraryStatusReadModel, ProjectSummary, ResourcePage},
};
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, Subscription, Task,
    UniformListScrollHandle,
};
use gpui_component::input::{InputEvent, InputState};

#[path = "library_route_navigation.rs"]
pub(crate) mod navigation;
#[path = "library_route_page_transitions.rs"]
mod page_transitions;
#[path = "library_route_paging.rs"]
mod paging;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryRouteEvent {
    QueryChanged,
}

impl gpui::EventEmitter<LibraryRouteEvent> for LibraryRoute {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourcePageAcceptance {
    Ignored,
    Initial,
    Continuation,
    Revalidating,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceFilter {
    pub(crate) source_id: domain::identifiers::UpstreamSourceId,
    /// The source's list name ("rust-skills", "acme/agent-skills"). Untrusted text.
    pub(crate) name: String,
}

pub(crate) struct LibraryViewState {
    pub(crate) projects: Vec<Project>,
    pub(crate) project_suggestions: Vec<runtime::project_suggestions::ProjectSuggestion>,
    pub(crate) workspace_selection: WorkspaceSelection,
    pub(crate) kind_filter: KindFilter,
    pub(crate) harness_filter: Option<HarnessId>,
    pub(crate) only_off: bool,
    pub(crate) tag_filter: Option<engine::queries::ResourceTagFilter>,
    pub(crate) source_filter: Option<SourceFilter>,
    /// Only what a harness has something else in the place of; see [`Self::lists_not_synced`].
    pub(crate) not_synced: bool,
    pub(crate) search: Entity<InputState>,
    pub(crate) activity_window: ActivityWindow,
    pub(crate) resource_sort: ResourceSort,
    /// Settings › General, Library layout.
    pub(crate) preferred_collection_view: LibraryLayout,
    pub(crate) collection_focus: FocusHandle,
    pub(crate) resource_list_scroll: UniformListScrollHandle,
    pub(crate) resource_grid_scroll: UniformListScrollHandle,
    pub(crate) library_status_read_model: Option<Arc<LibraryStatusReadModel>>,
    pub(crate) library_resource_page: Option<Arc<ResourcePage>>,
    pub(crate) activity_coverage_unavailable: bool,
}

impl LibraryViewState {
    /// Whether the page lists only what isn't synced: a filter of the Library's pages, not of a
    /// Project's.
    pub(crate) fn lists_not_synced(&self) -> bool {
        self.not_synced && self.workspace_selection.project_id().is_none()
    }
}

/// Render-time memo of the shown page and its row labels, keyed by the accepted page's identity,
/// the harness lens, and the minute that relative "Used …" recency is rendered against, so
/// unchanged frames reuse one shared page instead of re-copying rows. New pending changes drop
/// it.
struct ProjectedPageCache {
    base: Arc<ResourcePage>,
    projected: Arc<ResourcePage>,
    lens: Option<HarnessId>,
    recency_minute: i64,
    rows: Rc<crate::routes::library::library_presenters::ResourceRows>,
}

/// GPUI-owned state for the Library route.
///
/// The process supervisor subscription remains exposed through `LibrarySession` so mutation
/// workflows can coordinate with the same process-owned controller. The route owns the UI
/// projection and all GPUI tasks that keep it alive, so route teardown drops the work together
/// with the entity.
pub struct LibraryRoute {
    pub(crate) panel_sizes: Entity<gpui_component::resizable::ResizableState>,
    status: Entity<crate::shell::library_link::LibraryStatusState>,
    pending_state: Entity<crate::shell::library_link::PendingChangesState>,
    model: LibraryViewState,
    searches: navigation::PageSearches,
    navigation_scroll: HashMap<usize, navigation::ResourceScrollOffsets>,
    page_request: page_transitions::PageRequest,
    pending_changes: Arc<PendingResources>,
    projected_page: RefCell<Option<ProjectedPageCache>>,
    project_kinds: Option<ProjectKinds>,
    refresh_task: Option<Task<()>>,
    /// The home folder its rows' paths are shortened against.
    home: Option<Rc<str>>,
    query_debounce: Debounced,
    /// Projects added in the app that sync on their own once their files are adopted and clean.
    auto_trust: std::collections::BTreeMap<String, AutoTrust>,
    _input_subscriptions: Vec<Subscription>,
}

/// Where a Project added in the app stands on its way to syncing on its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutoTrust {
    /// Waiting for the source check that adopts its files.
    Waiting,
    /// Its trust summary is being read; `rerun` once a check settled during the read.
    Reading { rerun: bool },
    /// Its clean files' trust grant is submitted.
    Submitting,
}

/// What to do with a Project's trust summary once its read answers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutoTrustRead {
    Use,
    /// Drop it and read again: a check settled while it was read.
    Again,
    /// Drop it: the Project no longer waits to sync on its own.
    Ended,
}

impl Focusable for LibraryRoute {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.model().collection_focus.clone()
    }
}

impl LibraryRoute {
    /// What the open Project adds, by kind, once its page has been read.
    pub(crate) fn project_kinds(&self) -> Option<&ProjectKinds> {
        let project_id = self.model.workspace_selection.project_id()?;
        self.project_kinds
            .as_ref()
            .filter(|kinds| kinds.is_of(project_id))
    }

    pub(crate) const fn model(&self) -> &LibraryViewState {
        &self.model
    }

    /// Dedicated GPUI entity that notifies only when `library_status_read_model` changes.
    pub(crate) const fn status(&self) -> &Entity<crate::shell::library_link::LibraryStatusState> {
        &self.status
    }

    /// Dedicated GPUI entity that notifies only when `pending_changes` changes.
    pub(crate) const fn pending_state(
        &self,
    ) -> &Entity<crate::shell::library_link::PendingChangesState> {
        &self.pending_state
    }

    pub(crate) fn mutate<R>(
        route: &gpui::Entity<Self>,
        cx: &mut gpui::App,
        update: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let (result, status_update, pending_update) = route.update(cx, |route, cx| {
            let prev_status = route.model.library_status_read_model.clone();
            let prev_pending = Arc::clone(&route.pending_changes);
            let result = update(route);
            let status_changed = match (&prev_status, &route.model.library_status_read_model) {
                (Some(before), Some(after)) => !Arc::ptr_eq(before, after),
                (None, None) => false,
                _ => true,
            };
            let pending_changed = !Arc::ptr_eq(&prev_pending, &route.pending_changes);
            cx.notify();
            (
                result,
                status_changed.then(|| {
                    (
                        route.status.clone(),
                        route.model.library_status_read_model.clone(),
                    )
                }),
                pending_changed.then(|| {
                    (
                        route.pending_state.clone(),
                        Arc::clone(&route.pending_changes),
                    )
                }),
            )
        });
        if let Some((status_entity, next_status)) = status_update {
            status_entity.update(cx, |state, cx| state.set(next_status, cx));
        }
        if let Some((pending_entity, next_pending)) = pending_update {
            pending_entity.update(cx, |state, cx| state.set(next_pending, cx));
        }
        result
    }

    pub(crate) fn accept_status(&mut self, status: impl Into<Arc<LibraryStatusReadModel>>) {
        self.model.library_status_read_model = Some(status.into());
    }

    pub(crate) fn reset_subscription_state(&mut self) {
        self.model.library_status_read_model = None;
        self.model.activity_coverage_unavailable = false;
        self.reset_resource_page_state();
        self.auto_trust.clear();
    }

    pub(crate) const fn clear_activity_coverage_error(&mut self) {
        self.model.activity_coverage_unavailable = false;
    }

    pub(crate) const fn set_kind_filter(&mut self, value: KindFilter) {
        self.model.kind_filter = value;
    }

    pub(crate) const fn set_harness_filter(&mut self, value: Option<HarnessId>) {
        self.model.harness_filter = value;
    }

    pub(crate) const fn set_only_off(&mut self, value: bool) {
        self.model.only_off = value;
    }

    pub(crate) fn set_tag_filter(&mut self, filter: Option<engine::queries::ResourceTagFilter>) {
        self.model.tag_filter = filter;
    }

    pub(crate) fn set_source_filter(&mut self, filter: Option<SourceFilter>) {
        self.model.source_filter = filter;
    }

    pub(crate) const fn set_not_synced(&mut self, value: bool) {
        self.model.not_synced = value;
    }

    /// The tag the list is filtered by.
    pub(crate) fn filtered_tag(&self) -> Option<&str> {
        match &self.model.tag_filter {
            Some(engine::queries::ResourceTagFilter::Tag(tag)) => Some(tag),
            _ => None,
        }
    }

    pub(crate) const fn set_activity_window(&mut self, value: ActivityWindow) {
        self.model.activity_window = value;
    }

    pub(crate) const fn set_resource_sort(&mut self, value: ResourceSort) {
        self.model.resource_sort = value;
    }

    #[cfg(test)]
    pub(crate) const fn set_collection_view(&mut self, value: LibraryLayout) {
        self.model.preferred_collection_view = value;
    }

    pub(crate) fn page_request(&self, cx: &gpui::App) -> ResourcePageRequest {
        let query = self.model.search.read(cx).value();
        let off_filter = if self.model.only_off {
            engine::queries::ResourceOffFilter::OnlyOff
        } else {
            engine::queries::ResourceOffFilter::OnlyOn
        };
        let request = ResourcePageRequest::new(
            0,
            RESOURCE_FIRST_PAGE_SIZE,
            query,
            self.model.kind_filter.resource_kind(),
        )
        .with_activity_window(self.model.activity_window)
        .with_sort(self.model.resource_sort)
        .with_instruction_filter(
            crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER,
        )
        .with_off_filter(off_filter)
        .with_tag(self.model.tag_filter.clone())
        .with_source(
            self.model
                .source_filter
                .as_ref()
                .map(|filter| filter.source_id.clone()),
        )
        .with_not_synced(self.model.lists_not_synced());
        let request = match &self.model.workspace_selection {
            WorkspaceSelection::GlobalVault => request,
            // A Project's page lists what the repository adds, not the whole Library again.
            WorkspaceSelection::Project(project_id) => {
                request.with_scope(ResourceScope::project_only(project_id.clone()))
            }
        };
        if let Some(harness) = self.model.harness_filter {
            request.for_harness(harness)
        } else {
            request
        }
    }

    pub(crate) fn new(search: Entity<InputState>, cx: &mut Context<Self>) -> Self {
        let search_subscription = cx.subscribe(&search, |this, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                diagnostics::event(Milestone::QueryEdited);
                this.query_debounce.schedule_input(cx, |_, cx| {
                    cx.emit(LibraryRouteEvent::QueryChanged);
                });
            }
        });
        // Settings › General changes the layout while the Library is open in the background.
        let layout_subscription =
            cx.observe_global::<preference_writer::PreferenceWriter>(|this, cx| {
                let layout = preference_writer::library_layout(cx);
                if this.model.preferred_collection_view != layout {
                    this.model.preferred_collection_view = layout;
                    cx.notify();
                }
            });
        Self {
            panel_sizes: cx.new(|_| gpui_component::resizable::ResizableState::default()),
            status: cx.new(|_| crate::shell::library_link::LibraryStatusState::default()),
            pending_state: cx.new(|_| crate::shell::library_link::PendingChangesState::default()),
            searches: navigation::PageSearches::default(),
            navigation_scroll: HashMap::new(),
            model: LibraryViewState {
                projects: Vec::new(),
                project_suggestions: Vec::new(),
                workspace_selection: WorkspaceSelection::default(),
                kind_filter: KindFilter::All,
                harness_filter: None,
                only_off: false,
                tag_filter: None,
                source_filter: None,
                not_synced: false,
                search,
                activity_window: ActivityWindow::Days30,
                resource_sort: DEFAULT_RESOURCE_SORT,
                preferred_collection_view: preference_writer::library_layout(cx),
                collection_focus: cx.focus_handle().tab_stop(true),
                resource_list_scroll: UniformListScrollHandle::new(),
                resource_grid_scroll: UniformListScrollHandle::new(),
                library_status_read_model: None,
                library_resource_page: None,
                activity_coverage_unavailable: false,
            },
            page_request: page_transitions::PageRequest::None,
            pending_changes: Arc::default(),
            projected_page: RefCell::new(None),
            project_kinds: None,
            refresh_task: None,
            home: crate::routes::resources::resource_presenters::display_home(cx).map(Into::into),
            query_debounce: Debounced::default(),
            auto_trust: std::collections::BTreeMap::new(),
            _input_subscriptions: vec![search_subscription, layout_subscription],
        }
    }

    pub(crate) fn set_workspace_selection(&mut self, selection: WorkspaceSelection) -> bool {
        if self.model.workspace_selection == selection {
            return false;
        }
        self.model.workspace_selection = selection;
        true
    }

    pub(crate) fn accept_project(&mut self, project: Project) {
        if let Some(existing) = self
            .model
            .projects
            .iter_mut()
            .find(|existing| existing.id == project.id)
        {
            *existing = project;
        } else {
            self.model.projects.push(project);
        }
    }

    pub(crate) fn begin_auto_trust_project(&mut self, project_id: String) {
        self.auto_trust
            .entry(project_id)
            .or_insert(AutoTrust::Waiting);
    }

    pub(crate) fn finish_auto_trust_project(&mut self, project_id: &str) {
        self.auto_trust.remove(project_id);
    }

    pub(crate) fn clear_auto_trust_projects(&mut self) {
        self.auto_trust.clear();
    }

    pub(crate) fn is_auto_trusting_project(&self, project_id: &str) -> bool {
        self.auto_trust.contains_key(project_id)
    }

    pub(crate) fn has_auto_trusting_projects(&self) -> bool {
        !self.auto_trust.is_empty()
    }

    /// Starts a summary read for every waiting Project and returns their IDs. A Project already
    /// being read reads again once that read answers, since it answered for older files.
    pub(crate) fn start_auto_trust_reads(&mut self) -> Vec<String> {
        let mut reads = Vec::new();
        for (project_id, state) in &mut self.auto_trust {
            match state {
                AutoTrust::Waiting => {
                    *state = AutoTrust::Reading { rerun: false };
                    reads.push(project_id.clone());
                }
                AutoTrust::Reading { rerun } => *rerun = true,
                AutoTrust::Submitting => {}
            }
        }
        reads
    }

    pub(crate) fn finish_auto_trust_read(&mut self, project_id: &str) -> AutoTrustRead {
        match self.auto_trust.get_mut(project_id) {
            Some(state @ AutoTrust::Reading { rerun: true }) => {
                *state = AutoTrust::Reading { rerun: false };
                AutoTrustRead::Again
            }
            Some(AutoTrust::Reading { rerun: false }) => AutoTrustRead::Use,
            Some(AutoTrust::Waiting | AutoTrust::Submitting) | None => AutoTrustRead::Ended,
        }
    }

    /// Moves a read Project to `state` (waiting for the next check, or submitting its grant).
    pub(crate) fn set_auto_trust(&mut self, project_id: &str, state: AutoTrust) {
        if let Some(current) = self.auto_trust.get_mut(project_id) {
            *current = state;
        }
    }

    pub(crate) fn accept_project_suggestions(
        &mut self,
        suggestions: Vec<runtime::project_suggestions::ProjectSuggestion>,
    ) -> bool {
        if self.model.project_suggestions == suggestions {
            return false;
        }
        self.model.project_suggestions = suggestions;
        true
    }

    pub(crate) fn forget_project_suggestion(&mut self, path: &std::path::Path) {
        self.model
            .project_suggestions
            .retain(|suggestion| suggestion.path != path);
    }

    pub(crate) fn accept_project_catalog(&mut self, projects: &[ProjectSummary]) -> bool {
        let projects = projects
            .iter()
            .map(|project| Project {
                id: project.id.clone(),
                name: project.name.clone(),
                path: project.path.clone(),
                resource_ids: Vec::new(),
            })
            .collect::<Vec<_>>();
        if self.model.projects == projects {
            return false;
        }
        self.model.projects = projects;
        self.model.workspace_selection = self
            .model
            .workspace_selection
            .clone()
            .normalized_for_projects(&self.model.projects);
        true
    }

    pub(crate) fn accept_pending_changes(&mut self, pending: Arc<PendingResources>) -> bool {
        if Arc::ptr_eq(&pending, &self.pending_changes) {
            return false;
        }
        self.release_projected_page();
        self.pending_changes = pending;
        true
    }

    pub(crate) const fn pending_changes(&self) -> &Arc<PendingResources> {
        &self.pending_changes
    }

    pub(crate) fn resource_mutation_pending(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> bool {
        self.pending_changes.is_busy(resource_id)
    }

    pub(crate) fn resource_changes_writing(&self) -> bool {
        self.pending_changes.any_writing()
    }

    pub(crate) fn reset_for_library_switch(&mut self) {
        self.navigation_scroll.clear();
        self.model.projects.clear();
        self.model.workspace_selection = self
            .model
            .workspace_selection
            .clone()
            .normalized_for_projects(&self.model.projects);
        self.model.library_status_read_model = None;
        self.reset_resource_page_state();
        self.release_projected_page();
        self.pending_changes = Arc::default();
        self.model.activity_coverage_unavailable = false;
        self.clear_tasks();
    }

    pub(crate) fn mark_activity_coverage_unavailable(&mut self) -> bool {
        if self.model.activity_coverage_unavailable {
            return false;
        }
        self.model.activity_coverage_unavailable = true;
        self.release_projected_page();
        self.mark_page_coverage_unavailable();
        true
    }

    fn mark_page_coverage_unavailable(&mut self) {
        if let Some(page) = self.model.library_resource_page.as_mut() {
            for entry in &mut Arc::make_mut(page).entries {
                entry.insights.coverage.status = ActivityCoverageStatus::Unavailable;
            }
        }
    }

    pub(crate) fn set_refresh_task(&mut self, task: Task<()>) {
        self.refresh_task = Some(task);
    }

    pub(crate) fn clear_refresh_task(&mut self) {
        self.refresh_task = None;
    }

    pub(crate) fn clear_tasks(&mut self) {
        self.clear_refresh_task();
        self.query_debounce.cancel();
    }
}

pub(crate) fn project_library_route_resources(route: &LibraryRoute, cx: &App) -> ResourceListView {
    project_resource_list_view(
        route.projected_resource_rows(cx),
        route.resource_page_pending(),
        route.resource_page_matches_current_request(),
    )
}

#[cfg(test)]
#[path = "library_route_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "library_route_projection_tests.rs"]
mod route_projection_tests;

#[cfg(test)]
#[path = "library_route_toolbar_tests.rs"]
mod toolbar_tests;
