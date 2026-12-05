#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ResourcePageFailure {
    pub(crate) offset: usize,
}

pub(crate) const RESOURCE_PAGE_SIZE: usize = 256;
/// Extra rows the first read asks for, so a Library just over one page loads whole instead of
/// leaving a few rows behind a Show more button.
pub(crate) const RESOURCE_FIRST_PAGE_SLACK: usize = 64;
/// The first read's size; within the engine's 512-row page limit.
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
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::pending_changes::PendingResources;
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

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LibraryCollectionView {
    #[default]
    List,
    /// One-line rows for scanning a large Library.
    CompactList,
    Grid,
}

impl LibraryCollectionView {
    /// Whether this view renders the virtualized list (either density) rather than the grid.
    pub(crate) const fn is_list(self) -> bool {
        matches!(self, Self::List | Self::CompactList)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourcePageAcceptance {
    Ignored,
    Initial,
    Continuation,
    Revalidating,
}

/// The Source filter: one source's members, named by the source's list name for its chip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SourceFilter {
    pub(crate) source_id: domain::identifiers::UpstreamSourceId,
    /// The source's list name ("rust-skills", "acme/agent-skills"). Untrusted text.
    pub(crate) name: String,
}

pub(crate) struct LibraryViewState {
    pub(crate) projects: Vec<Project>,
    /// Repositories agents ran in recently that are not Projects yet, newest first, for the
    /// sidebar to offer.
    pub(crate) project_suggestions: Vec<runtime::project_suggestions::ProjectSuggestion>,
    pub(crate) workspace_selection: WorkspaceSelection,
    pub(crate) kind_filter: KindFilter,
    pub(crate) kind_operator: engine::queries::ResourceFilterOperator,
    pub(crate) harness_filter: Option<HarnessId>,
    pub(crate) harness_operator: engine::queries::ResourceFilterOperator,
    /// Only Resources that are off (Filters › Off).
    pub(crate) only_off: bool,
    /// Only one tag's Resources, or the untagged ones (Filters › Tag, or a tag's page).
    pub(crate) tag_filter: Option<engine::queries::ResourceTagFilter>,
    /// The Library shows a tag's page: the tag filter is the page's, headed by the tag, not a
    /// chip.
    pub(crate) tag_page: bool,
    /// Only one source's members (a source's count in Settings › Sources, or a Resource's
    /// Source line).
    pub(crate) source_filter: Option<SourceFilter>,
    pub(crate) search: Entity<InputState>,
    pub(crate) activity_window: ActivityWindow,
    pub(crate) resource_sort: ResourceSort,
    pub(crate) preferred_collection_view: LibraryCollectionView,
    pub(crate) collection_focus: FocusHandle,
    pub(crate) resource_list_scroll: UniformListScrollHandle,
    pub(crate) resource_grid_scroll: UniformListScrollHandle,
    pub(crate) library_status_read_model: Option<Arc<LibraryStatusReadModel>>,
    pub(crate) library_resource_page: Option<Arc<ResourcePage>>,
    pub(crate) activity_coverage_unavailable: bool,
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
    rows: Rc<[crate::routes::library::library_presenters::ResourceRowLabels]>,
}

/// GPUI-owned state for the Library route.
///
/// The process supervisor subscription remains exposed through `LibrarySession` so mutation
/// workflows can coordinate with the same process-owned controller. The route owns the UI
/// projection and all GPUI tasks that keep it alive, so route teardown drops the work together
/// with the entity.
pub struct LibraryRoute {
    pub(crate) panel_sizes: Entity<gpui_component::resizable::ResizableState>,
    model: LibraryViewState,
    navigation_scroll: HashMap<usize, navigation::ResourceScrollOffsets>,
    /// The current Resource page request and where it stands.
    page_request: page_transitions::PageRequest,
    /// The changes to Resources in flight, as the Library's supervisor last told the window:
    /// every view overlays them on what it shows (`pending_projection`), and a busy Resource's
    /// actions wait.
    pending_changes: Arc<PendingResources>,
    projected_page: RefCell<Option<ProjectedPageCache>>,
    refresh_task: Option<Task<()>>,
    query_debounce: Debounced,
    /// The GPUI task draining the process-owned Library subscription mailbox.
    subscription_task: Option<Task<()>>,
    registration_task: Option<Task<()>>,
    _input_subscriptions: Vec<Subscription>,
}

/// The Resource collection's focus: the list or grid tracks it, and keyboard navigation starts
/// there.
impl Focusable for LibraryRoute {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.model().collection_focus.clone()
    }
}

