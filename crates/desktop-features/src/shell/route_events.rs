//! The pane and route events the shell handles because they switch routes or are recorded in
//! navigation history: sidebar destinations, the collection's selection and filter choices, a
//! saved or imported Resource, and a confirmed global search result.

use crate::actions::NewPrompt;
use crate::routes::library::library_collection_view::toolbar::ResourceFilterProperty;
use crate::routes::library::library_collection_view::{
    CreateIntent, ResourceCollectionEvent, ResourceRowAction,
};
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::editor_controller::{
    ResourceEditorController, ResourceEditorEvent,
};
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::search::global_search_route::{GlobalSearchRoute, GlobalSearchTarget};
use crate::routes::settings::settings_route::HeldNavigation;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::shell::navigation::SettingsPage;
use crate::shell::primary_sidebar::PrimarySidebarEvent;
use desktop_app::navigation::Route;
use gpui::{Context, Window};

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
            PrimarySidebarEvent::ShowTag(tag) => self.show_tag(tag.clone(), window, cx),
            PrimarySidebarEvent::OpenAccount => {
                self.open_settings_page(SettingsPage::Account, window, cx);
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

    /// Applies the collection's choices that navigation history records or that open another
    /// route. The Resources route applies the rest itself.
    #[allow(clippy::too_many_lines)] // One arm per collection event, read top to bottom.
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
                        route.clear_detail(cx);
                        route.request_detail(window, cx);
                    } else {
                        route.close_inspector(cx);
                    }
                });
                self.record_navigation(previous, cx);
            }
            ResourceCollectionEvent::KindFilter {
                filter,
                clear_harness,
            } => {
                if *clear_harness {
                    self.resource_route
                        .update(cx, |route, cx| route.set_harness_filter(None, cx));
                }
                self.activate_filter(*filter, window, cx);
            }
            ResourceCollectionEvent::HarnessFilter {
                harness,
                reset_kind,
            } => {
                if *reset_kind {
                    self.activate_filter(KindFilter::All, window, cx);
                }
                self.resource_route
                    .update(cx, |route, cx| route.set_harness_filter(*harness, cx));
            }
            ResourceCollectionEvent::FilterOperator { property, operator } => {
                let previous = self.navigation_location(cx);
                self.library_route.update(cx, |route, cx| {
                    match property {
                        ResourceFilterProperty::Resource => route.set_kind_operator(*operator),
                        ResourceFilterProperty::Harness => route.set_harness_operator(*operator),
                    }
                    cx.notify();
                });
                self.resource_route.update(cx, ResourceRoute::reset_query);
                self.record_navigation(previous, cx);
                self.focus_library_collection(window, cx);
            }
            ResourceCollectionEvent::ManageHarnesses => {
                self.open_settings_page(SettingsPage::Harnesses, window, cx);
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
            | ResourceCollectionEvent::DismissAutoSyncNotice
            | ResourceCollectionEvent::OpenSelected
            | ResourceCollectionEvent::RemoveHarnessFilter
            | ResourceCollectionEvent::AttentionFilter(_)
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
            | ResourceCollectionEvent::TagSelected { .. }
            | ResourceCollectionEvent::SwitchTag { .. }
            | ResourceCollectionEvent::RenameTag
            | ResourceCollectionEvent::RemoveTag => {}
        }
    }

    /// Shows what a save or an import committed on the Resources route, and continues the
    /// Settings navigation a discard prompt held back.
    pub(crate) fn handle_resource_editor_event(
        &mut self,
        event: &ResourceEditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ResourceEditorEvent::Saved {
                resource_id,
                return_scope,
                read_model,
            } => {
                let previous = self.navigation_location(cx);
                self.library_route.update(cx, |route, cx| {
                    route.accept_status(read_model.clone());
                    route.set_kind_filter(*return_scope);
                    cx.notify();
                });
                let search = self.library_route.read(cx).model().search.clone();
                search.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
                self.set_route(Route::Resources, window, cx);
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
                self.library_route.update(cx, |route, cx| {
                    route.accept_status(read_model.clone());
                    cx.notify();
                });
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

    /// Shows an imported Resource on the unfiltered Resources route, its details closed.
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
        self.library_route.update(cx, |route, cx| {
            route.set_kind_filter(KindFilter::All);
            cx.notify();
        });
        self.set_route(Route::Resources, window, cx);
        self.resource_route
            .update(cx, |route, cx| route.set_inspector_visible(false, cx));
        let search = self.library_route.read(cx).model().search.clone();
        search.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.record_navigation(previous, cx);
    }

    /// Opens a confirmed global search result: a Prompt in Prompts, or a Resource's details on
    /// the unfiltered Resources route.
    pub(crate) fn open_global_search_target(
        &mut self,
        target: GlobalSearchTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settle_instruction_editor(HeldNavigation::SearchResult(target.clone()), window, cx)
        {
            return;
        }
        let previous = self.navigation_location(cx);
        let resource_id = match target {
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
        if self.route(cx) != Route::Resources {
            self.set_route(Route::Resources, window, cx);
        }
        self.library_route.update(cx, |route, cx| {
            route.set_kind_filter(KindFilter::All);
            cx.notify();
        });
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id), cx);
            route.set_inspector_visible(true, cx);
        });
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
        self.resource_route
            .update(cx, |route, cx| route.request_detail(window, cx));
        self.record_navigation(previous, cx);
    }

    /// Edit from Usage: opens the Resource in the Library, as a row's name does, then its
    /// editor once the detail is loaded, as the Library's Edit would. Usage adds no rules.
    pub(crate) fn open_resource_for_edit(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_global_search_target(
            GlobalSearchTarget::LibraryResource(resource_id.clone()),
            window,
            cx,
        );
        self.edit_when_loaded = Some(resource_id);
        // This selection is meant to stay.
        self.selection_borrowed_by_usage = None;
        self.edit_if_waiting(window, cx);
    }

    /// A name or Edit in Usage. User-wide instructions open in their editor over Usage, since
    /// the Library never lists them; anything else opens in the Library, and with `edit` its
    /// editor too.
    pub(crate) fn open_from_usage(
        &mut self,
        resource_id: domain::identifiers::ResourceId,
        edit: bool,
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
        } else if edit {
            self.open_resource_for_edit(resource_id, window, cx);
        } else {
            self.open_global_search_target(
                GlobalSearchTarget::LibraryResource(resource_id),
                window,
                cx,
            );
        }
    }

    /// Opens the editor for the Resource Usage asked to edit, once it is the loaded selection.
    /// Another selection drops the wait.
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

    /// Gives the Library back the selection Usage borrowed; the open editor keeps its own state.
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
