//! Render composition and title-bar controls for the Kitling desktop shell.

use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::editor_controller::ResourceEditorController;
use crate::routes::resources::resource_route::ResourceRoute;
use crate::shell::desktop_shell::{KitlingDesktop, MutationState};
use crate::shell::layout::{DesktopShellOptions, desktop_shell};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::AddFromGit, actions::CancelEditor, actions::CheckSourcesForUpdates,
    actions::ChooseProjectFolder, actions::ClearLibraryFilters, actions::DeleteResource,
    actions::EditResource, actions::FocusSearch, actions::ImportResource, actions::MinimizeWindow,
    actions::NavigateBack, actions::NavigateForward, actions::NewAgent, actions::NewCommand,
    actions::NewContext, actions::NewPrompt, actions::NewResource, actions::OfferTeamPlugins,
    actions::OpenGlobalSearch, actions::RefreshStatus, actions::RemoveSelectedProject,
    actions::RetrySetup, actions::ReviewProjectTrust, actions::SaveResource, actions::ToggleFps,
    actions::ToggleSidebar, actions::ZoomWindow,
};
use desktop_app::navigation::Route;
use desktop_ui::primitives::button::{icon_button, keyshortcut};
use desktop_ui::primitives::cached_view::cached_unless_a11y;
use desktop_ui::tokens::{SIDEBAR_MEASUREMENTS, WINDOW_TOOLBAR_HEIGHT};
use domain::resource::ResourceKind;
use gpui::{
    App, Context, Div, Entity, ExternalPaths, FocusHandle, Focusable as _, IntoElement,
    MouseButton, Role, Stateful, StyleRefinement, Subscription, Window, div, prelude::*, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, TitleBar, h_flex, progress::Progress,
};
#[cfg(feature = "dev-fps")]
use gpui_fps::{FpsMonitor, FpsOverlay};

#[cfg(feature = "dev-fps")]
mod fps_budget {
    use gpui::{App, Window};
    use std::time::Duration;

    const FALLBACK_REFRESH_RATE_HZ: f64 = 120.;
    pub(super) const RESOURCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(2);

    pub(super) fn for_window(window: &Window, cx: &App) -> Duration {
        let refresh_rate_hz = window
            .display(cx)
            .and_then(|display| refresh_rate_hz(u64::from(display.id())));
        for_refresh_rate(refresh_rate_hz)
    }

    fn for_refresh_rate(refresh_rate_hz: Option<f64>) -> Duration {
        let refresh_rate_hz = refresh_rate_hz
            .filter(|refresh_rate_hz| refresh_rate_hz.is_finite() && *refresh_rate_hz > 0.)
            .unwrap_or(FALLBACK_REFRESH_RATE_HZ);

        Duration::from_secs_f64(1. / refresh_rate_hz)
    }

    fn refresh_rate_hz(display_id: u64) -> Option<f64> {
        let display_id = u32::try_from(display_id).ok()?;
        core_graphics::display::CGDisplay::new(display_id)
            .display_mode()
            .map(|mode| mode.refresh_rate())
    }

    #[cfg(test)]
    mod tests {
        use super::{FALLBACK_REFRESH_RATE_HZ, for_refresh_rate};
        use std::time::Duration;

        #[test]
        fn unknown_or_invalid_refresh_rates_use_the_120_hz_fallback() {
            for refresh_rate_hz in [None, Some(0.), Some(-1.), Some(f64::NAN)] {
                assert_eq!(
                    for_refresh_rate(refresh_rate_hz),
                    for_refresh_rate(Some(FALLBACK_REFRESH_RATE_HZ))
                );
            }
        }

        #[test]
        fn display_refresh_rate_becomes_frame_budget() {
            assert_eq!(
                for_refresh_rate(Some(60.)),
                Duration::from_nanos(16_666_667)
            );
            assert_eq!(
                for_refresh_rate(Some(144.)),
                Duration::from_nanos(6_944_444)
            );
        }
    }
}

/// The titlebar controls: the sidebar toggle, Back and Forward, the create action, and search.
/// The shell places this view, cached, in the sidebar's strip while the sidebar is shown and in
/// the content titlebar once it is hidden. It observes the shell state it shows, so it
/// re-renders only when that changes. Its buttons dispatch the shell's actions on the shell
/// root's focus handle, so a click reaches the shell's handlers whatever holds focus.
pub(crate) struct TitlebarControlsView {
    shell_state: Entity<ShellState>,
    _subscriptions: [Subscription; 1],
}