impl LibraryRoute {
    pub(crate) const fn model(&self) -> &LibraryViewState {
        &self.model
    }

    /// Applies `update` to `route` and notifies its observers: the one way controllers change
    /// the Library route's model. A caller with nothing to change does not call it.
    pub(crate) fn mutate<R>(
        route: &gpui::Entity<Self>,
        cx: &mut gpui::App,
        update: impl FnOnce(&mut Self) -> R,
    ) -> R {
        route.update(cx, |route, cx| {
            let result = update(route);
            cx.notify();
            result
        })
    }

    /// Shows `status`; a shared read model from a status delivery is kept without a copy.
    pub(crate) fn accept_status(&mut self, status: impl Into<Arc<LibraryStatusReadModel>>) {
        self.model.library_status_read_model = Some(status.into());
    }

    pub(crate) fn reset_subscription_state(&mut self) {
        self.model.library_status_read_model = None;
        self.model.activity_coverage_unavailable = false;
        self.reset_resource_page_state();
    }

    pub(crate) const fn clear_activity_coverage_error(&mut self) {
        self.model.activity_coverage_unavailable = false;
    }

    pub(crate) fn set_kind_filter(&mut self, value: KindFilter) {
        self.model.kind_filter = value;
        if value == KindFilter::All {
            self.model.kind_operator = engine::queries::ResourceFilterOperator::Is;
        }
    }

    pub(crate) const fn set_harness_filter(&mut self, value: Option<HarnessId>) {
        self.model.harness_filter = value;
        if value.is_none() {
            self.model.harness_operator = engine::queries::ResourceFilterOperator::Is;
        }
    }

    pub(crate) const fn set_kind_operator(
        &mut self,
        value: engine::queries::ResourceFilterOperator,
    ) {
        self.model.kind_operator = value;
    }

    pub(crate) const fn set_harness_operator(
        &mut self,
        value: engine::queries::ResourceFilterOperator,
    ) {
        self.model.harness_operator = value;
    }

    pub(crate) const fn set_only_off(&mut self, value: bool) {
        self.model.only_off = value;
    }

    /// Filters by `filter` (Filters › Tag), leaving a tag's page, or shows `filter`'s tag as a
    /// page when `page`.
    pub(crate) fn set_tag_filter(
        &mut self,
        filter: Option<engine::queries::ResourceTagFilter>,
        page: bool,
    ) {
        self.model.tag_page = page && filter.is_some();
        self.model.tag_filter = filter;
    }

    /// Lists only `filter`'s members, or every Resource again.
    pub(crate) fn set_source_filter(&mut self, filter: Option<SourceFilter>) {
        self.model.source_filter = filter;
    }

    /// The tag whose page the Library shows, if any.
    pub(crate) fn tag_page(&self) -> Option<&str> {
        match (&self.model.tag_filter, self.model.tag_page) {
            (Some(engine::queries::ResourceTagFilter::Tag(tag)), true) => Some(tag),
            _ => None,
        }
    }

    pub(crate) const fn set_activity_window(&mut self, value: ActivityWindow) {
        self.model.activity_window = value;
    }

    pub(crate) const fn set_resource_sort(&mut self, value: ResourceSort) {
        self.model.resource_sort = value;
    }

    pub(crate) const fn set_collection_view(&mut self, value: LibraryCollectionView) {
        self.model.preferred_collection_view = value;
    }

