//! Moving through the Resource collection and selecting in it: the arrow keys, Home and End,
//! the grid's four directions, and selecting several with ⌘, Shift, Space, a row's checkbox,
//! or ⌘A.

use super::{ResourceCollectionEvent, ResourceCollectionView};
use crate::actions::{
    CloseResourceDetails, ExtendResourceSelectionDown, ExtendResourceSelectionUp,
    SelectFirstResource, SelectLastResource, SelectNextResource, SelectPreviousResource,
    SelectResourceLeft, SelectResourceRight, ToggleResourceSelected,
};
use crate::routes::library::library_presenters::{GridNavigation, grid_navigation_index};
use crate::routes::resources::selection::{ManySelection, SelectedResource, Selection};
use desktop_app::preferences::LibraryLayout;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, RESOURCE_GRID_COLUMNS};
use domain::identifiers::ResourceId;
use engine::read_models::ResourcePage;
use gpui::{App, Context, Focusable as _, ScrollStrategy, Window, px};

pub(super) fn window_is_compact(window: &Window) -> bool {
    window.viewport_size().width < px(LIBRARY_COMPACT_WIDTH)
}

fn list_step(offset: isize) -> impl FnOnce(Option<usize>, usize) -> usize {
    move |current, count| match (current, offset.is_negative()) {
        (Some(index), true) => index.saturating_sub(offset.unsigned_abs()),
        (Some(index), false) => index.saturating_add(offset.unsigned_abs()).min(count - 1),
        (None, true) => count - 1,
        (None, false) => 0,
    }
}

fn grid_step(direction: GridNavigation) -> impl FnOnce(Option<usize>, usize) -> usize {
    move |current, count| {
        current.map_or_else(
            || {
                if matches!(direction, GridNavigation::Left | GridNavigation::Up) {
                    count - 1
                } else {
                    0
                }
            },
            |index| grid_navigation_index(index, count, RESOURCE_GRID_COLUMNS, direction),
        )
    }
}

