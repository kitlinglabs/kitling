//! The Resource collection pane: toolbar, results header, and the virtualized list or grid.
//!
//! The pane is its own GPUI view. It observes what it renders: Library query state from
//! [`LibraryRoute`], the selection from [`Selection`], and the sync status and data errors from
//! the Library session and the Setup route. It reports user intent through
//! [`ResourceCollectionEvent`]. The list is virtualized, so re-rendering it on every Library
//! route notification draws only the visible rows.

use crate::features::harness_icons::icon as harness_icon;
use crate::features::resource_components::resource_kind_icon;
use crate::routes::library::harness_line::{
    HarnessLine, NO_HARNESS_YET, SET_UP_HARNESSES, arrived_label,
};
use crate::routes::library::library_presenters::{
    GridNavigation, ResourceListPresentation, grid_navigation_index, resource_grid_row_count,
    resource_list_label,
};
use crate::routes::library::library_projection::{KindFilter, ResourceListView};
use crate::routes::library::library_route::project_library_route_resources;
use crate::routes::library::library_route::{LibraryCollectionView, LibraryRoute};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::library::library_status::{
    LibraryDataErrorBanner, RefreshFailureCopy, refresh_failure_copy,
};
use crate::routes::library::project_page_header::render_project_page_header;
use crate::routes::library::share_sheet_view::disclosure;
use crate::routes::library::tag_page_header::render_tag_page_header;
use crate::routes::paged_query_collection::{LOAD_FAILED_DESCRIPTION, TRY_AGAIN};
use crate::routes::resource_editor::state::ResourceEditorState;
use crate::routes::resources::selection::{ManySelection, SelectedResource, Selection};
use crate::routes::settings::help_presenters::{QUIT_UNEXPECTEDLY, REPORT_IT};
use crate::routes::settings::report_problem_sheet;
use crate::shell::project_menu::{selected_project_menu, selected_project_summary};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::ImportResource,
    actions::NewResource,
    actions::OpenSelectedResource,
    actions::SelectFirstResource,
    actions::SelectLastResource,
    actions::SelectNextResource,
    actions::SelectPreviousResource,
    actions::SelectResourceLeft,
    actions::SelectResourceRight,
    actions::{
        CloseResourceDetails, ExtendResourceSelectionDown, ExtendResourceSelectionUp,
        SelectAllResources, ToggleResourceSelected,
    },
    routes::library::library_route::RESOURCE_GRID_CONTEXT,
    routes::library::library_route::RESOURCE_LIST_CONTEXT,
    routes::resources::resource_route::should_render_resource_inspector,
};
use desktop_app::help::{CrashNotice, UncleanExit};
use desktop_app::library_status::LibraryDataErrorKind;
use desktop_app::navigation::Route;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_ui::primitives::button::{ButtonRole, button as app_button, icon_button, keyshortcut};
use desktop_ui::primitives::error_state::ErrorState;
use desktop_ui::primitives::hidden_heading::hidden_page_heading;
use desktop_ui::primitives::refresh_status::RefreshStatus;
use desktop_ui::primitives::window_drag::WindowDrag;
use desktop_ui::primitives::{empty_state::EmptyState, feedback::loading_panel};
use desktop_ui::tokens::LIBRARY_COMPACT_WIDTH;
use desktop_ui::tokens::RESOURCE_GRID_COLUMNS;
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, resource::ResourceKind};
use engine::{
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::ResourceFilterOperator,
};
use gpui::{
    App, Context, Entity, EventEmitter, Focusable as _, IntoElement, Role, ScrollStrategy,
    SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use runtime::harness_catalog::supports_kind as supports_resource_kind;

#[path = "resource_collection_rows.rs"]
mod rows;
#[path = "selection_tag_popover.rs"]
pub(crate) mod tag_popover;
#[path = "resource_collection_toolbar.rs"]
pub(crate) mod toolbar;

use toolbar::ResourceFilterProperty;

/// A Project page with nothing of its own.
pub(crate) const PROJECT_EMPTY_TITLE: &str = "Nothing just for this project yet";
pub(crate) const PROJECT_EMPTY_DESCRIPTION: &str =
    "Skills and agents saved in this repository's agent folders show here.";

/// A creation entry chosen from the collection's "New resource" menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CreateIntent {
    Resource(ResourceKind),
    Prompt,
    Context,
    Import,
}

/// A row-scoped action chosen from a Resource row or grid card's right-click context menu.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceRowAction {
    /// Open the Resource's details and enter inline Edit mode.
    Edit { resource_id: ResourceId },
    /// Copy the Resource's invocation command (`/kitling:<slug>` or `kitling:<slug>`).
    CopyInvocation {
        kind: ResourceKind,
        slug: domain::identifiers::ResourceSlug,
    },
    /// Turn the Resource off (or back on when `turn_on`).
    SetOff {
        target: crate::routes::resources::resource_route::turn_off::TurnOffTarget,
        turn_on: bool,
    },
    /// Open the tag picker for this specific Resource.
    Tag {
        resource_id: ResourceId,
        name: String,
    },
    /// Open the Share sheet for this Skill.
    Share(crate::routes::library::share_sheet::SharedSkill),
    /// Open this Resource's Version history.
    VersionHistory { resource_id: ResourceId },
    /// Reveal this Resource's local file or bundle folder in Finder.
    ShowInFinder {
        resource_id: ResourceId,
        origin_summary: Option<String>,
    },
    /// Open the Delete sheet for this Resource.
    Delete(SelectedResource),
}