    pub(crate) fn page_request(&self, cx: &gpui::App) -> ResourcePageRequest {
        let request = ResourcePageRequest::new(
            0,
            RESOURCE_FIRST_PAGE_SIZE,
            self.model.search.read(cx).value(),
            self.model.kind_filter.resource_kind(),
        )
        .with_activity_window(self.model.activity_window)
        .with_kind_operator(self.model.kind_operator)
        .with_harness_operator(self.model.harness_operator)
        .with_sort(self.model.resource_sort)
        .with_instruction_filter(
            crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER,
        )
        .with_only_off(self.model.only_off)
        .with_tag(self.model.tag_filter.clone())
        .with_source(
            self.model
                .source_filter
                .as_ref()
                .map(|filter| filter.source_id.clone()),
        );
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
        Self {
            panel_sizes: cx.new(|_| gpui_component::resizable::ResizableState::default()),
            navigation_scroll: HashMap::new(),
            model: LibraryViewState {
                projects: Vec::new(),
                project_suggestions: Vec::new(),
                workspace_selection: WorkspaceSelection::default(),
                kind_filter: KindFilter::All,
                kind_operator: engine::queries::ResourceFilterOperator::Is,
                harness_filter: None,
                harness_operator: engine::queries::ResourceFilterOperator::Is,
                only_off: false,
                tag_filter: None,
                tag_page: false,
                source_filter: None,
                search,
                activity_window: ActivityWindow::Days30,
                resource_sort: DEFAULT_RESOURCE_SORT,
                preferred_collection_view: LibraryCollectionView::default(),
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
            refresh_task: None,
            query_debounce: Debounced::default(),
            subscription_task: None,
            registration_task: None,
            _input_subscriptions: vec![search_subscription],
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

    /// Shows `suggestions` in place of the ones shown; returns whether they changed.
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

    /// Stops showing the suggestion of `path`, as one added or dismissed is gone at once.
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

    /// Takes in the changes to Resources in flight; returns whether they changed.
    pub(crate) fn accept_pending_changes(&mut self, pending: Arc<PendingResources>) -> bool {
        if Arc::ptr_eq(&pending, &self.pending_changes) {
            return false;
        }
        self.release_projected_page();
        self.pending_changes = pending;
        true
    }

    /// The changes to Resources in flight, as every view overlays them.
    pub(crate) const fn pending_changes(&self) -> &Arc<PendingResources> {
        &self.pending_changes
    }

    /// Whether `resource_id` has a change in flight: its actions wait for it.
    pub(crate) fn resource_mutation_pending(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> bool {
        self.pending_changes.is_busy(resource_id)
    }

    /// Whether a change to Resources is still being written: a refresh waits for it.
    pub(crate) fn resource_changes_writing(&self) -> bool {
        self.pending_changes.any_writing()
    }

    /// The Library's tags as the sidebar and a Tag page show them, with the changes in flight.
    pub(crate) fn shown_tags(&self) -> std::borrow::Cow<'_, [engine::read_models::TagSummary]> {
        let Some(status) = self.model.library_status_read_model.as_deref() else {
            return std::borrow::Cow::Borrowed(&[]);
        };
        crate::routes::library::pending_projection::project_tags(
            &status.tags,
            self.model.library_resource_page.as_deref(),
            &self.pending_changes,
        )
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

    /// Marks every row of the accepted page as lacking activity coverage, copying the page only
    /// while another holder shares it.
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

    pub(crate) fn set_subscription_task(&mut self, task: Task<()>) {
        self.subscription_task = None;
        self.subscription_task = Some(task);
    }

    /// Holds a pending Library registration. It is not dropped when it installs the
    /// subscription task (it is still running then); a completed task is inert.
    pub(crate) fn set_registration_task(&mut self, task: Task<()>) {
        self.subscription_task = None;
        self.registration_task = Some(task);
    }

    pub(crate) fn clear_subscription_tasks(&mut self) {
        self.registration_task = None;
        self.subscription_task = None;
    }

    pub(crate) fn clear_tasks(&mut self) {
        self.clear_refresh_task();
        self.query_debounce.cancel();
        self.clear_subscription_tasks();
    }
}

/// The Library route's Resource list as the collection and the route layout show it.
pub(crate) fn project_library_route_resources(route: &LibraryRoute) -> ResourceListView {
    project_resource_list_view(
        route.projected_resource_rows(),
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