impl TitlebarControlsView {
    pub(crate) fn new(shell_state: Entity<ShellState>, cx: &mut Context<Self>) -> Self {
        // The shell state also notifies on every history step; only these facts are shown.
        let facts = |state: &ShellState| {
            let history = state.history();
            (
                state.route(),
                state.sidebar_collapsed(),
                history.can_go_back(),
                history.can_go_forward(),
            )
        };
        let mut shown = facts(shell_state.read(cx));
        let subscriptions = [cx.observe(&shell_state, move |_, state, cx| {
            let current = facts(state.read(cx));
            if current != shown {
                shown = current;
                cx.notify();
            }
        })];
        Self {
            shell_state,
            _subscriptions: subscriptions,
        }
    }

    fn root_focus(&self, cx: &App) -> FocusHandle {
        self.shell_state.read(cx).root_focus().clone()
    }

    fn render_navigation_controls(&self, cx: &App) -> gpui::AnyElement {
        let history = self.shell_state.read(cx).history();
        let back_focus = self.root_focus(cx);
        let forward_focus = back_focus.clone();
        let back = icon_button("navigate-back", "Back", IconName::ArrowLeft, cx)
            .disabled(!history.can_go_back())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                back_focus.dispatch_action(&NavigateBack, window, cx);
            })
            .when_some(
                keyshortcut(&NavigateBack, "Kitling", cx),
                gpui::StatefulInteractiveElement::aria_keyshortcuts,
            );

        let forward = icon_button("navigate-forward", "Forward", IconName::ArrowRight, cx)
            .disabled(!history.can_go_forward())
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                forward_focus.dispatch_action(&NavigateForward, window, cx);
            })
            .when_some(
                keyshortcut(&NavigateForward, "Kitling", cx),
                gpui::StatefulInteractiveElement::aria_keyshortcuts,
            );

        h_flex()
            .id("titlebar-navigation")
            .h(px(WINDOW_TOOLBAR_HEIGHT))
            .items_center()
            .gap(SIDEBAR_MEASUREMENTS.titlebar_control_gap_pixels())
            .flex_none()
            .child(back)
            .child(forward)
            .into_any_element()
    }

    fn render_search_action(root_focus: FocusHandle, cx: &App) -> gpui::AnyElement {
        icon_button("titlebar-search", "Search Library", IconName::Search, cx)
            .when_some(
                keyshortcut(&OpenGlobalSearch, "Kitling", cx),
                gpui::StatefulInteractiveElement::aria_keyshortcuts,
            )
            .tooltip_with_action("Search Library", &OpenGlobalSearch, Some("Kitling"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                root_focus.dispatch_action(&OpenGlobalSearch, window, cx);
            })
            .into_any_element()
    }

    fn render_create_action(route: Route, root_focus: FocusHandle, cx: &App) -> gpui::AnyElement {
        let label = match route {
            Route::Prompts => "New prompt",
            Route::Contexts => "New context",
            _ => "New resource",
        };
        icon_button(
            "titlebar-create-resource",
            label,
            Icon::empty().path("ui/compose.svg"),
            cx,
        )
        .when_some(
            keyshortcut(&NewResource, "Kitling", cx),
            gpui::StatefulInteractiveElement::aria_keyshortcuts,
        )
        .tooltip_with_action(label, &NewResource, Some("Kitling"))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            root_focus.dispatch_action(&NewResource, window, cx);
        })
        .into_any_element()
    }
}

impl Render for TitlebarControlsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (route, collapsed) = {
            let state = self.shell_state.read(cx);
            (state.route(), state.sidebar_collapsed())
        };
        // Every titlebar control sits in one row beside the traffic lights. The rest of the
        // titlebar stays a window-drag area.
        let bar = h_flex()
            .id("titlebar-controls")
            .size_full()
            .items_center()
            .gap(SIDEBAR_MEASUREMENTS.titlebar_group_gap_pixels());
        // Settings' sidebar does not collapse and Settings has nothing to create or search.
        if route == Route::Settings {
            return bar
                .child(self.render_navigation_controls(cx))
                .into_any_element();
        }
        bar.child(sidebar_toggle(collapsed, self.root_focus(cx), cx))
            .child(self.render_navigation_controls(cx))
            .child(
                h_flex()
                    .id("titlebar-actions")
                    .items_center()
                    .gap(SIDEBAR_MEASUREMENTS.titlebar_control_gap_pixels())
                    .flex_none()
                    .child(Self::render_create_action(route, self.root_focus(cx), cx))
                    .child(Self::render_search_action(self.root_focus(cx), cx)),
            )
            .into_any_element()
    }
}

