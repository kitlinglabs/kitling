//! The Resource collection pane: toolbar, results header, and the virtualized list or grid.
//!
//! The pane is its own GPUI view. It observes what it renders: Library query state from
//! [`LibraryRoute`], the selection from [`Selection`], and the sync status and data errors from
//! the Library session and the Setup route. It reports user intent through
//! [`ResourceCollectionEvent`]. The list is virtualized, so re-rendering it on every Library
//! route notification draws only the visible rows.

use crate::routes::library::library_presenters::{
    ResourceListPresentation, RowFix, resource_grid_row_count, resource_list_label,
};
use crate::routes::library::library_presenters::{SetupEmptyState, setup_empty_state};
use crate::routes::library::library_projection::{KindFilter, ResourceListView};
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_route::project_library_route_resources;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::library_status::{LibraryDataErrorBanner, refresh_failure_copy};
use crate::routes::library::project_page_header::{project_tabs, render_project_canvas};
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::selection::{SelectedResource, Selection};
use crate::shell::project_menu::selected_project_summary;
use crate::shell::shell_state::ShellState;
use crate::{
    actions::ImportResource, actions::NewResource, actions::OpenSelectedResource,
    actions::SelectAllResources, routes::library::library_route::RESOURCE_GRID_CONTEXT,
    routes::library::library_route::RESOURCE_LIST_CONTEXT,
    routes::resources::resource_route::should_render_resource_inspector,
};
use desktop_app::library_status::LibraryDataErrorKind;
use desktop_app::preferences::LibraryLayout;
use desktop_app::setup_stage::{SetupStage, SetupStageModel};
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button, keyshortcut};
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::tokens::{PAGE_GUTTER, RESOURCE_GRID_COLUMNS_U16, SIDEBAR_MEASUREMENTS};
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, resource::ResourceKind};
use engine::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};
use gpui::{
    App, Context, Entity, EventEmitter, Focusable as _, IntoElement, Pixels, Role, SharedString,
    Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, h_flex, menu::ContextMenuExt as _, spinner::Spinner,
};

#[path = "resource_collection_navigation.rs"]
mod navigation;
#[path = "resource_collection_rows.rs"]
mod rows;
#[path = "resource_collection_states.rs"]
mod states;
#[path = "selection_tag_popover.rs"]
pub(crate) mod tag_popover;
#[path = "resource_collection_toolbar.rs"]
pub(crate) mod toolbar;

