//! Route switches and navigation history. A history location spans the Library, Resources,
//! Prompts, Contexts, and Settings routes, so recording and restoring one coordinates them all;
//! the transitions the shell records live here, and each route writes its own state.

use crate::routes::contexts::context_view::ContextView;
use crate::routes::discover::discover_picks::DiscoverPicks;
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::settings::settings_route::HeldNavigation;
use crate::routes::usage::usage_view::UsageView;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::navigation::{NavigationLocation, SettingsPage};
use crate::shell::shell_state::ShellState;
use crate::{
    actions::CheckForUpdates, actions::CloseResourceDetails, actions::NavigateBack,
    actions::NavigateForward, actions::NewPrompt, actions::ReportProblem, actions::ReturnToLibrary,
    actions::RevealDiscover, actions::ShowAbout, actions::ShowContexts, actions::ShowDiscover,
    actions::ShowEvals, actions::ShowPrompts, actions::ShowResources, actions::ShowSettings,
    actions::ShowSetup, actions::ShowUpdatedSource, actions::ShowUsage,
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

    /// Shows `route`, building its view on its first visit (Resources' panes always exist).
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
                self.library
                    .update(cx, |library, cx| library.show_discover(automatic, cx));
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
            }
            Route::Setup => {
                self.setup_view(window, cx);
            }
            Route::Resources => {}
        }
        let current = self.route(cx);
        let resource_files_scope_changed =
            route != current && route.is_library() != current.is_library();
        if route == Route::Settings {
            if current != Route::Settings {
                self.library.update(cx, |library, cx| {
                    library.read_harness_plugins(cx);
                });
                let return_route = current;
                self.settings_route.update(cx, |settings, cx| {
                    settings.set_return_route(return_route, cx);
                });
            }
        } else {
            self.settings_route
                .update(cx, |settings, cx| settings.left_settings(route, cx));
        }
        self.shell_state()
            .update(cx, |state, cx| state.set_route(route, cx));
        self.resource_route.update(cx, |resource_route, cx| {
            resource_route.set_active_route(route, resource_files_scope_changed, cx);
        });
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

    /// The Usage period changed from `previous`: a step Back returns to, like the Library's.
    pub(crate) fn record_usage_period_step(
        &self,
        previous: engine::insights::activity::ActivityWindow,
        cx: &mut Context<Self>,
    ) {
        let mut location = self.navigation_location(cx);
        location.usage_window = previous;
        self.record_navigation(location, cx);
    }

    /// Discover changed: a step to another page or detail goes in the history, like any other
    /// route's. Typing a search does not.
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
        self.shell_state().update(cx, |state, cx| {
            state.record_navigation(previous, current, cx);
        });
        self.remember_current_resource_scroll(cx);
    }

    fn restore_navigation_location(
        &mut self,
        location: NavigationLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember_current_resource_scroll(cx);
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
        self.settings_route.update(cx, |settings, cx| {
            settings.set_page(location.settings_page, cx);
        });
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
        self.record_kept_editors(&location, cx);
        self.resource_route.update(cx, |route, cx| {
            route.select(location.resource_id, cx);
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

    /// A Prompt or Context page changed what it has open without a navigation (it closed one
    /// deleted elsewhere, or opened the first listed), so the current entry is rewritten to name
    /// what the pages show.
    pub(crate) fn record_shown_editors(&self, cx: &mut Context<Self>) {
        let current = self.shell_state().read(cx).history().current().clone();
        self.record_kept_editors(&current, cx);
    }

    /// A Prompt or Context editor holding edits kept them through the restore of `location`, so
    /// the current entry is rewritten to name what the views show.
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

    /// Focuses the Resource collection on a Library route, and the shell root elsewhere.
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

    /// The one leave gate: settles an open instruction editor before `held` leaves its Settings
    /// page; an editor that was never built has nothing open. Returns whether unsaved changes
    /// stop the navigation, which then resumes only after Discard.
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

    /// The one leave decision for Back and Forward. An instruction editor with unsaved changes
    /// holds the step (`held`) for its discard prompt, and the history does not move until
    /// Discard. A Prompt or Context
    /// editor never holds it: its draft and any save in flight stay in its view, and the entry
    /// stepped to is rewritten to name what the view kept, so history and views always agree.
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
        let location = self.shell_state().update(cx, step);
        if let Some(location) = location {
            self.restore_navigation_location(location, window, cx);
        }
    }

    pub(crate) fn close_resource_details(
        &mut self,
        _: &CloseResourceDetails,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .resource_editor
            .as_ref()
            .is_some_and(|editor| editor.read(cx).intent(cx).is_some())
        {
            return;
        }
        let previous = self.navigation_location(cx);
        self.resource_route.update(cx, |route, cx| {
            route.close_inspector_with_window(window, cx);
        });
        self.focus_route(window, cx);
        self.record_navigation(previous, cx);
    }

    /// Shows the selected Resource's version history in place of its details, recorded so Back
    /// returns to the details.
    pub(crate) fn show_version_history(
        &self,
        select: Option<domain::identifiers::RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.navigation_location(cx);
        self.resource_route.update(cx, |route, cx| {
            route.open_version_history(select, window, cx);
        });
        self.record_navigation(previous, cx);
    }

    /// See changes on a waiting update: the version history with the update above the current
    /// version, recorded so Back returns to the details.
    pub(crate) fn show_waiting_update(&self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.navigation_location(cx);
        self.resource_route.update(cx, |route, cx| {
            route.open_waiting_update(window, cx);
        });
        self.record_navigation(previous, cx);
    }

    /// Returns the inspector from the version history to the details, recorded so Back returns
    /// to the history.
    pub(crate) fn leave_version_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.navigation_location(cx);
        self.resource_route
            .update(cx, |route, cx| route.close_version_history(cx));
        self.focus_route(window, cx);
        self.record_navigation(previous, cx);
    }

    pub(crate) fn show_resources(
        &mut self,
        _: &ShowResources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Resources), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Resources, window, cx);
        self.show_whole_library(cx);
        self.focus_library_collection(window, cx);
        self.record_navigation(previous, cx);
    }

    /// Opens a Project's page: the Library lists what the repository adds, and installs from
    /// it go to the Project. Recorded in navigation history like any destination.
    pub(crate) fn show_project(
        &mut self,
        project_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Resources), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Resources, window, cx);
        self.resource_route.update(cx, |route, cx| {
            route.show_tag_page(None, cx);
            route.select_workspace(WorkspaceSelection::Project(project_id), cx);
        });
        self.focus_library_collection(window, cx);
        self.record_navigation(previous, cx);
    }

    /// Opens a tag's page: the whole Library filtered by the tag, headed by it. Recorded in
    /// navigation history like any destination.
    pub(crate) fn show_tag(&mut self, tag: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Resources), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Resources, window, cx);
        self.resource_route.update(cx, |route, cx| {
            route.select_workspace(WorkspaceSelection::GlobalVault, cx);
            route.show_tag_page(Some(tag), cx);
        });
        self.focus_library_collection(window, cx);
        self.record_navigation(previous, cx);
    }

    /// Leaves a Project's or a tag's page for the whole Library. A Project is a page, not a
    /// mode: every other destination shows and installs Library-wide.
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
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Prompts), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Prompts, window, cx);
        self.show_whole_library(cx);
        self.prompt_view(window, cx).update(cx, |view, cx| {
            view.refresh(cx);
            view.refresh_harness_connection(cx);
        });
        self.record_navigation(previous, cx);
    }

    /// Shows the Usage page and reads its overview again.
    pub(crate) fn show_usage(
        &mut self,
        _: &ShowUsage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Usage), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Usage, window, cx);
        self.show_whole_library(cx);
        self.record_navigation(previous, cx);
    }

    /// Shows the Evals page and reads its overview again.
    pub(crate) fn show_evals(
        &mut self,
        _: &ShowEvals,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Evals), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Evals, window, cx);
        self.record_navigation(previous, cx);
    }

    /// Shows the Discover page; chosen again while on it, returns to its list.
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

    /// Shows the Discover page as it is: the app opening a marketplace or search on it, not the
    /// person choosing the page.
    pub(crate) fn reveal_discover(
        &mut self,
        _: &RevealDiscover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Discover), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Discover, window, cx);
        self.show_whole_library(cx);
        self.record_navigation(previous, cx);
    }

    /// Show on a daily update's system notification: the details of the source's skill that
    /// wants more tools, else the one its update waits on, else its first, where the banner and
    /// the source line offer what to do.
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
            Some(resource_id) => self.open_global_search_target(
                crate::routes::search::global_search_route::GlobalSearchTarget::LibraryResource(
                    resource_id,
                ),
                window,
                cx,
            ),
            None => self.show_resources(&ShowResources, window, cx),
        }
    }

    /// Opens the skill's details, then its Version history.
    pub(crate) fn show_version_history_of(
        &mut self,
        action: &ShowVersionHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_global_search_target(
            crate::routes::search::global_search_route::GlobalSearchTarget::LibraryResource(
                action.0.clone(),
            ),
            window,
            cx,
        );
        self.show_version_history(None, window, cx);
    }

    pub(crate) fn new_prompt(
        &mut self,
        _: &NewPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::NewPrompt, window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Prompts, window, cx);
        self.show_whole_library(cx);
        self.prompt_view(window, cx)
            .update(cx, |view, cx| view.new_prompt(window, cx));
        self.record_navigation(previous, cx);
    }

    /// Browses Contexts. Only [`Self::new_context`] starts a new collection.
    pub(crate) fn show_contexts(
        &mut self,
        _: &ShowContexts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Contexts), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.set_route(Route::Contexts, window, cx);
        self.show_whole_library(cx);
        self.context_view(window, cx)
            .update(cx, ContextView::refresh);
        self.record_navigation(previous, cx);
    }

    /// Opens Contexts and asks for the new collection's name.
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
        let previous = self.navigation_location(cx);
        self.set_route(Route::Settings, window, cx);
        self.record_navigation(previous, cx);
    }

    pub(crate) fn show_about(
        &mut self,
        _: &ShowAbout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPage::About, window, cx);
    }

    /// Opens Settings on About and starts an update check there, where its result shows.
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

    /// Report a Problem: About, with the Report a problem sheet over it.
    pub(crate) fn report_problem(
        &mut self,
        _: &ReportProblem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_settings_page(SettingsPage::About, window, cx);
        let status = self
            .library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone();
        crate::routes::settings::report_problem_sheet::open(status.as_deref(), None, window, cx);
    }

    /// Opens Settings on `page`.
    pub(crate) fn open_settings_page(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if page != SettingsPage::Harnesses
            && self.settle_instruction_editor(HeldNavigation::Page(page), window, cx)
        {
            return;
        }
        let previous = self.navigation_location(cx);
        self.settings_route
            .update(cx, |settings, cx| settings.set_page(page, cx));
        self.set_route(Route::Settings, window, cx);
        self.record_navigation(previous, cx);
    }

    /// Shows another Settings page, settling an open instruction editor first.
    pub(crate) fn set_settings_page(
        &self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Page(page), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.settings_route
            .update(cx, |settings, cx| settings.set_page(page, cx));
        self.record_navigation(previous, cx);
    }

    /// Leaves Settings for the route it was opened from, settling an open instruction editor
    /// first.
    pub(crate) fn leave_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settle_instruction_editor(HeldNavigation::Leave, window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        let return_route = self.settings_route.read(cx).return_route();
        self.set_route(return_route, window, cx);
        self.record_navigation(previous, cx);
    }

    /// Resumes the navigation a discard prompt held, once the changes were discarded.
    pub(crate) fn resume_held_navigation(
        &mut self,
        held: HeldNavigation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match held {
            HeldNavigation::Instruction((Some(resource_id), harness)) => {
                self.resource_editor(window, cx).update(cx, |editor, cx| {
                    editor.open_harness_instruction(harness, resource_id, window, cx);
                });
            }
            HeldNavigation::Instruction((None, _)) => {}
            HeldNavigation::Page(page) => self.set_settings_page(page, window, cx),
            HeldNavigation::Leave => self.leave_settings(window, cx),
            HeldNavigation::Route(route) => self.show_route(route, window, cx),
            HeldNavigation::NewPrompt => self.new_prompt(&NewPrompt, window, cx),
            HeldNavigation::NewContext => self.new_context(window, cx),
            HeldNavigation::Filter(filter) => self.activate_filter(filter, window, cx),
            HeldNavigation::SearchResult(target) => {
                self.open_global_search_target(target, window, cx);
            }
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

    /// Shows `route` the way its own command does.
    fn show_route(&mut self, route: Route, window: &mut Window, cx: &mut Context<Self>) {
        match route {
            Route::Resources => self.show_resources(&ShowResources, window, cx),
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
        if self.settle_instruction_editor(HeldNavigation::Filter(filter), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        if self.route(cx) != Route::Resources {
            self.set_route(Route::Resources, window, cx);
        }
        self.resource_route.update(cx, |route, cx| {
            route.set_kind_filter(filter, cx);
            route.focus_collection(window, cx);
        });
        self.record_navigation(previous, cx);
    }

    /// A source's count in Settings › Sources: the whole Library, filtered to that source's
    /// members alone, with the other filters cleared so nothing hides one of them.
    pub(crate) fn show_source_members(
        &mut self,
        filter: crate::routes::library::library_route::SourceFilter,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.navigation_location(cx);
        self.set_route(Route::Resources, window, cx);
        self.resource_route.update(cx, |route, cx| {
            // A source's members are the user's Library, not a Project's.
            route.select_workspace(WorkspaceSelection::GlobalVault, cx);
            route.clear_filters(window, cx);
            route.set_tag_filter(None, false, cx);
            route.set_source_filter(Some(filter), cx);
            route.focus_collection(window, cx);
        });
        self.record_navigation(previous, cx);
    }

    pub(crate) fn show_setup(
        &mut self,
        _: &ShowSetup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::Route(Route::Setup), window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        let settings_return = (self.route(cx) == Route::Settings)
            .then(|| self.settings_route.read(cx).return_route());
        drop(self.change_setup_preference(
            desktop_app::preference_writer::SetupPreferenceChange::Seen,
            cx,
        ));
        // Setup starts over at its first step; after a skip, adding waits for the choices again.
        let skipped = self.setup_route.update(cx, |route, cx| {
            route.restart_steps(cx);
            route.set_settings_return(settings_return);
            let skipped = route.session().state() == SetupState::Skipped;
            if skipped {
                route.update_session(SetupSession::await_choices, cx);
            }
            skipped
        });
        self.set_route(Route::Setup, window, cx);
        let setup_focus_handle = self.setup_route.focus_handle(cx);
        setup_focus_handle.focus(window, cx);
        if skipped || self.setup_route.read(cx).session().state() == SetupState::Error {
            drop(self.change_setup_preference(
                desktop_app::preference_writer::SetupPreferenceChange::Resumed,
                cx,
            ));
            self.library
                .update(cx, |library, cx| library.retry_setup(window, cx));
        }
        self.record_navigation(previous, cx);
    }

    /// Leaves Setup opened again for where it was opened, as Back would; with nothing to go back
    /// to, the Library.
    pub(crate) fn leave_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings_return = self.setup_route.read(cx).settings_return();
        match self.shell_state().update(cx, ShellState::go_back) {
            Some(location) => self.restore_navigation_location(location, window, cx),
            None => self.show_resources(&ShowResources, window, cx),
        }
        if let Some(route) = settings_return.filter(|_| self.route(cx) == Route::Settings) {
            self.settings_route
                .update(cx, |settings, cx| settings.set_return_route(route, cx));
        }
    }

    pub(crate) fn skip_setup(
        &mut self,
        _: &SkipSetup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::SkipSetup, window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        self.setup_route.update(cx, |route, cx| {
            route.update_session(SetupSession::skip, cx);
            cx.notify();
        });
        drop(self.change_setup_preference(
            desktop_app::preference_writer::SetupPreferenceChange::Skipped,
            cx,
        ));
        self.set_route(Route::Resources, window, cx);
        self.record_navigation(previous, cx);
    }

    pub(crate) fn return_to_library(
        &mut self,
        _: &ReturnToLibrary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::ReturnToLibrary, window, cx) {
            return;
        }
        let previous = self.navigation_location(cx);
        let completed = self.setup_route.update(cx, |route, cx| {
            let completed = route.update_session(SetupSession::complete_without_resources, cx);
            cx.notify();
            completed || route.session().state() == SetupState::Complete
        });
        if completed {
            drop(self.change_setup_preference(
                desktop_app::preference_writer::SetupPreferenceChange::Completed,
                cx,
            ));
            // Adoption already publishes the read model and requests its resource page.
            // Keep that live session when opening the Library after setup.
        }
        self.set_route(Route::Resources, window, cx);
        self.focus_library_collection(window, cx);
        self.record_navigation(previous, cx);
    }
}