/// Shows or hides the primary sidebar through the shell root, so a click reaches the shell's
/// handler whatever holds focus.
pub(crate) fn sidebar_toggle(
    collapsed: bool,
    root_focus: FocusHandle,
    cx: &App,
) -> gpui::AnyElement {
    icon_button(
        "toggle-primary-sidebar",
        if collapsed {
            "Expand sidebar"
        } else {
            "Collapse sidebar"
        },
        if collapsed {
            IconName::PanelLeftOpen
        } else {
            IconName::PanelLeftClose
        },
        cx,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .on_click(move |_, window, cx| {
        root_focus.dispatch_action(&ToggleSidebar, window, cx);
    })
    .into_any_element()
}

/// The mutation progress bar above the shell, while a mutation runs or a change to Resources is
/// being written (its result already shows). The app frame hosts it beside the shell rather
/// than inside it: GPUI re-renders every ancestor of a notifying view, so the bar's animation
/// frames would otherwise re-render the whole shell.
pub(crate) struct MutationProgressView {
    mutation_state: Entity<MutationState>,
    library_route: Entity<crate::routes::library::library_route::LibraryRoute>,
    /// Setup has no progress bar; the view reads the route from here.
    shell_state: Entity<ShellState>,
    _subscriptions: Vec<Subscription>,
}

impl MutationProgressView {
    pub(crate) fn new(
        mutation_state: &Entity<MutationState>,
        library_route: &Entity<crate::routes::library::library_route::LibraryRoute>,
        shell_state: Entity<ShellState>,
        cx: &mut Context<Self>,
    ) -> Self {
        // `MutationState` notifies only when its busy flag changes, and the Library route's
        // changes are followed only for whether one is being written. The shell state notifies
        // on every route, sidebar, and history change; the bar reads only whether Setup shows.
        let mut on_setup = shell_state.read(cx).route() == Route::Setup;
        let mut writing = library_route.read(cx).resource_changes_writing();
        let subscriptions = vec![
            cx.observe(mutation_state, |_, _, cx| cx.notify()),
            cx.observe(library_route, move |_, route, cx| {
                let current = route.read(cx).resource_changes_writing();
                if current != writing {
                    writing = current;
                    cx.notify();
                }
            }),
            cx.observe(&shell_state, move |_, state, cx| {
                let current = state.read(cx).route() == Route::Setup;
                if current != on_setup {
                    on_setup = current;
                    cx.notify();
                }
            }),
        ];
        Self {
            mutation_state: mutation_state.clone(),
            library_route: library_route.clone(),
            shell_state,
            _subscriptions: subscriptions,
        }
    }
}

impl Render for MutationProgressView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !(self.mutation_state.read(cx).is_busy()
            || self.library_route.read(cx).resource_changes_writing())
            || self.shell_state.read(cx).route() == Route::Setup
        {
            return div().into_any_element();
        }
        // An overlay over the top edge, so showing it never moves the shell's panes: a cached
        // view whose bounds change re-renders.
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .debug_selector(|| "mutation-progress".to_owned())
            .child(Progress::new("mutation-progress").loading(true).h(px(3.)))
            .into_any_element()
    }
}

impl KitlingDesktop {
    #[cfg(feature = "dev-fps")]
    pub(crate) fn toggle_fps(
        &mut self,
        _: &ToggleFps,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let frame_budget = fps_budget::for_window(window, cx);
        self.fps_monitor = self.fps_monitor.is_none().then(|| {
            cx.new(|cx| {
                // Keep CPU/MEM readouts: gpui-fps samples them in a
                // background task every two seconds, causing bounded HUD
                // observation redraws without forcing animation frames.
                // gpui-fps observes naturally invalidated frames and never
                // drives the frame loop, so the HUD stays stale while idle.
                FpsMonitor::new(window, cx)
                    // Use the current display's refresh interval, falling
                    // back to 120 Hz when the platform cannot report one.
                    .frame_budget(frame_budget)
                    // Keep CPU/MEM readouts, but bound process-table walks and
                    // HUD-only redraws to once every two seconds.
                    .resource_interval(fps_budget::RESOURCE_SAMPLE_INTERVAL)
            })
        });
        cx.notify();
    }