impl ResourceCollectionView {
    pub(super) fn navigation_enabled(&self, cx: &App) -> bool {
        self.shell_state.read(cx).route().is_library()
            && self
                .editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent().is_none())
    }

    pub(crate) fn reveal(&self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        let Some(index) = self.resource_list_view(cx).page.as_ref().and_then(|page| {
            page.entries
                .iter()
                .position(|entry| &entry.id == resource_id)
        }) else {
            return;
        };
        self.scroll_to(index, cx);
    }

    pub(crate) fn activate_grid_card(
        &self,
        resource_id: ResourceId,
        row_index: usize,
        cx: &mut Context<Self>,
    ) {
        self.library_route
            .read(cx)
            .model()
            .resource_grid_scroll
            .scroll_to_item(row_index, ScrollStrategy::Nearest);
        cx.notify();
        cx.emit(ResourceCollectionEvent::Select { resource_id });
    }

    pub(super) fn focus_ring(&self, window: &Window, cx: &App) -> bool {
        window.last_input_was_keyboard() && self.library_route.focus_handle(cx).is_focused(window)
    }

    fn navigation_target(
        &self,
        cx: &App,
        choose_index: impl FnOnce(Option<usize>, usize) -> usize,
    ) -> Option<(usize, ResourceId)> {
        let selection = self.selection.read(cx);
        let current = selection
            .many()
            .map_or_else(|| selection.selected_id(), ManySelection::cursor);
        self.resource_list_view(cx)
            .selection_target(current, choose_index)
    }

    fn navigate(
        &self,
        target: Option<(usize, ResourceId)>,
        open_details: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some((next, _)) = &target {
            self.scroll_to(*next, cx);
        }
        // While selecting several, the keyboard moves and the selection stays.
        if self.selection.read(cx).many().is_some() {
            if let Some((_, id)) = target {
                self.update_many(cx, |many| many.move_to(id));
            }
            return;
        }
        cx.emit(ResourceCollectionEvent::Navigate {
            resource_id: target.map(|(_, id)| id),
            open_details,
        });
    }

    /// Scrolls the list and the grid (the one not shown keeps its place for when it is).
    fn scroll_to(&self, index: usize, cx: &mut Context<Self>) {
        let route = self.library_route.read(cx);
        route
            .model()
            .resource_list_scroll
            .scroll_to_item(index, ScrollStrategy::Nearest);
        route
            .model()
            .resource_grid_scroll
            .scroll_to_item(index / RESOURCE_GRID_COLUMNS, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn shown_ids(&self, cx: &App) -> Vec<ResourceId> {
        self.resource_list_view(cx)
            .page
            .as_ref()
            .map_or_else(Vec::new, |page| {
                page.entries.iter().map(|entry| entry.id.clone()).collect()
            })
    }

    /// The shown rows `wanted` picks, as the selection remembers them.
    fn shown_targets(
        page: Option<&ResourcePage>,
        wanted: &dyn Fn(&ResourceId) -> bool,
    ) -> Vec<SelectedResource> {
        page.map_or_else(Vec::new, |page| {
            page.entries
                .iter()
                .filter(|entry| wanted(&entry.id))
                .filter_map(SelectedResource::from_entry)
                .collect()
        })
    }

    fn begin_selecting(&self, many: ManySelection, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.resource_list_view(cx).page;
        let shown = Self::shown_targets(page.as_deref(), &|id| many.contains(id.as_str()));
        self.selection
            .update(cx, |selection, cx| selection.begin_many(many, shown, cx));
        cx.emit(ResourceCollectionEvent::SelectingStarted);
        self.focus(window, cx);
        self.end_selecting_if_empty(window, cx);
    }

    /// Changes the selection of several, reading only the rows it newly takes in: a toggle
    /// costs the same on a long page as on a short one.
    fn update_many(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut ManySelection)) {
        let page = self.resource_list_view(cx).page;
        self.selection.update(cx, |selection, cx| {
            selection.update_many(cx, change, |wanted| {
                Self::shown_targets(page.as_deref(), wanted)
            });
        });
    }

    /// The selection bar shows only while something is checked: a set left empty ends selecting.
    fn end_selecting_if_empty(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self
            .selection
            .read(cx)
            .many()
            .is_some_and(|many| many.len() == 0)
        {
            self.selection.update(cx, Selection::end_many);
            self.focus(window, cx);
        }
    }

    fn many_from_single(&self, keep: bool, cx: &App) -> ManySelection {
        let single = self.selection.read(cx).selected_id().cloned();
        let ids = single.iter().filter(|_| keep).cloned().collect();
        ManySelection::new(ids, single)
    }

    /// The single selection while its row shows it: on the page, its details open.
    fn visibly_selected(&self, cx: &App) -> Option<ResourceId> {
        let selection = self.selection.read(cx);
        let selected = selection
            .selected_id()
            .filter(|_| selection.inspector_visible())?;
        self.resource_list_view(cx)
            .page
            .as_ref()
            .is_some_and(|page| page.entries.iter().any(|entry| &entry.id == selected))
            .then(|| selected.clone())
    }

    /// Done, or Escape: selecting ends and the details reopen on the anchor while it is shown.
    pub(super) fn finish_selecting(&self, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = self.selection.update(cx, Selection::end_many);
        self.focus(window, cx);
        if let Some(anchor) = anchor.filter(|anchor| self.shown_ids(cx).contains(anchor)) {
            cx.emit(ResourceCollectionEvent::Select {
                resource_id: anchor,
            });
        }
    }

    /// A row or card clicked: ⌘ toggles it into a selection of several, Shift extends from the
    /// anchor; while selecting, a plain click toggles too. Otherwise it is selected alone.
    pub(super) fn click_resource(
        &self,
        resource_id: ResourceId,
        modifiers: gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selecting = self.selection.read(cx).many().is_some();
        if !selecting && !modifiers.platform && !modifiers.shift {
            cx.emit(ResourceCollectionEvent::Select { resource_id });
            return;
        }
        let shown = self.shown_ids(cx);
        if !selecting {
            let mut many = self.many_from_single(true, cx);
            if modifiers.shift && many.anchor().is_some() {
                many.extend_to(&resource_id, &shown);
            } else {
                many.toggle(&resource_id);
            }
            self.begin_selecting(many, window, cx);
            return;
        }
        self.update_many(cx, |many| {
            if modifiers.shift {
                many.extend_to(&resource_id, &shown);
            } else {
                many.toggle(&resource_id);
            }
        });
        self.end_selecting_if_empty(window, cx);
    }

    /// A row's checkbox checks or unchecks that row. Starting to select several, it takes the
    /// row with the selected one only while that one shows as selected, never toggling it out.
    pub(super) fn check_resource(
        &self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.read(cx).many().is_some() {
            self.update_many(cx, |many| many.toggle(&resource_id));
            self.end_selecting_if_empty(window, cx);
            return;
        }
        let ids = self
            .visibly_selected(cx)
            .filter(|selected| *selected != resource_id)
            .into_iter()
            .chain([resource_id.clone()])
            .collect();
        self.begin_selecting(ManySelection::new(ids, Some(resource_id)), window, cx);
    }

    pub(super) fn toggle_selected(
        &mut self,
        _: &ToggleResourceSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.navigation_enabled(cx) {
            return;
        }
        let Some(many) = self.selection.read(cx).many() else {
            if self.selection.read(cx).selected_id().is_some() {
                let many = self.many_from_single(true, cx);
                self.begin_selecting(many, window, cx);
            }
            return;
        };
        if let Some(cursor) = many.cursor().cloned() {
            self.update_many(cx, |many| many.toggle(&cursor));
            self.end_selecting_if_empty(window, cx);
        }
    }

    fn extend_selection(&self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.navigation_enabled(cx) {
            return;
        }
        let target = if self.grid_is_active(cx) {
            let direction = if down {
                GridNavigation::Down
            } else {
                GridNavigation::Up
            };
            self.navigation_target(cx, grid_step(direction))
        } else {
            self.navigation_target(cx, list_step(if down { 1 } else { -1 }))
        };
        let Some((index, target)) = target else {
            return;
        };
        let shown = self.shown_ids(cx);
        if self.selection.read(cx).many().is_none() {
            let mut many = self.many_from_single(true, cx);
            many.extend_to(&target, &shown);
            self.begin_selecting(many, window, cx);
        } else {
            self.update_many(cx, |many| {
                if many.anchor().is_none() {
                    many.set_anchor_at_cursor();
                }
                many.extend_to(&target, &shown);
            });
        }
        self.scroll_to(index, cx);
    }

    pub(super) fn extend_selection_up(
        &mut self,
        _: &ExtendResourceSelectionUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection(false, window, cx);
    }

    pub(super) fn extend_selection_down(
        &mut self,
        _: &ExtendResourceSelectionDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection(true, window, cx);
    }

    pub(super) fn select_all(&self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_ids(cx);
        if self.selection.read(cx).many().is_none() {
            let mut many = self.many_from_single(false, cx);
            many.select_all(&shown);
            self.begin_selecting(many, window, cx);
        } else {
            self.update_many(cx, |many| many.select_all(&shown));
        }
    }

    /// Escape while selecting ends it; otherwise the details close as before. An open menu
    /// holds focus, so it takes Escape first.
    pub(super) fn escape(
        &mut self,
        _: &CloseResourceDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selection.read(cx).many().is_some() {
            self.finish_selecting(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn grid_is_active(&self, cx: &App) -> bool {
        self.presentation.collection_view(
            self.library_route
                .read(cx)
                .model()
                .preferred_collection_view,
        ) == LibraryLayout::Grid
    }

    fn select_by_offset(&self, offset: isize, window: &Window, cx: &mut Context<Self>) {
        let target = self.navigation_target(cx, list_step(offset));
        self.navigate(target, !window_is_compact(window), cx);
    }

    fn select_in_grid(&self, direction: GridNavigation, cx: &mut Context<Self>) {
        let target = self.navigation_target(cx, grid_step(direction));
        self.navigate(target, false, cx);
    }

    pub(super) fn select_previous(
        &mut self,
        _: &SelectPreviousResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.navigation_enabled(cx) {
            return;
        }
        if self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Up, cx);
        } else {
            self.select_by_offset(-1, window, cx);
        }
    }

    pub(super) fn select_next(
        &mut self,
        _: &SelectNextResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.navigation_enabled(cx) {
            return;
        }
        if self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Down, cx);
        } else {
            self.select_by_offset(1, window, cx);
        }
    }

    fn select_end(&self, last: bool, window: &Window, cx: &mut Context<Self>) {
        if !self.navigation_enabled(cx) {
            return;
        }
        let target = self.navigation_target(cx, |_, count| if last { count - 1 } else { 0 });
        let open_details = !self.grid_is_active(cx) && !window_is_compact(window);
        self.navigate(target, open_details, cx);
    }

    pub(super) fn select_first(
        &mut self,
        _: &SelectFirstResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_end(false, window, cx);
    }

    pub(super) fn select_last(
        &mut self,
        _: &SelectLastResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_end(true, window, cx);
    }

    pub(super) fn select_left(
        &mut self,
        _: &SelectResourceLeft,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_enabled(cx) && self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Left, cx);
        }
    }

    pub(super) fn select_right(
        &mut self,
        _: &SelectResourceRight,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.navigation_enabled(cx) && self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Right, cx);
        }
    }
}
