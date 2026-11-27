//! Suggested Projects on the window's Library session: asking for them when the Library's
//! Projects change, and "Don't suggest".

use super::LibrarySessionController;
use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use desktop_app::preference_writer;
use desktop_app::supervisor::ApplicationSupervisor;
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use std::path::{Path, PathBuf};

impl LibrarySessionController {
    /// Asks for suggested Projects again when the Library's Projects differ from the last ask:
    /// once the Library opens, and after a Project is added or removed. The read runs in the
    /// background; a newer ask replaces an older one still running.
    pub(crate) fn refresh_project_suggestions(&mut self, cx: &mut Context<Self>) {
        let projects = self
            .library_route
            .read(cx)
            .model()
            .projects
            .iter()
            .map(|project| PathBuf::from(&project.path))
            .collect::<Vec<_>>();
        if self.project_suggestions_for.as_ref() == Some(&projects) {
            return;
        }
        let Some(handle) = cx
            .try_global::<ApplicationSupervisor>()
            .map(ApplicationSupervisor::handle)
        else {
            return;
        };
        self.project_suggestions_for = Some(projects.clone());
        let dismissed = preference_writer::dismissed_project_suggestions(cx);
        let read = handle.project_suggestions(projects, dismissed, cx);
        self.project_suggestions_task = Some(cx.spawn(async move |this, cx| {
            let suggestions = read.await;
            let _ = this.update(cx, |this, cx| {
                LibraryRoute::mutate(&this.library_route, cx, |route| {
                    route.accept_project_suggestions(suggestions);
                });
            });
        }));
    }

    /// Stops suggesting `path` ("Don't suggest"): it leaves the sidebar at once and the choice
    /// is saved with the preferences. A failed save is told, and the folder stays hidden for
    /// this session.
    pub(crate) fn dismiss_project_suggestion(
        &self,
        path: &Path,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.forget_project_suggestion(path);
        });
        let saved = preference_writer::dismiss_project_suggestion(path.to_path_buf(), cx);
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = saved.await {
                let _ = cx.update(|window, cx| {
                    let message =
                        user_operation_error("stop suggesting this folder", &error.to_string());
                    window.push_notification(Notification::error(message), cx);
                });
            }
        })
        .detach();
    }

    /// Forgets which Projects suggestions were last asked for, so the next Library's status
    /// asks again.
    pub(crate) fn reset_project_suggestions(&mut self, cx: &mut Context<Self>) {
        self.project_suggestions_for = None;
        self.project_suggestions_task = None;
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.accept_project_suggestions(Vec::new());
        });
    }
}