    #[cfg(not(feature = "dev-fps"))]
    #[allow(clippy::unused_self)] // Same handler signature as the `dev-fps` build.
    pub(crate) const fn toggle_fps(
        &mut self,
        _: &ToggleFps,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    /// Opens global search, or focuses its field when it is already open.
    /// Find (⌘F): focuses the shown page's own filter field, as Find does in a Mac app. A page
    /// without one opens the Library-wide palette, which ⌘K always opens.
    pub(crate) fn find_in_page(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.shell_state().read(cx).route() {
            Route::Resources
                if self
                    .resource_editor
                    .as_ref()
                    .is_none_or(|editor| editor.read(cx).intent(cx).is_none()) =>
            {
                let collection = self.resource_route.read(cx).collection_view().clone();
                collection.update(cx, |collection, cx| collection.focus_search(window, cx));
            }
            Route::Discover if let Some(discover) = self.discover_view.clone() => {
                let search = discover.read(cx).search_input();
                search.read(cx).focus_handle(cx).focus(window, cx);
            }
            _ => self.open_global_search(window, cx),
        }
    }

    pub(crate) fn open_global_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.global_search_route
            .update(cx, |route, cx| route.show(window, cx));
    }

    /// New resource: the current route's kind of item, or a Resource of the filtered kind.
    pub(crate) fn new_resource(
        &mut self,
        _: &NewResource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.route(cx) {
            Route::Prompts => self.new_prompt(&NewPrompt, window, cx),
            Route::Contexts => self
                .context_view(window, cx)
                .update(cx, |view, cx| view.create_collection(window, cx)),
            _ => {
                let model = self.library_route.read(cx).model();
                let kind = model
                    .kind_filter
                    .resource_kind()
                    .filter(|_| model.kind_operator == engine::queries::ResourceFilterOperator::Is)
                    .unwrap_or(ResourceKind::Skill);
                self.new_resource_of_kind(kind, window, cx);
            }
        }
    }

    pub(crate) fn new_resource_of_kind(
        &mut self,
        kind: ResourceKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resource_editor(window, cx).update(cx, |editor, cx| {
            editor.new_resource_of_kind(kind, window, cx);
        });
    }

    pub(crate) fn choose_project_folder(&self, window: &Window, cx: &mut Context<Self>) {
        if self.mutation_busy(cx) {
            return;
        }
        self.library.update(cx, |_, cx| {
            LibrarySessionController::choose_project_folder(window, cx);
        });
    }

    /// Leaving a Library route unmounts the collection; if it held focus, the window would keep
    /// dispatching to a detached element and every shell shortcut would stop working. Hand focus
    /// back to the shell root so menu commands and keybindings keep reaching the shell.
    pub(crate) fn release_hidden_collection_focus(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx).is_library() {
            return;
        }
        if self.library_route.focus_handle(cx).is_focused(window) {
            self.focus_handle.focus(window, cx);
        }
    }

    /// The frame-rate HUD over the route content. The app frame draws it over the shell.
    #[cfg(feature = "dev-fps")]
    pub(crate) fn render_fps_overlay(&self) -> Option<gpui::AnyElement> {
        let monitor = self.fps_monitor.as_ref()?;
        Some(
            div()
                .id("kitling-fps-overlay-layer")
                .absolute()
                .top(px(WINDOW_TOOLBAR_HEIGHT))
                .left_0()
                .right_0()
                .bottom_0()
                .child(FpsOverlay::new(monitor))
                .into_any_element(),
        )
    }
}

impl KitlingDesktop {
    /// The cached view of the route's content. [`Self::set_route`] builds each route's view
    /// before it shows. The Resources route's view is not cached: it only places the collection
    /// and detail panes, which cache themselves.
    fn render_route_content(&self, route: Route, window: &Window, cx: &App) -> gpui::AnyElement {
        match route {
            Route::Settings => self.settings_view.clone().map_or_else(
                || div().into_any_element(),
                |view| {
                    cached_unless_a11y(
                        view,
                        StyleRefinement::default().flex_1().min_w_0().h_full(),
                        window,
                    )
                },
            ),
            Route::Prompts => self.prompt_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Contexts => self.context_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Setup => self.setup_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Discover => self.discover_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Usage => self.usage_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Evals => self.evals_view.clone().map_or_else(
                || div().into_any_element(),
                |view| cached_unless_a11y(view, StyleRefinement::default().size_full(), window),
            ),
            Route::Resources => self
                .resource_route
                .read(cx)
                .view()
                .clone()
                .into_any_element(),
        }
    }