/// User intent the collection cannot satisfy on its own. The Resources route applies paging,
/// clearing filters, and opening the selection; the shell applies selection and filter changes,
/// which navigation history records, and requests that open another route.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ResourceCollectionEvent {
    /// A row or card was activated with the pointer.
    Select {
        resource_id: ResourceId,
    },
    /// Keyboard navigation chose a target; `None` means the collection is empty.
    Navigate {
        resource_id: Option<ResourceId>,
        open_details: bool,
    },
    /// Enter on the focused collection.
    OpenSelected,
    KindFilter {
        filter: KindFilter,
        clear_harness: bool,
    },
    HarnessFilter {
        harness: Option<HarnessId>,
        reset_kind: bool,
    },
    RemoveHarnessFilter,
    /// Lists only the Resources needing attention, or every Resource again.
    AttentionFilter(bool),
    /// Lists only the Resources that are off, or every Resource again.
    OffFilter(bool),
    FilterOperator {
        property: ResourceFilterProperty,
        operator: ResourceFilterOperator,
    },
    ClearFilters,
    /// Sort or activity period changed; the current page must be re-requested.
    PageRequested,
    LoadMore,
    RetryResourcePage,
    Reload,
    ManageHarnesses,
    Create(CreateIntent),
    /// Selecting several Resources began: the details close, as no single one is selected.
    SelectingStarted,
    /// Delete on the selection bar: the selected Resources go to the Delete sheet.
    DeleteSelected,
    /// Turn off (or Turn on) on the selection bar: the selected Skills, Agents and Commands.
    TurnOffSelected,
    /// Filters › Tag: lists only one tag's Resources or the untagged ones, or every Resource
    /// again (its chip's remove).
    TagFilter(Option<engine::queries::ResourceTagFilter>),
    /// The Tag popover: gives `tag` (as typed) to every selected Resource, or takes it from
    /// them all when `add` is false.
    TagSelected {
        tag: String,
        add: bool,
    },
    /// A tag page's Turn off these N (or Turn on, or Turn off the other N).
    SwitchTag {
        turn_on: bool,
    },
    /// A tag page's More → Rename tag.
    RenameTag,
    /// A tag page's More → Remove tag.
    RemoveTag,
    /// A row-scoped action from a Resource row or grid card's right-click menu.
    RowAction(ResourceRowAction),
}

/// How the Library route arranges the collection and the detail pane.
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

fn window_is_compact(window: &Window) -> bool {
    window.viewport_size().width < px(LIBRARY_COMPACT_WIDTH)
}

/// The list row `offset` rows from the current one (the last or first with none).
fn list_step(offset: isize) -> impl FnOnce(Option<usize>, usize) -> usize {
    move |current, count| match (current, offset.is_negative()) {
        (Some(index), true) => index.saturating_sub(offset.unsigned_abs()),
        (Some(index), false) => index.saturating_add(offset.unsigned_abs()).min(count - 1),
        (None, true) => count - 1,
        (None, false) => 0,
    }
}

/// The grid card one step in `direction` from the current one.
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

/// Emits collection events from element callbacks without keeping the view alive.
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

/// The error state's title when the Library's items could not be read.
const ITEMS_LOAD_FAILED: &str = "Couldn’t load resources";
/// The error state's title, and its one line, once the Library stopped serving.
const LIBRARY_UNUSABLE: &str = "Kitling stopped using this Library";
const QUIT_AND_REOPEN: &str = "Quit and reopen Kitling.";
/// The status beside items a retry is refreshing.
const UPDATING: &str = "Updating";
/// Opens the list of AI harness folders a refresh couldn't read.
const UNREADABLE_FOLDERS_SHOW: &str = "Show folders";

/// What narrows a Library page that lists nothing, so its empty state names only that.
#[derive(Clone, Debug, Eq, PartialEq)]
enum NoResultsCriteria {
    /// A search, with its text.
    Search(String),
    /// A kind filter.
    Filters,
    /// A search and a kind filter.
    SearchAndFilters(String),
    /// The Off filter alone: nothing is off.
    NothingOff,
}

/// The empty state of the Off filter alone, and what Off is for.
const NOTHING_OFF_TITLE: &str = "Nothing is off";
const NOTHING_OFF_DESCRIPTION: &str =
    "A skill, agent or command you turn off stays here, and no AI harness loads it.";

impl NoResultsCriteria {
    /// `filtered`: any filter narrows the page; `only_off`: the Off filter alone does.
    fn new(query: &str, filtered: bool, only_off: bool) -> Self {
        let query = query.trim();
        match (query.is_empty(), filtered) {
            (false, false) => Self::Search(query.to_owned()),
            (false, true) => Self::SearchAndFilters(query.to_owned()),
            (true, _) if only_off => Self::NothingOff,
            (true, _) => Self::Filters,
        }
    }

    /// The empty state's description and its clear action's label.
    fn copy(&self) -> (String, &'static str) {
        match self {
            Self::Search(query) => (format!("No resources match “{query}”."), "Clear search"),
            Self::Filters => (
                "No resources match these filters.".to_owned(),
                "Clear filters",
            ),
            Self::NothingOff => (NOTHING_OFF_DESCRIPTION.to_owned(), "Clear filters"),
            Self::SearchAndFilters(query) => (
                format!("No resources match “{query}” with these filters."),
                "Clear search and filters",
            ),
        }
    }
}

/// Whether the Library holds nothing at all: no search, kind filter or other filter (`narrowed`:
/// a harness or the attention filter) narrows an empty page.
fn library_is_genuinely_empty(
    view: &ResourceListView,
    narrowed: bool,
    kind_filter: KindFilter,
    query: &str,
) -> bool {
    !view.loading
        && !narrowed
        && kind_filter == KindFilter::All
        && query.trim().is_empty()
        && view.total_count == 0
}

/// The "Refresh Library and harnesses status" icon control shared by Library surfaces.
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

