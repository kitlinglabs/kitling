//! What the Library route contributes to back and forward navigation: its filters and query, and
//! the list and grid scroll positions of each history entry.

use super::{DEFAULT_RESOURCE_SORT, LibraryRoute};
use crate::routes::library::library_projection::KindFilter;
use desktop_app::workspace_selection::WorkspaceSelection;
use domain::harness::HarnessId;
use engine::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use gpui::{Context, Pixels, Point};

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ResourceScrollOffsets {
    pub(crate) list: Point<Pixels>,
    pub(crate) grid: Point<Pixels>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryNavigationState {
    pub(crate) query: String,
    pub(crate) kind: KindFilter,
    pub(crate) harness: Option<HarnessId>,
    pub(crate) only_off: bool,
    pub(crate) tag: Option<engine::queries::ResourceTagFilter>,
    pub(crate) source: Option<crate::routes::library::library_route::SourceFilter>,
    pub(crate) not_synced: bool,
    pub(crate) activity: ActivityWindow,
    pub(crate) sort: ResourceSort,
    pub(crate) workspace: WorkspaceSelection,
}

impl LibraryNavigationState {
    pub(crate) const fn initial() -> Self {
        Self {
            query: String::new(),
            kind: KindFilter::All,
            harness: None,
            only_off: false,
            tag: None,
            source: None,
            not_synced: false,
            activity: ActivityWindow::Days30,
            sort: DEFAULT_RESOURCE_SORT,
            workspace: WorkspaceSelection::GlobalVault,
        }
    }
}

/// A page with a search text of its own.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SearchPage {
    Kind(KindFilter),
    /// Every tab of the Project's page shares one.
    Project(String),
}

impl SearchPage {
    fn shown(model: &super::LibraryViewState) -> Self {
        model.workspace_selection.project_id().map_or_else(
            || Self::Kind(model.kind_filter),
            |project_id| Self::Project(project_id.to_owned()),
        )
    }
}

/// What each page is searched for while another shows.
#[derive(Debug, Default)]
pub(super) struct PageSearches {
    /// The page the search field belongs to; the one shown until another took it.
    of: Option<SearchPage>,
    kept: Vec<(SearchPage, String)>,
}

impl LibraryRoute {
    /// Puts `page`'s own search text in the field, keeping the one there for its page. Before the
    /// page is asked for, so it is asked for with its own text.
    pub(crate) fn show_search_of(
        &mut self,
        page: SearchPage,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.searches.of.as_ref() == Some(&page) {
            return;
        }
        let left = self.keep_search(cx);
        if left != page {
            let query = self
                .searches
                .kept
                .iter()
                .find(|(kept, _)| *kept == page)
                .map_or_default(|(_, query)| query.clone());
            self.model
                .search
                .update(cx, |search, cx| search.set_value(query, window, cx));
        }
        self.searches.of = Some(page);
    }

    /// Keeps the field's text for the page it belongs to, which this names.
    fn keep_search(&mut self, cx: &gpui::App) -> SearchPage {
        let page = self
            .searches
            .of
            .clone()
            .unwrap_or_else(|| SearchPage::shown(&self.model));
        let query = self.model.search.read(cx).value().to_string();
        self.searches.kept.retain(|(kept, _)| *kept != page);
        if !query.is_empty() {
            self.searches.kept.push((page.clone(), query));
        }
        page
    }

    pub(crate) fn navigation_state(&self, cx: &gpui::App) -> LibraryNavigationState {
        LibraryNavigationState {
            query: self.model.search.read(cx).value().to_string(),
            kind: self.model.kind_filter,
            harness: self.model.harness_filter,
            only_off: self.model.only_off,
            tag: self.model.tag_filter.clone(),
            source: self.model.source_filter.clone(),
            not_synced: self.model.not_synced,
            activity: self.model.activity_window,
            sort: self.model.resource_sort,
            workspace: self.model.workspace_selection.clone(),
        }
    }

    pub(crate) fn restore_navigation(
        &mut self,
        state: &LibraryNavigationState,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.keep_search(cx);
        self.model.kind_filter = state.kind;
        self.model.harness_filter = state.harness;
        self.model.only_off = state.only_off;
        self.model.tag_filter.clone_from(&state.tag);
        self.model.source_filter.clone_from(&state.source);
        self.model.not_synced = state.not_synced;
        self.model.activity_window = state.activity;
        self.model.resource_sort = state.sort;
        self.model.workspace_selection.clone_from(&state.workspace);
        self.searches.of = Some(SearchPage::shown(&self.model));
        self.model
            .search
            .update(cx, |search, cx| search.set_value(&state.query, window, cx));
    }

    pub(crate) fn remember_navigation_scroll(&mut self, index: usize) {
        const MAX_HISTORY: usize = 64;
        if self.navigation_scroll.len() >= MAX_HISTORY
            && !self.navigation_scroll.contains_key(&index)
            && let Some(oldest) = self.navigation_scroll.keys().min().copied()
        {
            self.navigation_scroll.remove(&oldest);
        }
        self.navigation_scroll
            .insert(index, self.resource_scroll_offsets());
    }

    pub(crate) fn restore_navigation_scroll(&self, index: usize) {
        if let Some(offsets) = self.navigation_scroll.get(&index).copied() {
            self.restore_resource_scroll(offsets);
        }
    }

    fn resource_scroll_offsets(&self) -> ResourceScrollOffsets {
        ResourceScrollOffsets {
            list: self
                .model
                .resource_list_scroll
                .0
                .borrow()
                .base_handle
                .offset(),
            grid: self
                .model
                .resource_grid_scroll
                .0
                .borrow()
                .base_handle
                .offset(),
        }
    }

    /// Starts another list at its top, rather than where the one before it was.
    pub(crate) fn start_resource_scroll(&self) {
        self.restore_resource_scroll(ResourceScrollOffsets::default());
    }

    fn restore_resource_scroll(&self, offsets: ResourceScrollOffsets) {
        self.model
            .resource_list_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(offsets.list);
        self.model
            .resource_grid_scroll
            .0
            .borrow()
            .base_handle
            .set_offset(offsets.grid);
    }
}
