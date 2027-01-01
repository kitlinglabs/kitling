//! The pane and route events the shell handles because they switch routes or are recorded in
//! navigation history: sidebar destinations, the collection's selection and filter choices, a
//! saved or imported Resource, and a confirmed global search result.

use crate::actions::NewPrompt;
use crate::routes::library::library_collection_view::{
    CreateIntent, ResourceCollectionEvent, ResourceRowAction,
};
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::editor_controller::{
    ResourceEditorController, ResourceEditorEvent,
};
use crate::routes::search::global_search_route::{GlobalSearchRoute, GlobalSearchTarget};
use crate::routes::settings::settings_route::HeldNavigation;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::navigation::SettingsPage;
use crate::shell::primary_sidebar::PrimarySidebarEvent;
use desktop_app::navigation::Route;
use gpui::{App, Context, Window};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UsageOpen {
    View,
    Edit,
}

impl KitlingDesktop {
    pub(crate) fn handle_primary_sidebar_event(
        &mut self,
        event: &PrimarySidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            PrimarySidebarEvent::ShowProject(project_id) => {
                self.show_project(project_id.clone(), window, cx);
            }
            PrimarySidebarEvent::OpenHarnesses => {
                self.open_settings_page(SettingsPage::Harnesses, window, cx);
            }
            PrimarySidebarEvent::FinishSetup => {
                self.show_setup(&crate::actions::ShowSetup, window, cx);
            }
            PrimarySidebarEvent::OpenAccount => {
                self.open_settings_page(SettingsPage::General, window, cx);
            }
            PrimarySidebarEvent::OpenSources => {
                self.open_settings_page(SettingsPage::Sources, window, cx);
            }
            PrimarySidebarEvent::AddSuggestedProject(path) => {
                self.library.update(cx, |library, cx| {
                    library.add_project_from_path(path, window, cx);
                });
            }
            PrimarySidebarEvent::DismissSuggestion(path) => {
                self.library.update(cx, |library, cx| {
                    library.dismiss_project_suggestion(path, window, cx);
                });
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one arm per collection event, read top to bottom"
    )]
    pub(crate) fn handle_collection_event(
        &mut self,
        event: &ResourceCollectionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ResourceCollectionEvent::Select { resource_id } => {
                let previous = self.navigation_location(cx);
                self.resource_route.update(cx, |route, cx| {
                    route.select(Some(resource_id.clone()), cx);
                    route.set_inspector_visible(true, cx);
                    route.focus_collection(window, cx);
                    route.request_detail(window, cx);
                });
                self.record_navigation(previous, cx);
            }
            ResourceCollectionEvent::Navigate {
                resource_id,
                open_details,
            } => {
                let previous = self.navigation_location(cx);
                self.resource_route.update(cx, |route, cx| {
                    if let Some(resource_id) = resource_id.clone() {
                        route.select(Some(resource_id), cx);
                        route.set_inspector_visible(*open_details, cx);
                        route.request_detail(window, cx);
                    } else {
                        route.close_inspector(cx);
                    }
                });
                self.record_navigation(previous, cx);
            }
            ResourceCollectionEvent::KindFilter(filter) => {
                self.activate_filter(*filter, window, cx);
            }
            ResourceCollectionEvent::HarnessFilter(harness) => {
                self.resource_route
                    .update(cx, |route, cx| route.set_harness_filter(*harness, cx));
            }
            ResourceCollectionEvent::Create(intent) => match intent {
                CreateIntent::Resource(kind) => self.new_resource_of_kind(*kind, window, cx),
                CreateIntent::Prompt => self.new_prompt(&NewPrompt, window, cx),
                CreateIntent::Context => self.new_context(window, cx),
                CreateIntent::Import => {
                    self.resource_editor(window, cx).update(cx, |_, cx| {
                        ResourceEditorController::import_resource(window, cx);
                    });
                }
            },
            ResourceCollectionEvent::RowAction(ResourceRowAction::Edit { resource_id }) => {
                let previous = self.navigation_location(cx);
                self.resource_route.update(cx, |route, cx| {
                    route.open_row_for_edit(resource_id.clone(), window, cx);
                });
                self.record_navigation(previous, cx);
            }
            ResourceCollectionEvent::RowAction(ResourceRowAction::VersionHistory {
                resource_id,
            }) => {
                let previous = self.navigation_location(cx);
                self.resource_route.update(cx, |route, cx| {
                    route.open_row_version_history(resource_id.clone(), window, cx);
                });
                self.record_navigation(previous, cx);
            }
            ResourceCollectionEvent::RowAction(_)
            | ResourceCollectionEvent::OpenSelected
            | ResourceCollectionEvent::RemoveHarnessFilter
            | ResourceCollectionEvent::OffFilter(_)
            | ResourceCollectionEvent::ClearFilters
            | ResourceCollectionEvent::PageRequested
            | ResourceCollectionEvent::LoadMore
            | ResourceCollectionEvent::RetryResourcePage
            | ResourceCollectionEvent::Reload
            | ResourceCollectionEvent::SelectingStarted
            | ResourceCollectionEvent::DeleteSelected
            | ResourceCollectionEvent::TurnOffSelected
            | ResourceCollectionEvent::TagFilter(_)
            | ResourceCollectionEvent::RemoveSourceFilter
            | ResourceCollectionEvent::NotSyncedFilter(_)
            | ResourceCollectionEvent::RowFix(_)
            | ResourceCollectionEvent::TagSelected { .. } => {}
        }
    }

    pub(crate) fn handle_resource_editor_event(
        &mut self,
        event: &ResourceEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ResourceEditorEvent::Saved {
                resource_id,
                created,
                read_model,
            } => {
                let previous = self.navigation_location(cx);
                let route = self.route_showing_saved(*created, cx);
                crate::routes::library::library_route::LibraryRoute::mutate(
                    &self.library_route,
                    cx,
                    |route_state| {
                        route_state.accept_status(read_model.clone());
                        // A Project's tab that would hide the new Resource gives way to All.
                        if route == Route::Project
                            && created.is_some_and(|kind| {
                                route_state.model().kind_filter.resource_kind() != Some(kind)
                            })
                        {
                            route_state.set_kind_filter(KindFilter::All);
                        }
                    },
                );
                self.set_route(route, window, cx);
                let search = self.library_route.read(cx).model().search.clone();
                search.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
                self.library
                    .update(cx, LibrarySessionController::request_library_resource_page);
                self.resource_route.update(cx, |route, cx| {
                    route.select_saved(resource_id.clone(), cx);
                    route.clear_detail(cx);
                    route.request_detail(window, cx);
                });
                self.record_navigation(previous, cx);
            }
            ResourceEditorEvent::Imported {
                resource_id,
                read_model,
            } => {
                crate::routes::library::library_route::LibraryRoute::mutate(
                    &self.library_route,
                    cx,
                    |route| {
                        route.accept_status(read_model.clone());
                    },
                );
                self.library
                    .update(cx, LibrarySessionController::request_library_resource_page);
                let held = HeldNavigation::Imported(resource_id.clone());
                if !self.settle_instruction_editor(held, window, cx) {
                    self.show_imported(resource_id.clone(), window, cx);
                }
            }
            ResourceEditorEvent::Discarded { resume } => {
                if let Some(held) = resume.clone() {
                    self.resume_held_navigation(held, window, cx);
                }
            }
        }
    }

    pub(crate) fn show_imported(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.navigation_location(cx);
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
        });
        // An import may bring any kind; the Skills page shows the usual one.
        self.set_route(Route::Skills, window, cx);
        self.resource_route
            .update(cx, |route, cx| route.set_inspector_visible(false, cx));
        let search = self.library_route.read(cx).model().search.clone();
        search.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
        self.record_navigation(previous, cx);
    }

    pub(crate) fn open_global_search_target(
        &mut self,
        target: GlobalSearchTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Opening a page settles an open editor and records the visit itself.
        let is_page = matches!(
            target,
            GlobalSearchTarget::Page(_) | GlobalSearchTarget::Settings(_)
        );
        if !is_page
            && self.settle_instruction_editor(
                HeldNavigation::SearchResult(target.clone()),
                window,
                cx,
            )
        {
            return;
        }
        let previous = self.navigation_location(cx);
        let resource_id = match target {
            GlobalSearchTarget::Page(route) => {
                self.global_search_route
                    .update(cx, GlobalSearchRoute::dismiss);
                self.show_route(route, window, cx);
                return;
            }
            GlobalSearchTarget::Settings(page) => {
                self.global_search_route
                    .update(cx, GlobalSearchRoute::dismiss);
                self.open_settings_page(page, window, cx);
                return;
            }
            GlobalSearchTarget::LibraryResource(id) => id,
            GlobalSearchTarget::Prompt(id) => {
                self.global_search_route
                    .update(cx, GlobalSearchRoute::dismiss);
                self.set_route(Route::Prompts, window, cx);
                self.prompt_view(window, cx)
                    .update(cx, |view, cx| view.edit_prompt(&id, window, cx));
                self.record_navigation(previous, cx);
                return;
            }
            GlobalSearchTarget::Context(id) => {
                self.global_search_route
                    .update(cx, GlobalSearchRoute::dismiss);
                self.set_route(Route::Contexts, window, cx);
                self.context_view(window, cx).update(cx, |view, cx| {
                    view.open_collection(id.as_str(), window, cx);
                });
                self.record_navigation(previous, cx);
                return;
            }
        };
        self.global_search_route.update(cx, |route, cx| {
            route.close();
            cx.notify();
        });
        let page = self.page_listing(&resource_id, cx);
        self.show_resource_on(page, resource_id, window, cx);
        self.record_navigation(previous, cx);
    }

    /// Selects a Resource on `page` with its details open. The selection waits for the page to
    /// list it, so a page still loading does not drop it.
    fn show_resource_on(
        &mut self,
        page: Route,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.route(cx) != page {
            self.set_route(page, window, cx);
        }
        self.resource_route.update(cx, |route, cx| {
            route.select_saved(resource_id, cx);
            route.set_inspector_visible(true, cx);
        });
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
        self.resource_route
            .update(cx, |route, cx| route.request_detail(window, cx));
    }

    /// Opening a Resource by id alone guesses its page; once its details arrive, a Resource of
    /// another single-kind page moves there, in place of the guess in Back/Forward history.
    pub(crate) fn follow_detail_to_its_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let route = self.route(cx);
        if crate::shell::navigation::page_kind(route).is_none() {
            return;
        }
        let Some((resource_id, kind)) = self
            .resource_route
            .read(cx)
            .selected_detail()
            .map(|detail| (detail.resource.id.clone(), detail.resource.kind))
        else {
            return;
        };
        // Instructions have no single-kind page of the Library's.
        if kind == domain::resource::ResourceKind::Instruction {
            return;
        }
        let page = crate::shell::navigation::page_for_kind(kind);
        if page == route {
            return;
        }
        let history_open = self
            .resource_route
            .read(cx)
            .version_history()
            .read(cx)
            .is_open();
        self.show_resource_on(page, resource_id, window, cx);
        if history_open {
            self.resource_route.update(cx, |route, cx| {
                route.open_version_history(None, window, cx);
            });
        }
        let location = self.navigation_location(cx);
        self.shell_state()
            .update(cx, |state, cx| state.replace_current(location, cx));
    }

    /// The page a saved Resource shows on: a Project's own page when one is open, the page of a
    /// new Resource's kind, or, after an edit, the Library page already showing.
    fn route_showing_saved(
        &self,
        created: Option<domain::resource::ResourceKind>,
        cx: &App,
    ) -> Route {
        let current = self.route(cx);
        match created {
            _ if current == Route::Project => Route::Project,
            Some(kind) => crate::shell::navigation::page_for_kind(kind),
            None if current.is_library() => current,
            None => Route::Skills,
        }
    }

    /// The page to open a Resource on before its details say its kind: the kind global search
    /// listed it with, else the single-kind page already showing, else Skills.
    /// [`Self::follow_detail_to_its_page`] corrects a guess once the details arrive.
    fn page_listing(&self, resource_id: &domain::identifiers::ResourceId, cx: &App) -> Route {
        let searched = self
            .global_search_route
            .read(cx)
            .listed_kind(resource_id)
            .filter(|kind| *kind != domain::resource::ResourceKind::Instruction);
        let current = self.route(cx);
        match searched {
            Some(kind) => crate::shell::navigation::page_for_kind(kind),
            None if crate::shell::navigation::page_kind(current).is_some() => current,
            None => Route::Skills,
        }
    }

    pub(crate) fn open_resource_for_edit(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_resource(resource_id.clone(), window, cx);
        self.edit_when_loaded = Some(resource_id);
        // This selection is meant to stay.
        self.selection_borrowed_by_usage = None;
        self.edit_if_waiting(window, cx);
    }

    /// A name or Edit in Usage. User-wide instructions open in their editor over Usage, since
    /// the Library never lists them; anything else opens in the Library, and with
    /// [`UsageOpen::Edit`] its editor too.
    pub(crate) fn open_from_usage(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        mode: UsageOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let global_instruction =
            crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
                self.library_route
                    .read(cx)
                    .model()
                    .library_status_read_model
                    .as_deref(),
                None,
            )
            .iter()
            .any(|entry| entry.id == resource_id);
        if global_instruction {
            // Borrows the selection only to load the detail the editor is built from.
            let previous = self.resource_route.read(cx).selected_id_cloned(cx);
            self.selection_borrowed_by_usage = Some((resource_id.clone(), previous));
            self.resource_route.update(cx, |route, cx| {
                route.select(Some(resource_id.clone()), cx);
                route.request_detail(window, cx);
            });
            self.edit_when_loaded = Some(resource_id);
            self.edit_if_waiting(window, cx);
        } else {
            match mode {
                UsageOpen::Edit => self.open_resource_for_edit(resource_id, window, cx),
                UsageOpen::View => self.open_resource(resource_id, window, cx),
            }
        }
    }

    pub(crate) fn edit_if_waiting(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(waiting) = self.edit_when_loaded.clone() else {
            return;
        };
        let route = self.resource_route.read(cx);
        if route.selected_id(cx) != Some(&waiting) {
            self.edit_when_loaded = None;
            // The newer selection stands.
            self.selection_borrowed_by_usage = None;
            return;
        }
        if route
            .selected_detail()
            .is_none_or(|detail| detail.resource.id != waiting)
        {
            return;
        }
        self.edit_when_loaded = None;
        self.resource_editor(window, cx)
            .update(cx, |editor, cx| editor.edit_resource(window, cx));
        self.restore_selection_after_usage_edit(window, cx);
    }

    pub(crate) fn restore_selection_after_usage_edit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((borrowed, previous)) = self.selection_borrowed_by_usage.take() else {
            return;
        };
        self.resource_route.update(cx, |route, cx| {
            if route.selected_id(cx) != Some(&borrowed) {
                return;
            }
            let reload = previous.is_some();
            if route.select(previous, cx) && reload {
                route.request_detail(window, cx);
            }
        });
    }
}