pub(crate) struct ResourceCollectionView {
    library_route: Entity<LibraryRoute>,
    library: Entity<LibrarySessionController>,
    selection: Entity<Selection>,
    /// Read when a navigation key is pressed; the pane does not render the route or the editor.
    shell_state: Entity<ShellState>,
    /// The Resource editor's state, once the editor is first used.
    editor: Option<Entity<ResourceEditorState>>,
    /// The Library data failure and its retry progress across renders.
    data_error_banner: LibraryDataErrorBanner,
    /// The data error and refresh state last folded in. A change is folded in, not every
    /// render: a retry shows progress until the refresh it starts is seen to finish.
    banner_inputs: (Option<LibraryDataErrorKind>, bool),
    /// The presentation used by the latest render; keyboard navigation follows what is shown.
    presentation: ResourceListPresentation,
    /// Beside the details the filter field is an icon until it is opened.
    search_open: bool,
    /// The refresh bar lists the AI harness folders it couldn't read.
    unreadable_folders_open: bool,
    /// The filter bar meets the window's top edge, so its background drags the window.
    window_drag: WindowDrag,
    /// The line under the results header about AI harnesses: none gets the Library yet, or the
    /// first has just arrived.
    harness_line: HarnessLine,
    /// The selection bar's Tag popover, while open.
    tag_popover: Option<tag_popover::TagPopover>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ResourceCollectionEvent> for ResourceCollectionView {}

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
            subscriptions.push(cx.observe(&availability, |this, _, cx| {
                this.follow_harnesses(cx);
            }));
        }
        // The crash notice shows in this window until any window's is dismissed or reported.
        subscriptions
            .push(cx.observe_global::<desktop_app::help::CrashNotice>(|_, cx| cx.notify()));
        let mut view = Self {
            library_route,
            library,
            selection,
            shell_state,
            editor: None,
            data_error_banner: LibraryDataErrorBanner::default(),
            banner_inputs: (None, false),
            presentation: ResourceListPresentation::FullCanvas,
            search_open: false,
            unreadable_folders_open: false,
            window_drag: WindowDrag::default(),
            harness_line: HarnessLine::Hidden,
            tag_popover: None,
            _subscriptions: subscriptions,
        };
        view.follow_harnesses(cx);
        view
    }

    /// Follows a landed harness detection into the line about AI harnesses.
    fn follow_harnesses(&mut self, cx: &mut Context<Self>) {
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return;
        };
        if !supervisor
            .harness_availability()
            .read(cx)
            .detection_landed()
        {
            return;
        }
        let active = supervisor.active_harnesses(cx);
        let during_setup = self.shell_state.read(cx).route() == Route::Setup;
        let line = self.harness_line.follow(&active, during_setup);
        if line != self.harness_line {
            self.harness_line = line;
            cx.notify();
        }
    }

    /// The Library's notice slot under the results header, as `id`.
    fn notice_slot(
        id: &'static str,
        cx: &App,
    ) -> gpui_base::ObservedElement<gpui::Stateful<gpui::Div>> {
        h_flex()
            .id(id)
            .test_support()
            .role(Role::Status)
            .flex_wrap()
            .items_center()
            .gap_x_2()
            .gap_y_1()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().colors.list)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
    }

    /// "Kitling quit unexpectedly last time" with Report it (the Report a problem sheet with
    /// that session's log lines) and Dismiss; either ends it in every window.
    fn render_crash_line(&self, crash: UncleanExit, cx: &Context<Self>) -> gpui::AnyElement {
        let route = self.library_route.clone();
        Self::notice_slot("library-crash-line", cx)
            .aria_label(QUIT_UNEXPECTEDLY)
            .child(Icon::new(IconName::Info).size_4())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_color(cx.theme().foreground)
                    .child(QUIT_UNEXPECTEDLY),
            )
            .child(
                app_button("library-crash-report", ButtonRole::Neutral)
                    .xsmall()
                    .label(REPORT_IT)
                    .on_click(move |_, window, cx| {
                        let status = route.read(cx).model().library_status_read_model.clone();
                        report_problem_sheet::open(
                            status.as_deref(),
                            Some(crash.clone()),
                            window,
                            cx,
                        );
                        CrashNotice::dismiss(cx);
                    }),
            )
            .child(
                icon_button("library-crash-dismiss", "Dismiss", IconName::Close, cx)
                    .on_click(|_, _, cx| CrashNotice::dismiss(cx)),
            )
            .into_any_element()
    }

    /// The line under the results header: Kitling quit unexpectedly last time, while that
    /// notice waits; else the line about AI harnesses: none gets the Library yet, with the way
    /// to set one up, or the first arrived, until dismissed.
    fn render_harness_line(&self, cx: &Context<Self>) -> Option<gpui::AnyElement> {
        if let Some(crash) = CrashNotice::pending(cx) {
            return Some(self.render_crash_line(crash, cx));
        }
        let line = Self::notice_slot("library-harness-line", cx);
        match &self.harness_line {
            HarnessLine::Hidden => None,
            HarnessLine::NoneActive => Some(
                line.aria_label(NO_HARNESS_YET)
                    .child(Icon::new(IconName::Info).size_4())
                    .child(NO_HARNESS_YET)
                    .child("·")
                    .child(
                        // A link: it leads to Settings' Harnesses page.
                        Button::new("library-set-up-harnesses")
                            .link()
                            .small()
                            .label(SET_UP_HARNESSES)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ResourceCollectionEvent::ManageHarnesses);
                            })),
                    )
                    .into_any_element(),
            ),
            HarnessLine::Arrived(harnesses) => {
                let label = arrived_label(harnesses);
                let is_dark = cx.theme().mode.is_dark();
                Some(
                    line.aria_label(SharedString::from(label.clone()))
                        .children(
                            harnesses
                                .first()
                                .map(|harness| harness_icon(*harness, is_dark)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_color(cx.theme().foreground)
                                .child(label),
                        )
                        .child(
                            icon_button(
                                "library-harness-line-dismiss",
                                "Dismiss",
                                IconName::Close,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.harness_line = HarnessLine::Hidden;
                                cx.notify();
                            })),
                        )
                        .into_any_element(),
                )
            }
        }
    }

    /// Find (⌘F): opens the filter field when it is an icon and puts focus in it.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        let search = self.library_route.read(cx).model().search.clone();
        search.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(crate) fn set_editor(&mut self, editor: Entity<ResourceEditorState>) {
        self.editor = Some(editor);
    }

    /// Library keyboard navigation is available: the Library route shows and no editor is open.
    fn navigation_enabled(&self, cx: &App) -> bool {
        self.shell_state.read(cx).route().is_library()
            && self
                .editor
                .as_ref()
                .is_none_or(|editor| editor.read(cx).intent().is_none())
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.library_route.focus_handle(cx).focus(window, cx);
    }

    fn resource_list_view(&self, cx: &App) -> ResourceListView {
        project_library_route_resources(self.library_route.read(cx))
    }

    /// Scrolls `resource_id`'s row into view, as a list row and as a grid card, whichever the
    /// next render draws (opening the details turns a grid into a list).
    pub(crate) fn reveal(&self, resource_id: &ResourceId, cx: &mut Context<Self>) {
        let Some(index) = self.resource_list_view(cx).page.as_ref().and_then(|page| {
            page.entries
                .iter()
                .position(|entry| &entry.id == resource_id)
        }) else {
            return;
        };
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

    fn set_collection_view(&self, collection_view: LibraryCollectionView, cx: &mut Context<Self>) {
        self.library_route.update(cx, |route, cx| {
            if route.model().preferred_collection_view != collection_view {
                route.set_collection_view(collection_view);
                cx.notify();
            }
        });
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

    /// Selects a grid card and keeps its row in view in the grid's own scroll handle.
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

    /// The collection keeps keyboard focus on its container (one tab stop) and marks the
    /// selected item as the active descendant; the ring follows the selection only for keyboard
    /// focus.
    fn focus_ring(&self, window: &Window, cx: &App) -> bool {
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
        collection_view: LibraryCollectionView,
        cx: &mut Context<Self>,
    ) {
        if let Some((next, _)) = &target {
            self.scroll_to(*next, collection_view, cx);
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

    fn scroll_to(
        &self,
        index: usize,
        collection_view: LibraryCollectionView,
        cx: &mut Context<Self>,
    ) {
        let route = self.library_route.read(cx);
        match collection_view {
            LibraryCollectionView::List | LibraryCollectionView::CompactList => route
                .model()
                .resource_list_scroll
                .scroll_to_item(index, ScrollStrategy::Nearest),
            LibraryCollectionView::Grid => route
                .model()
                .resource_grid_scroll
                .scroll_to_item(index / RESOURCE_GRID_COLUMNS, ScrollStrategy::Nearest),
        }
        cx.notify();
    }

    /// The shown rows' Resources, in order.
    fn shown_ids(&self, cx: &App) -> Vec<ResourceId> {
        self.resource_list_view(cx)
            .page
            .as_ref()
            .map_or_else(Vec::new, |page| {
                page.entries.iter().map(|entry| entry.id.clone()).collect()
            })
    }

    /// What a Delete acts on, and whether it is off, for each shown row.
    fn shown_targets(&self, cx: &App) -> Vec<SelectedResource> {
        self.resource_list_view(cx)
            .page
            .as_ref()
            .map_or_else(Vec::new, |page| {
                page.entries
                    .iter()
                    .filter_map(SelectedResource::from_entry)
                    .collect()
            })
    }

    /// Starts selecting several with `many`: the details close and the list keeps focus.
    fn begin_selecting(&self, many: ManySelection, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.shown_targets(cx);
        self.selection
            .update(cx, |selection, cx| selection.begin_many(many, shown, cx));
        cx.emit(ResourceCollectionEvent::SelectingStarted);
        self.focus(window, cx);
    }

    fn update_many(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut ManySelection)) {
        let shown = self.shown_targets(cx);
        self.selection
            .update(cx, |selection, cx| selection.update_many(shown, cx, change));
    }

    /// The single selection as the start of a selection of several: selected when `keep`, and
    /// the anchor either way.
    fn many_from_single(&self, keep: bool, cx: &App) -> ManySelection {
        let single = self.selection.read(cx).selected_id().cloned();
        let ids = single.iter().filter(|_| keep).cloned().collect();
        ManySelection::new(ids, single)
    }

    /// Select on the toolbar: selecting starts with nothing selected.
    pub(super) fn start_selecting(&self, window: &mut Window, cx: &mut Context<Self>) {
        let many = self.many_from_single(false, cx);
        self.begin_selecting(many, window, cx);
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
    }

    /// Space: the keyboard's row in or out of the selection; on a single selection, selecting
    /// starts with it.
    fn toggle_selected(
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
        }
    }

    /// Shift+↑/↓: the range from the anchor follows the keyboard.
    fn extend_selection(&self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.navigation_enabled(cx) {
            return;
        }
        let grid = self.grid_is_active(cx);
        let target = if grid {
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
        let view = if grid {
            LibraryCollectionView::Grid
        } else {
            LibraryCollectionView::List
        };
        self.scroll_to(index, view, cx);
    }

    fn extend_selection_up(
        &mut self,
        _: &ExtendResourceSelectionUp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection(false, window, cx);
    }

    fn extend_selection_down(
        &mut self,
        _: &ExtendResourceSelectionDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection(true, window, cx);
    }

    /// ⌘A, or Select all on the bar: every shown row.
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
    fn escape(&mut self, _: &CloseResourceDetails, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.read(cx).many().is_some() {
            self.finish_selecting(window, cx);
        } else {
            cx.propagate();
        }
    }

    /// Whether the last render drew the grid, so the arrow keys move by its columns.
    fn grid_is_active(&self, cx: &App) -> bool {
        self.presentation.collection_view(
            self.library_route
                .read(cx)
                .model()
                .preferred_collection_view,
        ) == LibraryCollectionView::Grid
    }

    fn select_by_offset(&self, offset: isize, window: &Window, cx: &mut Context<Self>) {
        let target = self.navigation_target(cx, list_step(offset));
        self.navigate(
            target,
            !window_is_compact(window),
            LibraryCollectionView::List,
            cx,
        );
    }

    fn select_in_grid(&self, direction: GridNavigation, cx: &mut Context<Self>) {
        let target = self.navigation_target(cx, grid_step(direction));
        self.navigate(target, false, LibraryCollectionView::Grid, cx);
    }

    fn select_previous(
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

    fn select_next(&mut self, _: &SelectNextResource, window: &mut Window, cx: &mut Context<Self>) {
        if !self.navigation_enabled(cx) {
            return;
        }
        if self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Down, cx);
        } else {
            self.select_by_offset(1, window, cx);
        }
    }

    /// Home and End: the first or last Resource, in any layout.
    fn select_end(&self, last: bool, window: &Window, cx: &mut Context<Self>) {
        if !self.navigation_enabled(cx) {
            return;
        }
        let target = self.navigation_target(cx, |_, count| if last { count - 1 } else { 0 });
        if self.grid_is_active(cx) {
            self.navigate(target, false, LibraryCollectionView::Grid, cx);
        } else {
            self.navigate(
                target,
                !window_is_compact(window),
                LibraryCollectionView::List,
                cx,
            );
        }
    }

    fn select_first(
        &mut self,
        _: &SelectFirstResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_end(false, window, cx);
    }

    fn select_last(&mut self, _: &SelectLastResource, window: &mut Window, cx: &mut Context<Self>) {
        self.select_end(true, window, cx);
    }

    fn select_left(&mut self, _: &SelectResourceLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.navigation_enabled(cx) && self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Left, cx);
        }
    }

    fn select_right(&mut self, _: &SelectResourceRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.navigation_enabled(cx) && self.grid_is_active(cx) {
            self.select_in_grid(GridNavigation::Right, cx);
        }
    }

    fn render_add_resource_button(
        id: &'static str,
        harness: Option<HarnessId>,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let trigger = app_button(id, ButtonRole::Primary)
            .label("New resource")
            .icon(IconName::Plus)
            .dropdown_caret(true);
        let emit = CollectionEmitter::new(cx);
        trigger
            .dropdown_menu(move |menu, _window, _cx| {
                let create = |emit: &CollectionEmitter, intent| {
                    let emit = emit.clone();
                    move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
                        emit.emit(ResourceCollectionEvent::Create(intent), cx);
                    }
                };
                let menu = [
                    ("New skill", ResourceKind::Skill),
                    ("New agent", ResourceKind::Agent),
                    ("New command", ResourceKind::Command),
                    ("New instruction", ResourceKind::Instruction),
                ]
                .into_iter()
                .filter(|(_, kind)| {
                    if *kind == ResourceKind::Instruction {
                        harness.is_some_and(|harness| supports_resource_kind(harness, *kind))
                    } else {
                        harness.is_none_or(|harness| supports_resource_kind(harness, *kind))
                    }
                })
                .fold(menu, |menu, (label, kind)| {
                    menu.item(
                        PopupMenuItem::new(label)
                            .icon(resource_kind_icon(kind))
                            .on_click(create(&emit, CreateIntent::Resource(kind))),
                    )
                })
                .item(PopupMenuItem::separator());
                let menu = menu.when(harness.is_none(), |menu| {
                    menu.item(
                        PopupMenuItem::new("New prompt")
                            .on_click(create(&emit, CreateIntent::Prompt)),
                    )
                    .item(
                        PopupMenuItem::new("New context")
                            .on_click(create(&emit, CreateIntent::Context)),
                    )
                    .item(PopupMenuItem::separator())
                });
                menu.item(
                    PopupMenuItem::new("Import file").on_click(create(&emit, CreateIntent::Import)),
                )
            })
            .into_any_element()
    }

    /// Asks again for what failed: the failed page, or else the whole Library.
    fn retry_library_data(&mut self, cx: &mut Context<Self>) {
        let page_failed = self
            .library_route
            .read(cx)
            .resource_page_failure()
            .is_some();
        self.data_error_banner.retry();
        cx.notify();
        cx.emit(if page_failed {
            ResourceCollectionEvent::RetryResourcePage
        } else {
            ResourceCollectionEvent::Reload
        });
    }

    /// A Library data failure with no items shown, in place of the list: the Library stopped
    /// serving, with nothing to try again, or the items could not be read, with a retry.
    fn render_load_failed(kind: LibraryDataErrorKind, cx: &Context<Self>) -> gpui::AnyElement {
        if kind == LibraryDataErrorKind::Unusable {
            // Trying again can only fail the same way once the Library is unusable.
            return ErrorState::new("resources-unusable", LIBRARY_UNUSABLE, QUIT_AND_REOPEN)
                .into_any_element();
        }
        ErrorState::new(
            "resources-load-error",
            ITEMS_LOAD_FAILED,
            LOAD_FAILED_DESCRIPTION,
        )
        .action(
            app_button("resources-retry", ButtonRole::Neutral)
                .label(TRY_AGAIN)
                .on_click(cx.listener(|this, _, _, cx| this.retry_library_data(cx))),
        )
        .into_any_element()
    }

    /// A Library data failure, or its retry, above items already shown, which stay. Several
    /// unreadable AI harness folders are listed behind a disclosure.
    fn render_refresh_status(
        &self,
        retrying: bool,
        copy: RefreshFailureCopy,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        if retrying {
            return div()
                .px_4()
                .py_2()
                .child(RefreshStatus::updating("resources-updating", UPDATING))
                .into_any_element();
        }
        let open = self.unreadable_folders_open;
        let entity = cx.entity().downgrade();
        v_flex()
            .px_4()
            .py_2()
            .gap_1()
            .child(RefreshStatus::failed(
                "resources-refresh-failed",
                copy.message,
                Button::new("resources-refresh-retry")
                    .label(TRY_AGAIN)
                    .on_click(cx.listener(|this, _, _, cx| this.retry_library_data(cx))),
            ))
            .when(!copy.folders.is_empty(), |this| {
                this.child(disclosure(
                    "resources-unreadable-folders-toggle",
                    UNREADABLE_FOLDERS_SHOW.to_owned(),
                    open,
                    move |_, _, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.unreadable_folders_open = !this.unreadable_folders_open;
                            cx.notify();
                        });
                    },
                    cx,
                ))
                .when(open, |this| {
                    this.child(
                        v_flex()
                            .id("resources-unreadable-folders")
                            .test_support()
                            .role(Role::List)
                            .pl_4()
                            .gap_0p5()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .children(copy.folders.into_iter().enumerate().map(
                                |(index, folder)| {
                                    let folder = SharedString::from(folder);
                                    div()
                                        .id(("resources-unreadable-folder", index))
                                        .test_support()
                                        .role(Role::ListItem)
                                        .aria_label(folder.clone())
                                        .child(folder)
                                },
                            )),
                    )
                })
            })
            .into_any_element()
    }

    fn render_empty_state(
        library_is_empty: bool,
        on_project_page: bool,
        harness: Option<HarnessId>,
        criteria: &NoResultsCriteria,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let (description, clear_label) = criteria.copy();
        // A Project page with nothing of its own: its header already says everything in All
        // resources works there, so the empty state says only where its own files come from.
        if on_project_page && library_is_empty {
            return EmptyState::new(
                "resource-empty-state",
                PROJECT_EMPTY_TITLE,
                PROJECT_EMPTY_DESCRIPTION,
            )
            .into_any_element();
        }
        let (empty_title, empty_description) = match harness {
            Some(harness) => (
                format!(
                    "Nothing is available in {} yet",
                    runtime::harness_catalog::display_name(harness)
                ),
                "Create or update an item in your Library to make it available here.".to_owned(),
            ),
            None if library_is_empty => (
                "Your Library is empty".to_owned(),
                "Create a skill, agent, command, or import an existing file.".to_owned(),
            ),
            None if *criteria == NoResultsCriteria::NothingOff => {
                (NOTHING_OFF_TITLE.to_owned(), description)
            }
            None => ("No resources found".to_owned(), description),
        };
        let mut actions = h_flex().gap_2();
        if !library_is_empty {
            actions = actions.child(
                app_button("clear-library-filters", ButtonRole::Neutral)
                    .label(clear_label)
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ResourceCollectionEvent::ClearFilters);
                    })),
            );
        }
        // An empty Library, or a harness with nothing in it, leads to creating something.
        if library_is_empty || harness.is_some() {
            actions = actions.child(Self::render_add_resource_button(
                "empty-add-resource",
                harness,
                cx,
            ));
        }
        EmptyState::new("resource-empty-state", empty_title, empty_description)
            .action(actions)
            .into_any_element()
    }

    #[allow(clippy::too_many_lines)]
    fn render_collection(
        &self,
        presentation: ResourceListPresentation,
        view: &ResourceListView,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let visible_count = view.visible_count();
        let route = self.library_route.read(cx);
        let collection_view = presentation.collection_view(route.model().preferred_collection_view);
        let harness = route.model().harness_filter;
        let needs_attention = route.model().needs_attention;
        let only_off = route.model().only_off;
        // Filters › Tag narrows the page; a tag's page is the page itself.
        let tag_chip = route.model().tag_filter.is_some() && !route.model().tag_page;
        // `total_count` belongs to the active indexed query. Treating a zero-result search or
        // kind filter as an empty Library gives the wrong guidance and hides the recovery action.
        let library_is_empty = library_is_genuinely_empty(
            view,
            harness.is_some() || needs_attention || only_off || route.model().tag_filter.is_some(),
            route.model().kind_filter,
            route.model().search.read(cx).value().as_ref(),
        );
        let other_filters = route.model().kind_filter != KindFilter::All
            || harness.is_some()
            || needs_attention
            || tag_chip;
        let no_results_criteria = NoResultsCriteria::new(
            route.model().search.read(cx).value().as_ref(),
            other_filters || only_off,
            only_off && !other_filters,
        );
        let resource_grid_rows = resource_grid_row_count(visible_count);
        let list_label = harness.map_or_else(
            || resource_list_label("Library", visible_count),
            |harness| {
                resource_list_label(
                    &toolbar::harness_filter_label(Some(harness), route.model().harness_operator),
                    visible_count,
                )
            },
        );
        let project_page = selected_project_summary(
            &route.model().workspace_selection,
            route.model().library_status_read_model.as_deref(),
        )
        .map(|project| {
            let menu = selected_project_menu(
                &route.model().workspace_selection,
                route.model().library_status_read_model.as_deref(),
            );
            render_project_page_header(project, menu, cx)
        });
        let on_project_page = project_page.is_some();
        let tag_page = route.tag_page().and_then(|tag| {
            let summary = route
                .model()
                .library_status_read_model
                .as_deref()?
                .tags
                .iter()
                .find(|summary| summary.name == tag)?;
            let busy = summary
                .switchable
                .iter()
                .any(|member| route.resource_mutation_pending(&member.resource_id));
            Some(render_tag_page_header(summary, busy, cx.weak_entity(), cx))
        });
        let page_header = project_page.or(tag_page);
        let library = self.library.read(cx);
        // Items already shown stay through a failed refresh; before the first page there are
        // none to keep.
        let items_shown = library.session().has_received_initial_resource_page();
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
        let page_has_more = loaded_page_count < view.total_count;
        div()
            .id("resource-library")
            .role(Role::Main)
            .aria_label("Resources")
            // A Project's or a tag's page is headed by its name; the Library by a hidden heading.
            .when(page_header.is_none(), |this| {
                this.child(hidden_page_heading("resources-page-heading", "Resources"))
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
                                    (load_failed.is_none() && !initial_page_loading)
                                        .then_some(view.total_count),
                                    library_is_empty,
                                    rows_shown,
                                    cx,
                                ),
                            )
                        }
                    })),
            )
            .when_some(page_header, ParentElement::child)
            .children(self.render_harness_line(cx))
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
                    .when(collection_view == LibraryCollectionView::Grid, |this| {
                        this.role(Role::Grid)
                            .key_context(RESOURCE_GRID_CONTEXT)
                            .aria_row_count(resource_grid_rows)
                            .aria_column_count(RESOURCE_GRID_COLUMNS)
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
                        this.child(
                            loading_panel(
                                "resource-library-loading",
                                library.sync_status_label(cx),
                                cx,
                            )
                            .flex_1(),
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
                                library_is_empty,
                                on_project_page,
                                harness,
                                &no_results_criteria,
                                cx,
                            ))
                        },
                    )
                    .when(rows_shown && collection_view.is_list(), |this| {
                        this.child(self.render_list_rows(visible_count, view, cx))
                    })
                    .when(
                        rows_shown && collection_view == LibraryCollectionView::Grid,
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
                        .p_3()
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
        self.render_collection(presentation, &view, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::toolbar::harness_filter_label;
    use super::*;
    use crate::routes::library::library_presenters::{resource_count_label, resource_list_label};

    #[test]
    fn harness_filter_label_explains_the_active_availability_lens() {
        assert_eq!(
            harness_filter_label(None, ResourceFilterOperator::Is),
            "Available in: All"
        );
        assert_eq!(
            harness_filter_label(Some(HarnessId::Codex), ResourceFilterOperator::Is),
            "Available in: Codex"
        );
    }

    /// A page that lists nothing names only what narrowed it, and clears only that. The Off
    /// filter alone says nothing is off.
    #[test]
    fn no_results_copy_names_only_the_active_criteria() {
        assert_eq!(
            NoResultsCriteria::new(" zzz ", false, false).copy(),
            ("No resources match “zzz”.".to_owned(), "Clear search")
        );
        assert_eq!(
            NoResultsCriteria::new("", true, false).copy(),
            (
                "No resources match these filters.".to_owned(),
                "Clear filters"
            )
        );
        assert_eq!(
            NoResultsCriteria::new("zzz", true, false).copy(),
            (
                "No resources match “zzz” with these filters.".to_owned(),
                "Clear search and filters"
            )
        );
        assert_eq!(
            NoResultsCriteria::new("", true, true).copy(),
            (
                "A skill, agent or command you turn off stays here, and no AI harness loads it."
                    .to_owned(),
                "Clear filters"
            )
        );
        assert_eq!(
            NoResultsCriteria::new("zzz", true, true),
            NoResultsCriteria::SearchAndFilters("zzz".to_owned()),
            "a search with the Off filter names the search"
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

    #[test]
    fn only_an_unfiltered_root_query_represents_an_empty_library() {
        let empty = ResourceListView::default();
        assert!(library_is_genuinely_empty(
            &empty,
            false,
            KindFilter::All,
            ""
        ));
        assert!(!library_is_genuinely_empty(
            &empty,
            false,
            KindFilter::All,
            "missing"
        ));
        assert!(!library_is_genuinely_empty(
            &empty,
            false,
            KindFilter::Skill,
            ""
        ));
        assert!(!library_is_genuinely_empty(
            &empty,
            true,
            KindFilter::All,
            ""
        ));

        let loading = ResourceListView {
            loading: true,
            ..ResourceListView::default()
        };
        assert!(!library_is_genuinely_empty(
            &loading,
            false,
            KindFilter::All,
            ""
        ));
    }

    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use desktop_app::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
    use engine::commands::OperationKind;
    use std::time::Duration;

    /// Makes the Library's Resource page reads answer `answer` from now on, as a verify
    /// scenario does.
    fn fault_pages(answer: FaultAnswer, times: Option<u32>, cx: &mut gpui::VisualTestContext) {
        let fault = ReadFault::new(OperationKind::ReadResourcePage, answer);
        let fault = match times {
            Some(times) => fault.times(times),
            None => fault,
        };
        cx.update(|_, cx| VerifyFaults::install(cx, &[fault]));
    }

    /// A Library holding one Skill, "Review", opened on the Resources route with `faults`
    /// already answering its page reads.
    fn open_resources<'a>(
        faults: &[ReadFault],
        cx: &'a mut gpui::TestAppContext,
    ) -> (
        TempLibrary,
        Entity<crate::shell::desktop_shell::KitlingDesktop>,
        &'a mut gpui::VisualTestContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("skill: {error}"));
        cx.update(|cx| VerifyFaults::install(cx, faults));
        let (shell, cx) = open_library(cx, &library);
        (library, shell, cx)
    }

    fn page_fault(answer: FaultAnswer) -> ReadFault {
        ReadFault::new(OperationKind::ReadResourcePage, answer)
    }

    fn drawn(id: &'static str, cx: &mut gpui::VisualTestContext) -> bool {
        let id = gpui::ElementId::from(id);
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| node.path().last() == Some(&id))
        })
    }

    /// Whether the "Review" row (or card) is drawn.
    fn review_drawn(cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| {
                    node.label()
                        .is_some_and(|label| label.starts_with("Review, Skill"))
                })
        })
    }

    fn click(id: &'static str, cx: &mut gpui::VisualTestContext) {
        let center = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            desktop_ui::rendered_node(window, id).bounds().center()
        });
        cx.simulate_click(center, gpui::Modifiers::default());
    }

    /// Re-reads the shown page, as a change in the Library does.
    fn invalidate_pages(
        shell: &Entity<crate::shell::desktop_shell::KitlingDesktop>,
        cx: &mut gpui::VisualTestContext,
    ) {
        let library = shell.read_with(cx, |shell, cx| {
            shell.library.read(cx).session().subscription().map_or_else(
                || panic!("the Library is attached"),
                |subscription| subscription.library_id().clone(),
            )
        });
        cx.update(|_, cx| {
            cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
                .handle()
                .invalidate_resource_queries_for_test(&library, true);
        });
        settle_library(cx);
    }

    /// The first page fails with nothing loaded: the error and its retry, never an empty
    /// Library and never the danger banner.
    #[gpui::test]
    fn a_first_load_failure_is_never_an_empty_state(cx: &mut gpui::TestAppContext) {
        let (_library, _, cx) = open_resources(&[page_fault(FaultAnswer::Fail)], cx);
        assert!(
            !drawn("resource-empty-state", cx),
            "a failed read is not empty"
        );
        cx.update(|window, _| {
            let error = desktop_ui::rendered_node(window, "resources-load-error");
            assert_eq!(error.role(), Some(Role::Alert));
            assert_eq!(
                error.label(),
                Some("Couldn’t load resources. Nothing in your Library changed.")
            );
            let retry = desktop_ui::rendered_node(window, "resources-retry");
            assert_eq!(retry.role(), Some(Role::Button));
            assert_eq!(retry.label(), Some("Try again"));
        });
    }

    /// Try again clears the error at once and shows the read running.
    #[gpui::test]
    fn retrying_the_resources_clears_the_error(cx: &mut gpui::TestAppContext) {
        let (_library, _, cx) = open_resources(&[page_fault(FaultAnswer::Fail)], cx);
        assert!(drawn("resources-load-error", cx));
        fault_pages(FaultAnswer::Hold, None, cx);
        click("resources-retry", cx);
        settle_library(cx);
        assert!(
            !drawn("resources-load-error", cx),
            "retrying clears the error"
        );
        assert!(
            drawn("resource-library-loading", cx),
            "and shows the read running"
        );
    }

    /// A re-read that fails keeps the rows and says so above them, with a retry; no alert.
    #[gpui::test]
    fn a_failed_refresh_keeps_the_resources(cx: &mut gpui::TestAppContext) {
        let (_library, shell, cx) = open_resources(&[], cx);
        assert!(review_drawn(cx));
        fault_pages(FaultAnswer::Fail, None, cx);
        invalidate_pages(&shell, cx);
        assert!(review_drawn(cx), "the rows stay");
        assert!(!drawn("resources-load-error", cx), "no full-page error");
        cx.update(|window, _| {
            let status = desktop_ui::rendered_node(window, "resources-refresh-failed");
            assert_eq!(status.role(), Some(Role::Status));
            assert_eq!(status.label(), Some("Couldn’t refresh"));
            assert_eq!(
                desktop_ui::rendered_node(window, "resources-refresh-retry").label(),
                Some("Try again")
            );
        });
    }

    /// Nothing that says the read failed, or that the Library is empty, is drawn.
    fn assert_quiet(cx: &mut gpui::VisualTestContext, step: usize) {
        for id in [
            "resources-load-error",
            "resources-refresh-failed",
            "library-data-error",
            "resource-empty-state",
        ] {
            assert!(!drawn(id, cx), "{id} drawn at step {step}");
        }
    }

    /// A busy Library is retried quietly, with a growing pause, until the page loads; nothing
    /// says it failed, or that the Library is empty, while it does.
    #[gpui::test]
    fn busy_resources_are_retried_quietly_until_they_load(cx: &mut gpui::TestAppContext) {
        let (_library, _, cx) = open_resources(&[page_fault(FaultAnswer::Busy).times(2)], cx);
        for step in 0..20 {
            assert_quiet(cx, step);
            cx.executor().advance_clock(Duration::from_millis(100));
            settle_library(cx);
        }
        assert!(review_drawn(cx), "the page loads");
    }

    /// A Library still busy after every quiet retry is a failure after all, with Try again.
    #[gpui::test]
    fn resources_busy_past_every_retry_become_an_error(cx: &mut gpui::TestAppContext) {
        let (_library, _, cx) = open_resources(&[page_fault(FaultAnswer::Busy)], cx);
        for _ in 0..6 {
            cx.executor().advance_clock(Duration::from_secs(5));
            settle_library(cx);
        }
        assert!(drawn("resources-load-error", cx));
        assert!(drawn("resources-retry", cx));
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
