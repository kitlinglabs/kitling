//! Route switches and navigation history. A history location spans the Library, Resources,
//! Prompts, Contexts, and Settings routes, so recording and restoring one coordinates them all;
//! the transitions the shell records live here, and each route writes its own state.

use crate::routes::discover::discover_picks::DiscoverPicks;
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::settings_route::HeldNavigation;
use crate::routes::usage::usage_view::UsageView;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::navigation::{NavigationLocation, SettingsPage, page_for_kind, page_kind};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::CheckForUpdates, actions::CloseResourceDetails, actions::NavigateBack,
    actions::NavigateForward, actions::NewPrompt, actions::ReportProblem, actions::ReturnToLibrary,
    actions::RevealDiscover, actions::ShowAbout, actions::ShowAgents, actions::ShowCommands,
    actions::ShowContexts, actions::ShowDiscover, actions::ShowEvals, actions::ShowInstructions,
    actions::ShowInterruptedChanges, actions::ShowPrompts, actions::ShowSettings,
    actions::ShowSetup, actions::ShowSkills, actions::ShowUpdatedSource, actions::ShowUsage,
    actions::ShowVersionHistory, actions::SkipSetup,
};
use desktop_app::navigation::Route;
use desktop_app::setup::{SetupSession, SetupState};
use desktop_app::workspace_selection::WorkspaceSelection;

use gpui::{App, Context, Focusable as _, Window};

impl KitlingDesktop {
    fn remember_current_resource_scroll(&self, cx: &mut App) {
        let index = self.shell_state().read(cx).history().current_index();
        self.library_route
            .update(cx, |route, _| route.remember_navigation_scroll(index));
    }

    fn restore_current_resource_scroll(&self, cx: &App) {
        self.library_route
            .read(cx)
            .restore_navigation_scroll(self.shell_state().read(cx).history().current_index());
    }

    pub(crate) fn set_route(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        match route {
            Route::Prompts => {
                self.prompt_view(window, cx);
            }
            Route::Contexts => {
                self.context_view(window, cx);
            }
            Route::Discover => {
                self.discover_view(window, cx);
                // Update automatically (Settings → Sources) gates the first refresh; ⟳ always
                // fetches.
                let automatic = desktop_app::preference_writer::update_automatically(cx);
                self.services
                    .discover
                    .update(cx, |flow, cx| flow.show_discover(automatic, cx));
            }
            Route::Usage => {
                // The overview is not in the query store: a visit reads it again once it is a
                // minute old or the Library changed since.
                self.usage_view(window, cx).update(cx, UsageView::show);
            }
            Route::Evals => {
                // Every visit reads the overview again: Library changes made while another page
                // showed (a save, an update, a check's run) don't reach a hidden Evals page.
                self.evals_view(window, cx)
                    .update(cx, crate::routes::evals::evals_view::EvalsView::refresh);
            }
            Route::Settings => {
                self.settings_view(window, cx);
                self.restore_account(cx);
            }
            Route::Setup => {
                self.setup_view(window, cx);
            }
            Route::Instructions => {
                self.instructions_view(window, cx);
            }
            Route::Skills | Route::Agents | Route::Commands | Route::Project => {}
        }
        let current = self.route(cx);
        if (route == Route::Setup) != (current == Route::Setup) {
            // The new-harness toast waits while Setup shows.
            cx.defer_in(window, Self::follow_new_harnesses);
        }
        let resource_files_scope_changed =
            route != current && route.is_library() != current.is_library();
        if route == Route::Settings && current != Route::Settings {
            let return_location = self.navigation_location(cx);
            self.services
                .install
                .update(cx, |flow, cx| flow.settings_opened(cx));
            self.settings_route.update(cx, |settings, cx| {
                settings.set_return_location(return_location, cx);
            });
        }
        // An instruction is open only while its page shows.
        if route != Route::Instructions {
            self.instructions_route.update(
                cx,
                crate::routes::instructions::instructions_route::InstructionsRoute::close,
            );
        }
        self.shell_state()
            .update(cx, |state, cx| state.set_route(route, cx));
        self.resource_route.update(cx, |resource_route, cx| {
            resource_route.set_active_route(route, resource_files_scope_changed, cx);
            if let Some(kind) = page_kind(route) {
                resource_route.select_workspace(WorkspaceSelection::GlobalVault, cx);
                resource_route.set_kind_filter(kind, cx);
            }
        });
        if route.is_library() {
            let placeholder = page_kind(route).map_or_else(
                || "Search this project".into(),
                crate::routes::library::library_collection_view::toolbar::search_placeholder,
            );
            let search = self.library_route.read(cx).model().search.clone();
            search.update(cx, |search, cx| {
                search.set_placeholder(placeholder, window, cx);
            });
        }
        if resource_files_scope_changed && route.is_library() {
            self.library
                .update(cx, LibrarySessionController::request_library_resource_page);
        }
        self.release_hidden_collection_focus(window, cx);
    }