    /// The cached sidebar view for the route; Setup has none.
    fn render_sidebar(
        &self,
        route: Route,
        sidebar_collapsed: bool,
        window: &Window,
        cx: &App,
    ) -> gpui::AnyElement {
        match route {
            Route::Settings => self.settings_view.as_ref().map_or_else(
                || div().into_any_element(),
                |view| {
                    cached_unless_a11y(
                        view.read(cx).sidebar().clone(),
                        StyleRefinement::default()
                            .w(SIDEBAR_MEASUREMENTS.width(false))
                            .h_full()
                            .flex_shrink_0(),
                        window,
                    )
                },
            ),
            Route::Setup => div()
                .id("primary-navigation-placeholder")
                .w_0()
                .h_full()
                .into_any_element(),
            // The shell places the sidebar; its width is the frame's, so the cached layout
            // matches what the view draws.
            Route::Resources
            | Route::Prompts
            | Route::Contexts
            | Route::Discover
            | Route::Usage
            | Route::Evals => cached_unless_a11y(
                self.primary_sidebar.clone(),
                StyleRefinement::default()
                    .w(SIDEBAR_MEASUREMENTS.width(sidebar_collapsed))
                    .h_full()
                    .flex_shrink_0(),
                window,
            ),
        }
    }

    /// The window frame for the route: the Library's screen while it can't open (every page but
    /// Settings needs the Library), Setup's bare window, or the sidebar, titlebar, and content
    /// that take dropped files to import.
    fn render_frame(
        &self,
        route: Route,
        sidebar_collapsed: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let unavailable =
            route != Route::Settings && self.library.read(cx).unavailable_screen().is_some();
        if unavailable || route == Route::Setup {
            let content = if unavailable {
                cached_unless_a11y(
                    self.library_unavailable.clone(),
                    StyleRefinement::default().size_full(),
                    window,
                )
            } else {
                self.render_route_content(route, window, cx)
            };
            return div()
                .id(if unavailable {
                    "library-unavailable-window"
                } else {
                    "setup-window"
                })
                .size_full()
                .flex()
                .flex_col()
                // Opaque, so it reads the same on every desktop instead of tinting with it.
                .bg(cx.theme().background)
                .child(
                    TitleBar::new()
                        .h(px(WINDOW_TOOLBAR_HEIGHT))
                        .bg(gpui::transparent_black())
                        .border_0(),
                )
                .child(content)
                .into_any_element();
        }
        let content = self.render_route_content(route, window, cx);
        let drop_background = cx.theme().accent.opacity(0.35);
        let shell_state = self.shell_state().read(cx);
        // Settings' sidebar does not collapse; it ignores the primary sidebar's toggle.
        let sidebar_visible = route == Route::Settings || !sidebar_collapsed;
        // The collection routes' toolbars (search, sort, and their actions) take the titlebar's
        // place, as the Library's filter bar does; Usage and Settings keep a titled column.
        let content_draws_titlebar = matches!(
            route,
            Route::Resources | Route::Prompts | Route::Contexts | Route::Discover
        );
        desktop_shell(
            DesktopShellOptions {
                sidebar: self.render_sidebar(route, sidebar_collapsed, window, cx),
                sidebar_visible,
                sidebar_background: shell_state.surface_mode().background(cx.theme().sidebar),
                content,
                content_background: cx.theme().background,
                titlebar_controls: cached_unless_a11y(
                    self.titlebar_controls.clone(),
                    StyleRefinement::default().size_full(),
                    window,
                ),
                // The collection routes' toolbars draw the hairline below the titlebar; Settings'
                // pages start with their own headings.
                titlebar_divider: !content_draws_titlebar && route != Route::Settings,
                content_draws_titlebar,
            },
            cx,
        )
        // `can_drop` runs on every drag move, so it must not touch the filesystem: one item
        // (a file, a skill folder, or a shared skill) is accepted, and the drop handler tells
        // which it is, as Import does.
        .can_drop(|value, _, _| {
            value
                .downcast_ref::<ExternalPaths>()
                .is_some_and(|paths| paths.paths().len() == 1)
        })
        .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_background))
        .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
            if let Some(path) = paths.paths().first() {
                this.resource_editor(window, cx).update(cx, |editor, cx| {
                    editor.open_import_path(path, window, cx);
                });
            }
        }))
        .into_any_element()
    }
}

