//! What the Library route contributes to back and forward navigation: its filters and query, and
//! the list and grid scroll positions of each history entry.

use super::{DEFAULT_RESOURCE_SORT, LibraryRoute};
use crate::routes::library::library_projection::KindFilter;
use desktop_app::workspace_selection::WorkspaceSelection;
use domain::harness::HarnessId;
use engine::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use gpui::{Context, Pixels, Point};

#[derive(Clone, Copy, Debug)]
pub(crate) struct ResourceScrollOffsets {
    pub(crate) list: Point<Pixels>,
    pub(crate) grid: Point<Pixels>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryNavigationState {
    pub(crate) query: String,
    pub(crate) kind: KindFilter,
    pub(crate) kind_operator: engine::queries::ResourceFilterOperator,
    pub(crate) harness: Option<HarnessId>,
    pub(crate) harness_operator: engine::queries::ResourceFilterOperator,
    pub(crate) only_off: bool,
    pub(crate) tag: Option<engine::queries::ResourceTagFilter>,
    pub(crate) tag_page: bool,
    pub(crate) source: Option<crate::routes::library::library_route::SourceFilter>,
    pub(crate) activity: ActivityWindow,
    pub(crate) sort: ResourceSort,
    pub(crate) workspace: WorkspaceSelection,
}

impl LibraryNavigationState {
    pub(crate) const fn initial() -> Self {
        Self {
            query: String::new(),
            kind: KindFilter::All,
            kind_operator: engine::queries::ResourceFilterOperator::Is,
            harness: None,
            harness_operator: engine::queries::ResourceFilterOperator::Is,
            only_off: false,
            tag: None,
            tag_page: false,
            source: None,
            activity: ActivityWindow::Days30,
            sort: DEFAULT_RESOURCE_SORT,
            workspace: WorkspaceSelection::GlobalVault,
        }
    }
}

impl LibraryRoute {
    pub(crate) fn navigation_state(&self, cx: &gpui::App) -> LibraryNavigationState {
        LibraryNavigationState {
            query: self.model.search.read(cx).value().to_string(),
            kind: self.model.kind_filter,
            kind_operator: self.model.kind_operator,
            harness: self.model.harness_filter,
            harness_operator: self.model.harness_operator,
            only_off: self.model.only_off,
            tag: self.model.tag_filter.clone(),
            tag_page: self.model.tag_page,
            source: self.model.source_filter.clone(),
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
        self.model.kind_filter = state.kind;
        self.model.kind_operator = state.kind_operator;
        self.model.harness_filter = state.harness;
        self.model.harness_operator = state.harness_operator;
        self.model.only_off = state.only_off;
        self.model.tag_filter.clone_from(&state.tag);
        self.model.tag_page = state.tag_page;
        self.model.source_filter.clone_from(&state.source);
        self.model.activity_window = state.activity;
        self.model.resource_sort = state.sort;
        self.model.workspace_selection.clone_from(&state.workspace);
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