    pub(crate) fn navigation_location(&self, cx: &App) -> NavigationLocation {
        let library = self.library_route.read(cx).navigation_state(cx);
        // A view that was never built is at its initial, empty state.
        let (prompt_query, prompt_id) = self
            .prompt_view
            .as_ref()
            .map_or_default(|view| view.read(cx).navigation_state(cx));
        let (context_query, context_collection_id, context_document_id) = self
            .context_view
            .as_ref()
            .map_or_default(|view| view.read(cx).navigation_state(cx));
        NavigationLocation {
            route: self.route(cx),
            settings_page: self.settings_route.read(cx).page(),
            resource_id: self.resource_route.read(cx).selected_id_cloned(cx),
            inspector_visible: self
                .resource_route
                .read(cx)
                .selection()
                .read(cx)
                .inspector_visible(),
            version_history: self
                .resource_route
                .read(cx)
                .version_history()
                .read(cx)
                .is_open(),
            library,
            prompt_query,
            prompt_id,
            context_query,
            context_collection_id,
            context_document_id,
            discover: self.library.read(cx).discover_picks().read(cx).location(),
            usage_window: self.usage_view.as_ref().map_or(
                crate::routes::usage::usage_presenters::DEFAULT_PERIOD,
                |view| view.read(cx).period(),
            ),
        }
    }

    pub(crate) fn record_usage_period_step(
        &self,
        previous: engine::insights::activity::ActivityWindow,
        cx: &mut Context<Self>,
    ) {
        let mut location = self.navigation_location(cx);
        location.usage_window = previous;
        self.record_navigation(location, cx);
    }

    pub(crate) fn record_discover_step(&mut self, cx: &mut Context<Self>) {
        let current = self.library.read(cx).discover_picks().read(cx).location();
        let was = std::mem::replace(&mut self.discover_seen, current.clone());
        if self.route(cx) != Route::Discover || was.same_page(&current) {
            return;
        }
        let mut previous = self.navigation_location(cx);
        previous.discover = was;
        self.record_navigation(previous, cx);
    }

    pub(crate) fn record_navigation(&self, previous: NavigationLocation, cx: &mut App) {
        self.remember_current_resource_scroll(cx);
        let current = self.navigation_location(cx);
        if current == previous {
            return;
        }
        let another_list = current.route.is_library()
            && (current.route != previous.route
                || current.library.kind != previous.library.kind
                || current.library.workspace != previous.library.workspace);
        self.shell_state().update(cx, |state, cx| {
            state.record_navigation(previous, current, cx);
        });
        if another_list {
            self.library_route.read(cx).start_resource_scroll();
        }
        self.remember_current_resource_scroll(cx);
    }

