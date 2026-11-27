//! Remove project: asks, then removes the selected Project from Kitling.

use super::LibrarySessionController;
use crate::routes::library::library_route::LibraryRoute;
use desktop_app::workspace_selection::WorkspaceSelection;
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

/// What the confirmation says stays, so nobody fears for the repository.
pub(crate) const REMOVE_PROJECT_DETAIL: &str = "Kitling removes the copies it added to this \
repository and forgets the project on this Mac. The repository's own files stay where they are.";
/// What a removal that did not happen says.
const REMOVE_PROJECT_FAILED: &str = "Couldn't remove the project. Try again.";
/// The confirmation's destructive button.
pub(crate) const REMOVE_PROJECT_CONFIRM: &str = "Remove project";

/// The confirmation's title for the Project called `name`.
pub(crate) fn remove_project_title(name: &str) -> String {
    format!("Remove “{name}” from Kitling?")
}

impl LibrarySessionController {
    /// Asks before removing the selected Project; does nothing when no Project is selected.
    pub(crate) fn remove_selected_project(&self, window: &mut Window, cx: &mut Context<Self>) {
        let route = self.library_route.read(cx).model();
        let Some(project) = route.workspace_selection.project_id().and_then(|id| {
            route
                .projects
                .iter()
                .find(|project| project.id == id)
                .cloned()
        }) else {
            return;
        };
        let confirmation = window.prompt(
            gpui::PromptLevel::Critical,
            &remove_project_title(&project.name),
            Some(REMOVE_PROJECT_DETAIL),
            &[
                gpui::PromptButton::cancel("Cancel"),
                gpui::PromptButton::ok(REMOVE_PROJECT_CONFIRM),
            ],
            cx,
        );
        let project_id = project.id;
        cx.spawn_in(window, async move |this, cx| {
            if matches!(confirmation.await, Ok(1)) {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.remove_project(project_id, window, cx);
                });
            }
        })
        .detach();
    }

    fn remove_project(&self, project_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let operation = match self
            .session
            .submit_mutation(LibraryMutation::RemoveProject { project_id })
        {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit removing a Project");
                window.push_notification(Notification::warning(REMOVE_PROJECT_FAILED), cx);
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.session.same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::ProjectRemoved { .. },
                        ..
                    }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.set_workspace_selection(WorkspaceSelection::GlobalVault);
                            route.accept_status(read_model);
                        });
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        tracing::warn!(%error, "could not remove a Project");
                        window.push_notification(Notification::warning(REMOVE_PROJECT_FAILED), cx);
                    }
                    Err(error) => {
                        tracing::warn!(?error, "removing a Project stopped without an answer");
                        window.push_notification(Notification::warning(REMOVE_PROJECT_FAILED), cx);
                    }
                    _ => {}
                }
            });
        })
        .detach();
    }
}
