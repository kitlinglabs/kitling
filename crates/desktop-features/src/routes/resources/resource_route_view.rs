//! The Resources route's layout: the collection, the detail pane, or both in a resizable split,
//! or the Library error page while the Library cannot be opened.
//!
//! The view observes what decides the layout (the selection, the Library route's page and error,
//! the split sizes) and places the panes as cached children. The shell places this view
//! uncached: GPUI reuses a cached view only when no view inside it notified, so the panes are the
//! outermost cached views and a pane's own change re-renders only that pane, beside this cheap
//! layout.

use crate::features::library_error_page::LibraryErrorPage;
use crate::routes::library::library_collection_view::{
    ResourceCollectionView, ResourceRouteLayout, resource_route_layout,
};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_route::project_library_route_resources;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_route::detail_view::ResourceDetailView;
use crate::routes::resources::selection::Selection;
use crate::shell::shell_state::ShellState;
use desktop_ui::tokens::{LIBRARY_COMPACT_WIDTH, RESOURCE_LIST_MAX_WIDTH, RESOURCE_LIST_MIN_WIDTH};
use gpui::{
    AnyElement, Context, Entity, IntoElement, Render, StyleRefinement, Subscription, Window, div,
    prelude::*, px,
};
use gpui_component::resizable::{h_resizable, resizable_panel};

pub(crate) struct ResourceRouteView {
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    selection: Entity<Selection>,
    /// Read for the root focus handle the error page dispatches through.
    shell_state: Entity<ShellState>,
    collection: Entity<ResourceCollectionView>,
    /// The detail pane, which the route builds when a selection first opens the inspector.
    detail: Option<Entity<ResourceDetailView>>,
    _subscriptions: Vec<Subscription>,
}

impl ResourceRouteView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        selection: Entity<Selection>,
        shell_state: Entity<ShellState>,
        collection: Entity<ResourceCollectionView>,
        cx: &mut Context<Self>,
    ) -> Self {
        let library_route = library.read(cx).library_route().clone();
        let panel_sizes = library_route.read(cx).panel_sizes.clone();
        let subscriptions = vec![
            cx.observe(&selection, |_, _, cx| cx.notify()),
            cx.observe(&library_route, |_, _, cx| cx.notify()),
            // The error page names a missing Library folder apart from one that failed to open.
            cx.observe(&library, |_, _, cx| cx.notify()),
            cx.observe(&panel_sizes, |_, _, cx| cx.notify()),
        ];
        Self {
            library,
            library_route,
            selection,
            shell_state,
            collection,
            detail: None,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn set_detail(
        &mut self,
        detail: Entity<ResourceDetailView>,
        cx: &mut Context<Self>,
    ) {
        self.detail = Some(detail);
        cx.notify();
    }

    fn render_panes(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let route = self.library_route.read(cx);
        let view = project_library_route_resources(route);
        let collection = || {
            self.collection
                .clone()
                .cached(StyleRefinement::default().flex_1().min_w(px(320.)).h_full())
                .into_any_element()
        };
        let compact = window.viewport_size().width < px(LIBRARY_COMPACT_WIDTH);
        let layout = resource_route_layout(compact, self.selection.read(cx), &view);
        // Until a selection first opens the inspector there is no detail pane to place.
        let Some(detail) = self.detail.as_ref() else {
            return collection();
        };
        let detail = || {
            detail
                .clone()
                .cached(StyleRefinement::default().size_full())
                .into_any_element()
        };
        match layout {
            ResourceRouteLayout::DetailOnly => detail(),
            ResourceRouteLayout::Collection(_) => collection(),
            ResourceRouteLayout::MasterDetail => div()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(
                    h_resizable("library-panes")
                        .with_state(&route.panel_sizes)
                        .child(
                            resizable_panel()
                                .flex_none()
                                .size((window.viewport_size().width * 0.35).clamp(
                                    px(RESOURCE_LIST_MIN_WIDTH),
                                    px(RESOURCE_LIST_MAX_WIDTH),
                                ))
                                .size_range(
                                    px(RESOURCE_LIST_MIN_WIDTH)..px(RESOURCE_LIST_MAX_WIDTH),
                                )
                                .child(collection()),
                        )
                        .child(
                            resizable_panel()
                                .size_range(px(520.)..gpui::Pixels::MAX)
                                .child(detail()),
                        ),
                )
                .into_any_element(),
        }
    }
}

impl Render for ResourceRouteView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.library.read(cx).library_open_failed() {
            return LibraryErrorPage::new(self.shell_state.read(cx).root_focus().clone())
                .into_any_element();
        }
        div()
            .id("library-route")
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_h_0()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.render_panes(window, cx)),
            )
            .into_any_element()
    }
}