impl Render for KitlingDesktop {
    /// Places the cached child views for the route and nothing else. The shell itself is not
    /// cached: GPUI re-renders every ancestor of a notifying view, so this render runs whenever
    /// any view inside it notifies and reads only the route and the sidebar width from
    /// [`ShellState`]. Each child observes and renders its own state, and is reused from its
    /// cache when it did not notify.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (route, sidebar_collapsed) = {
            let state = self.shell_state().read(cx);
            (state.route(), state.sidebar_collapsed())
        };
        let shell = self.render_frame(route, sidebar_collapsed, window, cx);

        let root = div()
            .id("kitling-root")
            .role(Role::Application)
            .aria_label("Kitling")
            .key_context("Kitling")
            .track_focus(&self.focus_handle);
        let (can_save, can_cancel) = self.editor_commands(route, cx);
        Self::editor_actions(Self::shell_actions(root, cx), can_save, can_cancel, cx)
            .flex()
            .flex_col()
            .size_full()
            .relative()
            .text_color(cx.theme().foreground)
            .child(shell)
    }
}

impl KitlingDesktop {
    /// The shell's root action handlers: navigation, Library and Setup commands, creation,
    /// the Resource editor's commands when no editor has focus, and window commands.
    #[expect(clippy::too_many_lines, reason = "one flat list of action handlers")]
    fn shell_actions(root: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        root.on_action(cx.listener(Self::show_resources))
            .on_action(cx.listener(Self::show_prompts))
            .on_action(cx.listener(Self::show_discover))
            .on_action(cx.listener(Self::reveal_discover))
            .on_action(cx.listener(Self::show_usage))
            .on_action(cx.listener(Self::show_evals))
            .on_action(cx.listener(Self::show_updated_source))
            .on_action(cx.listener(Self::show_version_history_of))
            .on_action(cx.listener(
                |this, action: &crate::actions::OpenApprovalLink, window, cx| {
                    this.open_approval_link(action.0.clone(), window, cx);
                },
            ))
            .on_action(cx.listener(
                |this, action: &crate::actions::OpenDiscoverLink, window, cx| {
                    this.open_discover_link(action.0.clone(), window, cx);
                },
            ))
            .on_action(cx.listener(
                |this, action: &crate::actions::OpenSharedSkill, window, cx| {
                    this.library.update(cx, |library, cx| {
                        library.open_archive_sheet(&action.0, window, cx);
                    });
                },
            ))
            .on_action(cx.listener(Self::show_settings))
            .on_action(cx.listener(Self::start_new_library))
            .on_action(cx.listener(|this, _: &ChooseProjectFolder, window, cx| {
                this.choose_project_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ReviewProjectTrust, window, cx| {
                this.library
                    .update(cx, |library, cx| library.review_project_trust(window, cx));
            }))
            .on_action(cx.listener(|this, _: &OfferTeamPlugins, window, cx| {
                this.library.update(cx, |library, cx| {
                    library.offer_team_plugins(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &RemoveSelectedProject, window, cx| {
                this.library.update(cx, |library, cx| {
                    library.remove_selected_project(window, cx);
                });
            }))
            .on_action(cx.listener(Self::show_setup))
            .on_action(cx.listener(Self::skip_setup))
            .on_action(cx.listener(|this, _: &RetrySetup, window, cx| {
                this.library
                    .update(cx, |library, cx| library.retry_setup(window, cx));
            }))
            .on_action(cx.listener(Self::return_to_library))
            .on_action(cx.listener(|this, _: &RefreshStatus, window, cx| {
                this.library
                    .update(cx, |library, cx| library.reload(window, cx));
            }))
            .on_action(cx.listener(Self::new_resource))
            .on_action(cx.listener(|this, _: &NewAgent, window, cx| {
                this.new_resource_of_kind(ResourceKind::Agent, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewCommand, window, cx| {
                this.new_resource_of_kind(ResourceKind::Command, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewPrompt, window, cx| {
                this.new_prompt(&NewPrompt, window, cx);
            }))
            .on_action(cx.listener(Self::show_contexts))
            .on_action(cx.listener(|this, _: &NewContext, window, cx| {
                this.new_context(window, cx);
            }))
            .on_action(cx.listener(|this, _: &OpenGlobalSearch, window, cx| {
                this.open_global_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &AddFromGit, window, cx| {
                this.library.update(cx, |library, cx| {
                    library.open_add_from_git(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &CheckSourcesForUpdates, _, cx| {
                this.library
                    .update(cx, |library, cx| library.check_sources(None, cx));
            }))
            .on_action(cx.listener(|this, _: &ImportResource, window, cx| {
                this.resource_editor(window, cx).update(cx, |_, cx| {
                    ResourceEditorController::import_resource(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &EditResource, window, cx| {
                this.resource_editor(window, cx)
                    .update(cx, |editor, cx| editor.edit_resource(window, cx));
            }))
            .on_action(cx.listener(|this, _: &DeleteResource, window, cx| {
                this.resource_route.update(cx, |route, cx| {
                    route.request_resource_deletion(window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                this.find_in_page(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClearLibraryFilters, window, cx| {
                this.resource_route
                    .update(cx, |route, cx| route.clear_filters(window, cx));
            }))
            .on_action(cx.listener(Self::close_resource_details))
            .on_action(cx.listener(Self::navigate_back))
            .on_action(cx.listener(Self::navigate_forward))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.shell_state().update(cx, ShellState::toggle_sidebar);
            }))
            .on_action(cx.listener(Self::toggle_fps))
            .on_action(cx.listener(Self::show_about))
            .on_action(cx.listener(Self::check_for_updates))
            .on_action(|_: &crate::actions::ShowWhatsNew, window, cx| {
                crate::routes::settings::whats_new::show_current(window, cx);
            })
            .on_action(cx.listener(Self::report_problem))
            .on_action(|_: &MinimizeWindow, window, _| window.minimize_window())
            .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
            .on_action(cx.listener(Self::request_close_window))
    }

    /// Whether Save and Cancel Editing have anything to act on: an open Prompt or Context page,
    /// an open Resource editor, or the inspector's inline edit. Without one, the root does not
    /// handle them, so the menu items are disabled.
    fn editor_commands(&self, route: Route, cx: &App) -> (bool, bool) {
        let editor_open = self
            .resource_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).intent(cx).is_some());
        let can_save = (route == Route::Prompts && self.prompt_view.is_some())
            || (route == Route::Contexts && self.context_view.is_some())
            || editor_open
            || self.resource_route.read(cx).edit_session().is_some();
        (can_save, editor_open)
    }

    /// Save and Cancel Editing at the root, for when no editor has focus.
    fn editor_actions(
        root: Stateful<Div>,
        can_save: bool,
        can_cancel: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        // On Prompts and Contexts, Save saves the open prompt or note, or the proposal under
        // review. Elsewhere Save saves the open editor sheet, or else the inspector's inline
        // edit.
        root.when(can_save, |root| {
            root.on_action(cx.listener(|this, _: &SaveResource, window, cx| {
                let editor_open = this
                    .resource_editor
                    .as_ref()
                    .filter(|editor| editor.read(cx).intent(cx).is_some())
                    .cloned();
                if this.route(cx) == Route::Prompts
                    && let Some(view) = &this.prompt_view
                {
                    view.update(cx, |view, cx| view.save(window, cx));
                } else if this.route(cx) == Route::Contexts
                    && let Some(view) = &this.context_view
                {
                    view.update(cx, |view, cx| view.save(window, cx));
                } else if let Some(editor) = editor_open {
                    editor.update(cx, |editor, cx| editor.save_resource(window, cx));
                } else if this.resource_route.read(cx).edit_session().is_some() {
                    this.resource_route
                        .update(cx, ResourceRoute::save_and_finish_editing);
                }
            }))
        })
        .when(can_cancel, |root| {
            root.on_action(cx.listener(|this, _: &CancelEditor, window, cx| {
                if let Some(editor) = &this.resource_editor {
                    editor.update(cx, |editor, cx| editor.cancel_editor(window, cx));
                }
            }))
        })
    }
}