use navigation::window_is_compact;
use states::{NoResultsCriteria, library_is_genuinely_empty};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CreateIntent {
    Resource(ResourceKind),
    Prompt,
    Context,
    Import,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceRowAction {
    Edit {
        resource_id: ResourceId,
    },
    /// Copy invocation: Claude Code's command for the row.
    CopyInvocation {
        command: String,
    },
    SetOff {
        target: crate::routes::resources::resource_route::turn_off::TurnOffTarget,
        turn_on: bool,
    },
    Tag {
        resource_id: ResourceId,
        name: String,
    },
    Share(crate::routes::resources::publish::share_sheet::SharedSkill),
    VersionHistory {
        resource_id: ResourceId,
    },
    ShowInFinder {
        resource_id: ResourceId,
        origin_summary: Option<String>,
    },
    Delete(SelectedResource),
}

/// User intent the collection cannot satisfy on its own. The Resources route applies paging,
/// clearing filters, and opening the selection; the shell applies selection and filter changes,
/// which navigation history records, and requests that open another route.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceCollectionEvent {
    Select {
        resource_id: ResourceId,
    },
    Navigate {
        resource_id: Option<ResourceId>,
        open_details: bool,
    },
    OpenSelected,
    /// A Project's kind tab.
    KindFilter(KindFilter),
    HarnessFilter(Option<HarnessId>),
    RemoveHarnessFilter,
    OffFilter(bool),
    ClearFilters,
    /// Sort or activity period changed; the current page must be re-requested.
    PageRequested,
    LoadMore,
    RetryResourcePage,
    Reload,
    Create(CreateIntent),
    SelectingStarted,
    DeleteSelected,
    TurnOffSelected,
    TagFilter(Option<engine::queries::ResourceTagFilter>),
    RemoveSourceFilter,
    NotSyncedFilter(bool),
    /// A way on beside a row that needs a decision.
    RowFix(RowFix),
    TagSelected {
        tag: String,
        add: bool,
    },
    RowAction(ResourceRowAction),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ResourceRouteLayout {
    Collection(ResourceListPresentation),
    MasterDetail,
    DetailOnly,
}

impl ResourceRouteLayout {
    pub(crate) const fn list_presentation(self) -> ResourceListPresentation {
        match self {
            Self::Collection(presentation) => presentation,
            Self::MasterDetail => ResourceListPresentation::MasterDetail,
            Self::DetailOnly => ResourceListPresentation::Compact,
        }
    }
}

pub(crate) fn resource_route_layout(
    compact: bool,
    selection: &Selection,
    view: &ResourceListView,
) -> ResourceRouteLayout {
    let has_visible_selection = selection.selected_id().is_some_and(|selected| {
        view.page.as_ref().is_some_and(|page| {
            page.entries
                .iter()
                .any(|entry| entry.id.as_str() == selected.as_str())
        })
    }) || selection.inspector_pending();
    let inspector_visible = selection.inspector_visible();
    if compact {
        if inspector_visible && has_visible_selection {
            ResourceRouteLayout::DetailOnly
        } else {
            ResourceRouteLayout::Collection(ResourceListPresentation::Compact)
        }
    } else if should_render_resource_inspector(inspector_visible, has_visible_selection) {
        ResourceRouteLayout::MasterDetail
    } else {
        ResourceRouteLayout::Collection(ResourceListPresentation::FullCanvas)
    }
}

#[derive(Clone)]
struct CollectionEmitter(WeakEntity<ResourceCollectionView>);

impl CollectionEmitter {
    fn new(cx: &Context<ResourceCollectionView>) -> Self {
        Self(cx.weak_entity())
    }

    fn emit(&self, event: ResourceCollectionEvent, cx: &mut App) {
        let _ = self.0.update(cx, |_, cx| cx.emit(event));
    }
}

pub(crate) fn retry_refresh_button(
    id: &'static str,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> gpui::AnyElement {
    icon_button(
        id,
        "Refresh Library and harnesses status",
        IconName::Redo2,
        cx,
    )
    .when_some(
        keyshortcut(&crate::actions::RefreshStatus, "Kitling", cx),
        gpui::StatefulInteractiveElement::aria_keyshortcuts,
    )
    .on_click(move |_, window, cx| on_activate(window, cx))
    .into_any_element()
}

/// The narrowest page whose cards still fit their source tags three to a row.
const THREE_COLUMNS_FROM: f32 = 760.;

pub(crate) struct ResourceCollectionView {
    library_route: Entity<LibraryRoute>,
    library: Entity<LibrarySessionController>,
    selection: Entity<Selection>,
    shell_state: Entity<ShellState>,
    editor: Option<Entity<ResourceEditorState>>,
    data_error_banner: LibraryDataErrorBanner,
    banner_inputs: (Option<LibraryDataErrorKind>, bool),
    presentation: ResourceListPresentation,
    search_open: bool,
    /// How many cards a grid row holds at the page's width.
    grid_columns: u16,
    unreadable_folders_open: bool,
    window_drag: WindowDrag,
    /// Where Setup is, for what an empty page says.
    setup_stage: Entity<SetupStageModel>,
    tag_popover: Option<tag_popover::TagPopover>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceCollectionEvent> for ResourceCollectionView {}

/// The kind of a single-kind page of the whole Library (not a Project's).
fn page_kind(route: &LibraryRoute, on_project_page: bool) -> Option<ResourceKind> {
    (!on_project_page)
        .then(|| route.model().kind_filter.resource_kind())
        .flatten()
}

fn nothing_on_page(route: &LibraryRoute, view: &ResourceListView, cx: &App) -> bool {
    let model = route.model();
    library_is_genuinely_empty(
        view,
        model.harness_filter.is_some()
            || model.only_off
            || model.tag_filter.is_some()
            || model.source_filter.is_some()
            || model.lists_not_synced(),
        model.search.read(cx).value().as_ref(),
    )
}

/// Whether the page `route` shows is empty and offers Finish setup as its main button.
pub(crate) fn page_offers_setup(route: &LibraryRoute, stage: SetupStage, cx: &App) -> bool {
    let on_project_page = selected_project_summary(
        &route.model().workspace_selection,
        route.model().library_status_read_model.as_deref(),
    )
    .is_some();
    let empty = nothing_on_page(route, &project_library_route_resources(route, cx), cx);
    matches!(
        setup_empty_state(
            stage,
            page_kind(route, on_project_page),
            empty,
            on_project_page
        ),
        Some(SetupEmptyState::FinishSetup { .. })
    )
}

impl ResourceCollectionView {
    pub(crate) fn new(
        library: Entity<LibrarySessionController>,
        selection: Entity<Selection>,
        shell_state: Entity<ShellState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (library_route, setup_route) = {
            let library = library.read(cx);
            (
                library.library_route().clone(),
                library.setup_route().clone(),
            )
        };
        let sources = library.read(cx).sources().clone();
        let requests = library.read(cx).requests().clone();
        let mut subscriptions = vec![
            // A row says which plugin its Resource came from.
            cx.observe(&sources, |_, _, cx| cx.notify()),
            // A row says when its Resource wants more tools.
            cx.observe(&requests, |_, _, cx| cx.notify()),
            cx.observe(&library_route, |_, _, cx| cx.notify()),
            cx.observe(&library, |_, _, cx| cx.notify()),
            // The sync status and data errors read the Setup source check.
            cx.observe(&setup_route, |_, _, cx| cx.notify()),
            cx.observe(&selection, |_, _, cx| cx.notify()),
        ];
        if let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() {
            let availability = supervisor.harness_availability().clone();
            subscriptions.push(cx.observe(&availability, |_, _, cx| cx.notify()));
        }
        let setup_stage = SetupStageModel::get(cx);
        subscriptions.push(cx.observe(&setup_stage, |_, _, cx| cx.notify()));
        Self {
            library_route,
            library,
            selection,
            shell_state,
            editor: None,
            data_error_banner: LibraryDataErrorBanner::default(),
            banner_inputs: (None, false),
            presentation: ResourceListPresentation::FullCanvas,
            search_open: false,
            grid_columns: RESOURCE_GRID_COLUMNS_U16,
            unreadable_folders_open: false,
            window_drag: WindowDrag::default(),
            setup_stage,
            tag_popover: None,
            _subscriptions: subscriptions,
        }
    }

    /// Focuses the page's search field; `false` on an empty page, which has none.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.nothing_here(&self.resource_list_view(cx), cx) {
            return false;
        }
        self.search_open = true;
        let search = self.library_route.read(cx).model().search.clone();
        search.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
        true
    }

    /// `total_count` belongs to the active indexed query. Treating a zero-result search or kind
    /// filter as an empty Library gives the wrong guidance and hides the recovery action.
    fn nothing_here(&self, view: &ResourceListView, cx: &App) -> bool {
        nothing_on_page(self.library_route.read(cx), view, cx)
    }

    pub(crate) fn set_editor(&mut self, editor: Entity<ResourceEditorState>) {
        self.editor = Some(editor);
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.library_route.focus_handle(cx).focus(window, cx);
    }

    fn resource_list_view(&self, cx: &App) -> ResourceListView {
        project_library_route_resources(self.library_route.read(cx), cx)
    }

    pub(crate) fn set_resource_sort(&self, sort: ResourceSort, cx: &mut Context<Self>) {
        let changed = self.library_route.update(cx, |route, cx| {
            let changed = route.model().resource_sort != sort;
            if changed {
                route.set_resource_sort(sort);
                cx.notify();
            }
            changed
        });
        if changed {
            cx.emit(ResourceCollectionEvent::PageRequested);
        }
    }

    fn set_activity_window(&self, period: ActivityWindow, cx: &mut Context<Self>) {
        let changed = self.library_route.update(cx, |route, cx| {
            let changed = route.model().activity_window != period;
            if changed {
                route.set_activity_window(period);
                cx.notify();
            }
            changed
        });
        if changed {
            cx.emit(ResourceCollectionEvent::PageRequested);
        }
    }

    /// Cards have no room for why each item needs a decision and what to do about it, so a page
    /// of those is a list whatever the preference.
    pub(super) fn collection_layout(
        &self,
        presentation: ResourceListPresentation,
        cx: &App,
    ) -> LibraryLayout {
        let model = self.library_route.read(cx).model();
        if model.lists_not_synced() {
            LibraryLayout::List
        } else {
            presentation.collection_view(model.preferred_collection_view)
        }
    }

    #[allow(clippy::too_many_lines)]
    fn render_collection(
        &self,
        presentation: ResourceListPresentation,
        page_width: Pixels,
        view: &ResourceListView,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let visible_count = view.visible_count();
        let route = self.library_route.read(cx);
        let collection_view = self.collection_layout(presentation, cx);
        let harness = route.model().harness_filter;
        let only_off = route.model().only_off;
        let kind = route.model().kind_filter;
        let chips = toolbar::has_filter_chips(route);
        let library_is_empty = self.nothing_here(view, cx);
        let other_filters = chips;
        let model = route.model();
        let only_undecided = model.lists_not_synced()
            && !only_off
            && harness.is_none()
            && model.tag_filter.is_none()
            && model.source_filter.is_none()
            && model.search.read(cx).value().trim().is_empty();
        let no_results_criteria = if only_undecided {
            NoResultsCriteria::AllDecided
        } else {
            NoResultsCriteria::new(
                route.model().search.read(cx).value().as_ref(),
                other_filters,
                only_off,
                view.off_count,
            )
        };
        let resource_grid_rows = resource_grid_row_count(visible_count, self.grid_columns.into());
        let list_label = harness.map_or_else(
            || resource_list_label("Library", visible_count),
            |harness| {
                resource_list_label(&toolbar::harness_filter_label(Some(harness)), visible_count)
            },
        );
        let project = selected_project_summary(
            &route.model().workspace_selection,
            route.model().library_status_read_model.as_deref(),
        );
        let on_project_page = project.is_some();
        let project_canvas = project.and_then(|project| {
            let emit = CollectionEmitter::new(cx);
            let tabs = route.project_kinds().and_then(|kinds| {
                project_tabs(kinds, route.model().kind_filter, move |kind, _, cx| {
                    emit.emit(ResourceCollectionEvent::KindFilter(kind), cx);
                })
            });
            let team_plugins = self
                .library
                .read(cx)
                .install()
                .read(cx)
                .project_team_plugin_offers(&project.id, cx);
            // While the Project auto-trusts, its page offers no review.
            if project.needs_trust && route.is_auto_trusting_project(&project.id) {
                let shown = engine::read_models::ProjectSummary {
                    needs_trust: false,
                    ..project.clone()
                };
                render_project_canvas(&shown, tabs, &team_plugins)
            } else {
                render_project_canvas(project, tabs, &team_plugins)
            }
        });
        let page_kind = page_kind(route, on_project_page);
        let library = self.library.read(cx);
        // Items already shown stay through a failed refresh; before the first page there are
        // none to keep.
        let items_shown = library
            .session()
            .read(cx)
            .has_received_initial_resource_page();
        let startup_in_progress = library.startup_in_progress(cx);
        let data_error = self.data_error_banner.view();
        // An unusable Library takes the place of its items, which can no longer be opened.
        let load_failed = data_error
            .filter(|error| {
                !error.retrying && (!items_shown || error.kind == LibraryDataErrorKind::Unusable)
            })
            .map(|error| error.kind);
        let refresh_status = data_error
            .filter(|error| items_shown && error.kind != LibraryDataErrorKind::Unusable)
            .map(|error| {
                // The folders are under the home the harnesses are read from.
                let home = crate::routes::resources::resource_presenters::display_home(cx);
                (
                    error.retrying,
                    refresh_failure_copy(&library.unreadable_harness_folders(cx), home.as_deref()),
                )
            });
        let rows_shown = visible_count > 0 && load_failed.is_none();
        let initial_page_loading = visible_count == 0
            && load_failed.is_none()
            && if data_error.is_some() {
                // Try again with nothing shown: the read it started.
                !items_shown
            } else {
                startup_in_progress || (!items_shown && view.loading)
            };
        let loaded_page_count = view
            .page
            .as_ref()
            .map(|page| &page.entries)
            .map_or(0, Vec::len);
        let page_name = toolbar::page_title(kind).unwrap_or("Resources");
        let page_has_more = loaded_page_count < view.total_count;
        div()
            .id("resource-library")
            .role(Role::Main)
            .aria_label(page_name)
            // A Project's page is headed by its name; the Library by a hidden heading.
            .when(!on_project_page, |this| {
                this.child(hidden_page_heading("resources-page-heading", page_name))
            })
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w(px(320.))
            .border_r_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .on_action(cx.listener(Self::escape))
            .child(
                self.window_drag
                    .apply(div().id("resource-results-titlebar").map(|this| {
                        // While several are selected, the selection bar takes the toolbar's place.
                        if let Some(many) = self.selection.read(cx).many() {
                            this.child(self.render_selection_bar(many, view, cx))
                        } else {
                            this.child(
                                self.render_resource_results_header(
                                    presentation,
                                    page_width,
                                    (load_failed.is_none() && !initial_page_loading)
                                        .then_some(view.total_count),
                                    (view.on_count, view.off_count),
                                    library_is_empty,
                                    cx,
                                ),
                            )
                        }
                    })),
            )
            .children(project_canvas)
            .when(only_off && rows_shown, |this| {
                this.child(Self::render_off_banner(cx))
            })
            .when_some(
                self.undecided(view, cx).filter(|_| rows_shown),
                |this, count| this.child(Self::render_decisions_line(kind, count, cx)),
            )
            // Beside the details the On | Off choice is inside Filter, so the list says what
            // it leaves out.
            .when(
                presentation == ResourceListPresentation::MasterDetail
                    && !only_off
                    && rows_shown
                    && view.off_count > 0,
                |this| this.child(Self::render_left_out_line(view.off_count, cx)),
            )
            .child(
                div()
                    .id("resource-list")
                    .track_focus(&route.model().collection_focus)
                    .aria_label(list_label)
                    .when(collection_view.is_list(), |this| {
                        this.role(Role::ListBox)
                            .key_context(RESOURCE_LIST_CONTEXT)
                            .aria_size_of_set(visible_count)
                    })
                    .when(collection_view == LibraryLayout::Grid, |this| {
                        this.role(Role::Grid)
                            .key_context(RESOURCE_GRID_CONTEXT)
                            .aria_row_count(resource_grid_rows)
                            .aria_column_count(self.grid_columns.into())
                    })
                    .on_action(cx.listener(Self::select_previous))
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::select_first))
                    .on_action(cx.listener(Self::select_last))
                    .on_action(cx.listener(Self::select_left))
                    .on_action(cx.listener(Self::select_right))
                    .on_action(cx.listener(Self::toggle_selected))
                    .on_action(cx.listener(Self::extend_selection_up))
                    .on_action(cx.listener(Self::extend_selection_down))
                    .on_action(cx.listener(|this, _: &SelectAllResources, window, cx| {
                        if this.navigation_enabled(cx) {
                            this.select_all(window, cx);
                        }
                    }))
                    .on_action(cx.listener(|_, _: &OpenSelectedResource, _, cx| {
                        cx.emit(ResourceCollectionEvent::OpenSelected);
                    }))
                    .flex()
                    .flex_col()
                    .flex_1()
                    .relative()
                    .overflow_hidden()
                    .bg(cx.theme().colors.list)
                    .child(
                        // Empty-canvas context menu behind the rows: each row's
                        // `block_mouse_except_scroll` occludes this hitbox so right-clicking a
                        // row opens only that row's menu while right-clicking empty space opens
                        // the collection menu.
                        div()
                            .id("resource-list-empty-canvas")
                            .absolute()
                            .inset_0()
                            .context_menu(|menu, _, _| {
                                menu.menu("New resource", Box::new(NewResource))
                                    .menu("Import", Box::new(ImportResource))
                            }),
                    )
                    .when_some(refresh_status, |this, (retrying, copy)| {
                        this.child(self.render_refresh_status(retrying, copy, cx))
                    })
                    .when_some(load_failed, |this, kind| {
                        this.child(Self::render_load_failed(kind, cx))
                    })
                    .when(initial_page_loading, |this| {
                        let message = SharedString::from(library.sync_status_label(cx));
                        this.child(
                            h_flex()
                                .id("resource-library-loading")
                                .test_support()
                                .role(Role::Status)
                                .aria_label(message.clone())
                                .flex_1()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_2()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(Spinner::new().small())
                                .child(message),
                        )
                    })
                    .when(
                        visible_count == 0
                            && !view.loading
                            && !startup_in_progress
                            && load_failed.is_none()
                            && !initial_page_loading,
                        |this| {
                            this.child(Self::render_empty_state(
                                page_kind,
                                kind,
                                library_is_empty,
                                on_project_page,
                                other_filters,
                                harness,
                                &no_results_criteria,
                                self.setup_stage.read(cx).stage(),
                                cx,
                            ))
                        },
                    )
                    .when(rows_shown && collection_view.is_list(), |this| {
                        this.child(self.render_list_rows(
                            visible_count,
                            view,
                            collection_view == LibraryLayout::Compact,
                            cx,
                        ))
                    })
                    .when(
                        rows_shown && collection_view == LibraryLayout::Grid,
                        |this| this.child(self.render_grid_rows(visible_count, view, cx)),
                    ),
            )
            .when(page_has_more, |this| {
                this.child(
                    div()
                        .id("resource-page-more")
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap_2()
                        .px(px(PAGE_GUTTER))
                        .py_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            app_button("load-more-resources", ButtonRole::Neutral)
                                .label(crate::routes::library::library_presenters::show_more_label(
                                    view.total_count,
                                    loaded_page_count,
                                ))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(ResourceCollectionEvent::LoadMore);
                                })),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for ResourceCollectionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let banner_inputs = {
            let library = self.library.read(cx);
            (
                library.library_data_error_kind(cx),
                library.library_data_refresh_in_flight(cx),
            )
        };
        if self.banner_inputs != banner_inputs {
            self.banner_inputs = banner_inputs;
            self.data_error_banner
                .observe(banner_inputs.0, banner_inputs.1);
        }
        let view = self.resource_list_view(cx);
        let presentation =
            resource_route_layout(window_is_compact(window), self.selection.read(cx), &view)
                .list_presentation();
        self.presentation = presentation;
        // The page's width beside the sidebar, which the toolbar fits its words to.
        let page_width = window.viewport_size().width
            - SIDEBAR_MEASUREMENTS.width(self.shell_state.read(cx).sidebar_collapsed());
        self.grid_columns = if page_width >= px(THREE_COLUMNS_FROM) {
            RESOURCE_GRID_COLUMNS_U16
        } else {
            2
        };
        self.render_collection(presentation, page_width, &view, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::toolbar::harness_filter_label;
    use super::*;
    use crate::routes::library::library_presenters::{resource_count_label, resource_list_label};

    #[test]
    fn harness_filter_label_explains_the_active_availability_lens() {
        assert_eq!(harness_filter_label(None), "Available in: All");
        assert_eq!(
            harness_filter_label(Some(HarnessId::Codex)),
            "Available in: Codex"
        );
    }

    #[test]
    fn resource_count_label_uses_resource_language() {
        assert_eq!(resource_count_label(0), "0 resources");
        assert_eq!(resource_count_label(1), "1 resource");
        assert_eq!(resource_count_label(134), "134 resources");
    }

    #[test]
    fn the_list_is_named_by_its_scope_and_a_counted_number_of_items() {
        assert_eq!(resource_list_label("Library", 1), "Library, 1 item");
        assert_eq!(resource_list_label("Library", 0), "Library, 0 items");
        assert_eq!(
            resource_list_label("Available in: Codex", 14),
            "Available in: Codex, 14 items"
        );
    }

    use crate::routes::route_state_tests::{ListStates, OpenRoute, list_state_tests};
    use crate::test_harness::{TempLibrary, open_library, redraw};
    use desktop_app::verify_faults::ReadFault;
    use engine::commands::OperationKind;

    fn open_route(cx: &mut gpui::TestAppContext) -> OpenRoute<'_> {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("skill: {error}"));
        let (shell, cx) = open_library(cx, &library);
        (library, shell, cx)
    }

    const LIST: ListStates = ListStates {
        open: open_route,
        page_fault: |answer| ReadFault::new(OperationKind::ReadResourcePage, answer),
        invalidate: |supervisor, library| {
            supervisor.invalidate_resource_queries_for_test(library, true);
        },
        rows_drawn: review_drawn,
        empty: "resource-empty-state",
        loading: "resource-library-loading",
        load_error: "resources-load-error",
        load_error_title: "Couldn’t load resources",
        retry: "resources-retry",
        refresh_failed: "resources-refresh-failed",
        refresh_retry: "resources-refresh-retry",
        alerts: &["library-data-error"],
    };

    list_state_tests!(LIST);

    fn review_drawn(cx: &mut gpui::VisualTestContext) -> bool {
        redraw(cx);
        cx.update(|window, _| {
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| {
                    node.label()
                        .is_some_and(|label| label.starts_with("Review, Skill"))
                })
        })
    }

    #[gpui::test]
    fn route_layout_opens_the_inspector_only_for_a_visible_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::AppContext as _;
        let selection = cx.new(|_| Selection::default());
        let layout = |compact: bool, cx: &mut gpui::TestAppContext| {
            selection.read_with(cx, |selection, _| {
                resource_route_layout(compact, selection, &ResourceListView::default())
            })
        };
        assert_eq!(
            layout(true, cx),
            ResourceRouteLayout::Collection(ResourceListPresentation::Compact)
        );
        selection.update(cx, |selection, cx| {
            selection.set_selected_id(Some(desktop_app::test_id("missing")), cx);
            selection.set_inspector_visible(true, cx);
        });
        assert_eq!(
            layout(false, cx),
            ResourceRouteLayout::Collection(ResourceListPresentation::FullCanvas)
        );
        selection.update(cx, |selection, cx| {
            selection.set_inspector_pending(true, cx);
        });
        assert_eq!(layout(false, cx), ResourceRouteLayout::MasterDetail);
        assert_eq!(layout(true, cx), ResourceRouteLayout::DetailOnly);
    }
}