    fn apply_navigation_location(
        &mut self,
        location: &NavigationLocation,
        record_kept_editors: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The period is restored before the route, whose visit reads it.
        if location.route == Route::Usage || self.usage_view.is_some() {
            self.usage_view(window, cx)
                .update(cx, |view, _| view.restore_period(location.usage_window));
        }
        self.set_route(location.route, window, cx);
        self.discover_seen = location.discover.clone();
        self.library
            .read(cx)
            .discover_picks()
            .clone()
            .update(cx, |picks, cx| {
                picks.restore_location(&location.discover, cx);
            });
        if location.route == Route::Settings {
            self.settings_route.update(cx, |settings, cx| {
                settings.set_page(location.settings_page, cx);
            });
        }
        self.library_route.update(cx, |route, cx| {
            route.restore_navigation(&location.library, window, cx);
            cx.notify();
        });
        self.resource_route.update(cx, |route, cx| {
            route.set_workspace_selection(location.library.workspace.clone(), cx);
        });
        // A location recorded before a view was built holds that view's empty state, which is
        // still its state; `set_route` built the view the restored route shows.
        if let Some(view) = &self.prompt_view {
            view.update(cx, |view, cx| {
                view.restore_navigation_state(
                    &location.prompt_query,
                    location.prompt_id.as_deref(),
                    window,
                    cx,
                );
            });
        }
        if let Some(view) = &self.context_view {
            view.update(cx, |view, cx| {
                view.restore_navigation_state(
                    &location.context_query,
                    location.context_collection_id.as_deref(),
                    location.context_document_id.as_deref(),
                    window,
                    cx,
                );
            });
        }
        if record_kept_editors {
            self.record_kept_editors(location, cx);
        }
        self.resource_route.update(cx, |route, cx| {
            route.select(location.resource_id.clone(), cx);
            route.set_inspector_visible(location.inspector_visible, cx);
        });
        if location.route.is_library() {
            self.library
                .update(cx, LibrarySessionController::request_library_resource_page);
        }
        self.restore_current_resource_scroll(cx);
        if location.inspector_visible {
            self.resource_route
                .update(cx, |route, cx| route.request_detail(window, cx));
        }
        self.resource_route.update(cx, |route, cx| {
            route.restore_version_history(location.version_history, window, cx);
        });
        self.focus_route(window, cx);
        if location.version_history {
            self.resource_route
                .update(cx, |route, cx| route.focus_version_history(window, cx));
        }
    }

    fn restore_navigation_location(
        &mut self,
        location: &NavigationLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.apply_navigation_location(location, true, window, cx);
    }

    pub(crate) fn record_shown_editors(&self, cx: &mut Context<Self>) {
        let current = self.shell_state().read(cx).history().current().clone();
        self.record_kept_editors(&current, cx);
    }

    fn record_kept_editors(&self, location: &NavigationLocation, cx: &mut Context<Self>) {
        let mut shown = location.clone();
        if let Some(view) = &self.prompt_view {
            (shown.prompt_query, shown.prompt_id) = view.read(cx).navigation_state(cx);
        }
        if let Some(view) = &self.context_view {
            (
                shown.context_query,
                shown.context_collection_id,
                shown.context_document_id,
            ) = view.read(cx).navigation_state(cx);
        }
        self.shell_state()
            .update(cx, |state, cx| state.replace_current(shown, cx));
    }

    fn focus_route(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.route(cx).is_library() {
            self.focus_library_collection(window, cx);
        } else {
            self.focus_handle.focus(window, cx);
        }
    }

    pub(crate) fn focus_library_collection(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.resource_route
            .update(cx, |route, cx| route.focus_collection(window, cx));
    }

    /// The one leave gate: settles an open instruction editor before `held` leaves the
    /// Instructions page; an editor that was never built has nothing open. Returns whether
    /// unsaved changes stop the navigation, which then resumes only after Discard.
    pub(crate) fn settle_instruction_editor(
        &self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.resource_editor.as_ref().is_some_and(|editor| {
            editor.update(cx, |editor, cx| {
                editor.settle_instruction_editor(held, window, cx)
            })
        })
    }

    pub(crate) fn navigate_back(
        &mut self,
        _: &NavigateBack,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_history(ShellState::go_back, HeldNavigation::Back, window, cx);
    }

    pub(crate) fn navigate_forward(
        &mut self,
        _: &NavigateForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_history(ShellState::go_forward, HeldNavigation::Forward, window, cx);
    }

    /// An instruction editor with unsaved changes holds the step (`held`) for its discard
    /// prompt, and the history does not move until Discard. A Prompt or Context editor never
    /// holds it: its draft and any save in flight stay in its view, and the entry stepped to is
    /// rewritten to name what the view kept, so history and views always agree.
    fn step_history(
        &mut self,
        step: fn(&mut ShellState, &mut Context<ShellState>) -> Option<NavigationLocation>,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(held, window, cx) {
            return;
        }
        self.remember_current_resource_scroll(cx);
        let location = self.shell_state().update(cx, step);
        if let Some(location) = location {
            self.restore_navigation_location(&location, window, cx);
        }
    }

    pub(crate) fn editor_open(&self, cx: &App) -> bool {
        self.resource_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).intent(cx).is_some())
    }

    pub(crate) fn open_resource(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_global_search_target(
            crate::routes::search::global_search_route::GlobalSearchTarget::LibraryResource(
                resource_id,
            ),
            window,
            cx,
        );
    }

    fn navigate(
        &mut self,
        cx: &mut Context<Self>,
        body: impl FnOnce(&mut Self, &mut Context<Self>),
    ) {
        let previous = self.navigation_location(cx);
        body(self, cx);
        self.record_navigation(previous, cx);
    }

    fn navigate_held(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
        body: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        if self.settle_instruction_editor(held, window, cx) {
            return;
        }
        self.navigate(cx, |this, cx| body(this, window, cx));
    }

    fn enter_route(
        &mut self,
        route: Route,
        window: &mut Window,
        cx: &mut Context<Self>,
        body: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>),
    ) {
        self.navigate_held(
            HeldNavigation::Route(route),
            window,
            cx,
            |this, window, cx| {
                this.set_route(route, window, cx);
                body(this, window, cx);
            },
        );
    }

    pub(crate) fn close_resource_details(
        &mut self,
        _: &CloseResourceDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.editor_open(cx) {
            return;
        }
        // Only a Library page shows details; the selection it keeps for its return stays.
        if !self.route(cx).is_library() {
            cx.propagate();
            return;
        }
        self.navigate(cx, |this, cx| {
            this.resource_route.update(cx, |route, cx| {
                route.close_inspector_with_window(window, cx);
            });
            this.focus_route(window, cx);
        });
    }

    pub(crate) fn show_version_history(
        &mut self,
        select: Option<domain::identifiers::RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(cx, |this, cx| {
            this.resource_route.update(cx, |route, cx| {
                route.open_version_history(select, window, cx);
            });
        });
    }

    pub(crate) fn show_waiting_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(cx, |this, cx| {
            this.resource_route.update(cx, |route, cx| {
                route.open_waiting_update(window, cx);
            });
        });
    }

    pub(crate) fn leave_version_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(cx, |this, cx| {
            this.resource_route
                .update(cx, |route, cx| route.close_version_history(cx));
            this.focus_route(window, cx);
        });
    }

    pub(crate) fn show_skills(
        &mut self,
        _: &ShowSkills,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_library_page(Route::Skills, window, cx);
    }

    pub(crate) fn show_agents(
        &mut self,
        _: &ShowAgents,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_library_page(Route::Agents, window, cx);
    }

    pub(crate) fn show_commands(
        &mut self,
        _: &ShowCommands,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_library_page(Route::Commands, window, cx);
    }

    fn show_library_page(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        self.enter_route(route, window, cx, |this, window, cx| {
            this.show_whole_library(cx);
            this.focus_library_collection(window, cx);
        });
    }

    pub(crate) fn show_instructions(
        &mut self,
        _: &ShowInstructions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Instructions, window, cx, |this, window, cx| {
            this.focus_instructions(window, cx);
        });
    }

    pub(crate) fn show_project(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Project, window, cx, |this, window, cx| {
            this.resource_route.update(cx, |route, cx| {
                route.show_tag_page(None, cx);
                route.select_workspace(WorkspaceSelection::Project(project_id), cx);
                // A Project opens on every kind it adds; its tabs narrow it.
                route.set_kind_filter(KindFilter::All, cx);
            });
            this.focus_library_collection(window, cx);
        });
    }

    /// A tag's page, on the single-kind page already showing (or Skills): tags are the Library's,
    /// not a Project's.
    pub(crate) fn show_tag(&mut self, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        let route = Some(self.route(cx))
            .filter(|route| page_kind(*route).is_some())
            .unwrap_or(Route::Skills);
        self.enter_route(route, window, cx, |this, window, cx| {
            this.resource_route.update(cx, |route, cx| {
                route.select_workspace(WorkspaceSelection::GlobalVault, cx);
                route.show_tag_page(Some(tag), cx);
            });
            this.focus_library_collection(window, cx);
        });
    }

    fn show_whole_library(&self, cx: &mut Context<Self>) {
        self.resource_route.update(cx, |route, cx| {
            route.show_tag_page(None, cx);
            route.select_workspace(WorkspaceSelection::GlobalVault, cx);
        });
    }

    pub(crate) fn show_prompts(
        &mut self,
        _: &ShowPrompts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Prompts, window, cx, |this, window, cx| {
            this.show_whole_library(cx);
            this.prompt_view(window, cx).update(cx, |view, cx| {
                view.refresh(cx);
                view.refresh_harness_connection(cx);
            });
        });
    }

    pub(crate) fn show_usage(
        &mut self,
        _: &ShowUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Usage, window, cx, |this, _, cx| {
            this.show_whole_library(cx);
        });
    }

    pub(crate) fn show_evals(
        &mut self,
        _: &ShowEvals,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Evals, window, cx, |_, _, _| {});
    }

    pub(crate) fn show_discover(
        &mut self,
        _: &ShowDiscover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) == Route::Discover {
            let picks = self.library.read(cx).discover_picks().clone();
            picks.update(cx, DiscoverPicks::return_to_list);
        }
        self.reveal_discover(&RevealDiscover, window, cx);
    }

    pub(crate) fn reveal_discover(
        &mut self,
        _: &RevealDiscover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Discover, window, cx, |this, _, cx| {
            this.show_whole_library(cx);
        });
    }

    pub(crate) fn show_updated_source(
        &mut self,
        action: &ShowUpdatedSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = self.library.read(cx);
        let requests = library.requests().read(cx);
        let member = library
            .sources()
            .read(cx)
            .status(&action.0)
            .and_then(|status| {
                status
                    .members
                    .iter()
                    .find(|member| requests.wants_more_tools(&member.resource_id))
                    .or_else(|| {
                        status.members.iter().find(|member| {
                            member.updates != engine::upstream::FollowState::Following
                        })
                    })
                    .or_else(|| status.members.first())
                    .map(|member| member.resource_id.clone())
            });
        match member {
            Some(resource_id) => self.open_resource(resource_id, window, cx),
            None => self.show_skills(&ShowSkills, window, cx),
        }
    }

    pub(crate) fn show_version_history_of(
        &mut self,
        action: &ShowVersionHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_version_history_of(action.0.clone(), None, window, cx);
    }

    pub(super) fn open_version_history_of(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        select: Option<domain::identifiers::RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let held = HeldNavigation::VersionHistory {
            resource_id: resource_id.clone(),
            select: select.clone(),
        };
        if self.settle_instruction_editor(held, window, cx) {
            return;
        }
        self.open_resource(resource_id, window, cx);
        self.show_version_history(select, window, cx);
    }

    pub(crate) fn new_prompt(
        &mut self,
        _: &NewPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(HeldNavigation::NewPrompt, window, cx, |this, window, cx| {
            this.set_route(Route::Prompts, window, cx);
            this.show_whole_library(cx);
            this.prompt_view(window, cx)
                .update(cx, |view, cx| view.new_prompt(window, cx));
        });
    }

    pub(crate) fn show_contexts(
        &mut self,
        _: &ShowContexts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Contexts, window, cx, |this, window, cx| {
            this.show_whole_library(cx);
            this.context_view(window, cx).update(cx, |view, cx| {
                view.refresh(cx);
                view.refresh_harness_connection(cx);
            });
        });
    }

    pub(crate) fn new_context(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settle_instruction_editor(HeldNavigation::NewContext, window, cx) {
            return;
        }
        self.show_contexts(&ShowContexts, window, cx);
        self.context_view(window, cx)
            .update(cx, |view, cx| view.create_collection(window, cx));
    }

    pub(crate) fn show_settings(
        &mut self,
        _: &ShowSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.enter_route(Route::Settings, window, cx, |_, _, _| {});
    }

    /// Settings › General lists the changes Kitling stopped partway through.
    pub(crate) fn show_interrupted_changes(
        &mut self,
        _: &ShowInterruptedChanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPage::General, window, cx);
    }

    pub(crate) fn show_about(
        &mut self,
        _: &ShowAbout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPage::About, window, cx);
    }

    pub(crate) fn check_for_updates(
        &mut self,
        _: &CheckForUpdates,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::UpdateCheck, window, cx) {
            return;
        }
        self.open_settings_page(SettingsPage::About, window, cx);
        let updater = self.settings_route.read(cx).updater();
        updater.update(cx, gpui_updater::Updater::check);
    }

    pub(crate) fn report_problem(
        &mut self,
        _: &ReportProblem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::ReportProblem, window, cx) {
            return;
        }
        self.open_settings_page(SettingsPage::About, window, cx);
        let status = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone();
        crate::routes::settings::report_problem_sheet::open(status.as_deref(), None, window, cx);
    }

    pub(crate) fn open_settings_page(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Page(page), window, cx) {
            return;
        }
        self.navigate(cx, |this, cx| {
            this.settings_route
                .update(cx, |settings, cx| settings.set_page(page, cx));
            this.set_route(Route::Settings, window, cx);
        });
    }

    pub(crate) fn set_settings_page(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(HeldNavigation::Page(page), window, cx, |this, _, cx| {
            this.settings_route
                .update(cx, |settings, cx| settings.set_page(page, cx));
        });
    }

    pub(crate) fn leave_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate_held(HeldNavigation::Leave, window, cx, |this, window, cx| {
            let return_location = this.settings_route.read(cx).return_location();
            this.remember_current_resource_scroll(cx);
            this.apply_navigation_location(&return_location, false, window, cx);
        });
    }

    pub(crate) fn resume_held_navigation(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match held {
            HeldNavigation::OpenInstruction(file) => {
                self.resource_editor(window, cx).update(cx, |editor, cx| {
                    editor.open_harness_instruction(file.harness, file.resource_id, window, cx);
                });
            }
            HeldNavigation::NewInstruction(harness) => {
                self.resource_editor(window, cx).update(cx, |editor, cx| {
                    editor.new_harness_instruction(harness, window, cx);
                });
            }
            HeldNavigation::Page(page) => self.open_settings_page(page, window, cx),
            HeldNavigation::Leave => self.leave_settings(window, cx),
            HeldNavigation::Route(route) => self.show_route(route, window, cx),
            HeldNavigation::NewPrompt => self.new_prompt(&NewPrompt, window, cx),
            HeldNavigation::NewContext => self.new_context(window, cx),
            HeldNavigation::Filter(filter) => self.activate_filter(filter, window, cx),
            HeldNavigation::SearchResult(target) => {
                self.open_global_search_target(target, window, cx);
            }
            HeldNavigation::VersionHistory {
                resource_id,
                select,
            } => self.open_version_history_of(resource_id, select, window, cx),
            HeldNavigation::DiscoverSearch(query) => self.search_discover(&query, window, cx),
            HeldNavigation::ReportProblem => self.report_problem(&ReportProblem, window, cx),
            HeldNavigation::Imported(resource_id) => self.show_imported(resource_id, window, cx),
            HeldNavigation::SkipSetup => self.skip_setup(&SkipSetup, window, cx),
            HeldNavigation::ReturnToLibrary => {
                self.return_to_library(&ReturnToLibrary, window, cx);
            }
            HeldNavigation::UpdateCheck => self.check_for_updates(&CheckForUpdates, window, cx),
            HeldNavigation::Back => {
                self.step_history(ShellState::go_back, HeldNavigation::Back, window, cx);
            }
            HeldNavigation::Forward => {
                self.step_history(ShellState::go_forward, HeldNavigation::Forward, window, cx);
            }
        }
    }

    pub(super) fn show_route(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        match route {
            // A Project's page is reached from its sidebar item, which names the Project.
            Route::Skills | Route::Project => self.show_skills(&ShowSkills, window, cx),
            Route::Agents => self.show_agents(&ShowAgents, window, cx),
            Route::Commands => self.show_commands(&ShowCommands, window, cx),
            Route::Instructions => self.show_instructions(&ShowInstructions, window, cx),
            Route::Prompts => self.show_prompts(&ShowPrompts, window, cx),
            Route::Contexts => self.show_contexts(&ShowContexts, window, cx),
            Route::Discover => self.reveal_discover(&RevealDiscover, window, cx),
            Route::Usage => self.show_usage(&ShowUsage, window, cx),
            Route::Evals => self.show_evals(&ShowEvals, window, cx),
            Route::Settings => self.show_settings(&ShowSettings, window, cx),
            Route::Setup => self.show_setup(&ShowSetup, window, cx),
        }
    }

    pub(crate) fn activate_filter(
        &mut self,
        filter: KindFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(
            HeldNavigation::Filter(filter),
            window,
            cx,
            |this, window, cx| {
                // A Project's tabs narrow its own page; elsewhere a kind is its own page.
                if this.route(cx) == Route::Project {
                    this.resource_route
                        .update(cx, |route, cx| route.set_kind_filter(filter, cx));
                } else if let Some(kind) = filter.resource_kind() {
                    let page = page_for_kind(kind);
                    if this.route(cx) != page {
                        this.set_route(page, window, cx);
                    }
                }
                this.focus_library_collection(window, cx);
            },
        );
    }

    pub(crate) fn show_source_members(
        &mut self,
        filter: crate::routes::library::library_route::SourceFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(cx, |this, cx| {
            this.set_route(Route::Skills, window, cx);
            this.resource_route.update(cx, |route, cx| {
                // A source's members are the user's Library, not a Project's.
                route.select_workspace(WorkspaceSelection::GlobalVault, cx);
                route.clear_filters(window, cx);
                route.set_tag_filter(None, false, cx);
                route.set_source_filter(Some(filter), cx);
                route.focus_collection(window, cx);
            });
        });
    }

    pub(crate) fn show_setup(
        &mut self,
        _: &ShowSetup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(
            HeldNavigation::Route(Route::Setup),
            window,
            cx,
            |this, window, cx| {
                let settings_return = (this.route(cx) == Route::Settings)
                    .then(|| this.settings_route.read(cx).return_location());
                let was_complete = desktop_app::preference_writer::load_setup(cx)
                    .0
                    .is_completed();
                // Unfinished until Done, so quitting halfway reopens it where it was left.
                drop(this.change_setup_preference(
                    desktop_app::preference_writer::SetupPreferenceChange::Resumed,
                    cx,
                ));
                // Setup starts over at its first step; after a skip, adding waits for the choices again.
                let skipped = this.setup_route.update(cx, |route, cx| {
                    route.restart_steps(was_complete, cx);
                    route.set_settings_return(settings_return);
                    let skipped = route.session().state() == SetupState::Skipped;
                    if skipped {
                        route.update_session(SetupSession::await_choices, cx);
                    }
                    skipped
                });
                this.set_route(Route::Setup, window, cx);
                let setup_focus_handle = this.setup_route.focus_handle(cx);
                setup_focus_handle.focus(window, cx);
                if skipped || this.setup_route.read(cx).session().state() == SetupState::Error {
                    this.library
                        .update(cx, |library, cx| library.retry_setup(window, cx));
                }
            },
        );
    }

    pub(crate) fn leave_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings_return = self.setup_route.read(cx).settings_return();
        // Opened again once done, and left without finishing: it stays done.
        if self.setup_route.read(cx).reopened_when_complete() {
            drop(self.change_setup_preference(
                desktop_app::preference_writer::SetupPreferenceChange::Completed,
                cx,
            ));
        }
        self.remember_current_resource_scroll(cx);
        match self
            .shell_state()
            .update(cx, ShellState::discard_current_and_go_back)
        {
            Some(location) => self.restore_navigation_location(&location, window, cx),
            None => self.show_skills(&ShowSkills, window, cx),
        }
        if let Some(location) = settings_return.filter(|_| self.route(cx) == Route::Settings) {
            self.settings_route.update(cx, |settings, cx| {
                settings.set_return_location(location, cx);
            });
        }
    }

    pub(crate) fn skip_setup(
        &mut self,
        _: &SkipSetup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(HeldNavigation::SkipSetup, window, cx, |this, window, cx| {
            this.setup_route.update(cx, |route, cx| {
                route.update_session(SetupSession::skip, cx);
                cx.notify();
            });
            drop(this.change_setup_preference(
                desktop_app::preference_writer::SetupPreferenceChange::Skipped,
                cx,
            ));
            this.set_route(Route::Skills, window, cx);
        });
    }

    pub(crate) fn return_to_library(
        &mut self,
        _: &ReturnToLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate_held(
            HeldNavigation::ReturnToLibrary,
            window,
            cx,
            |this, window, cx| {
                let completed = this.setup_route.update(cx, |route, cx| {
                    let completed =
                        route.update_session(SetupSession::complete_without_resources, cx);
                    cx.notify();
                    completed || route.session().state() == SetupState::Complete
                });
                if completed {
                    drop(this.change_setup_preference(
                        desktop_app::preference_writer::SetupPreferenceChange::Completed,
                        cx,
                    ));
                    // Adoption already publishes the read model and requests its resource page.
                    // Keep that live session when opening the Library after setup.
                }
                this.set_route(Route::Skills, window, cx);
                this.focus_library_collection(window, cx);
            },
        );
    }
}
