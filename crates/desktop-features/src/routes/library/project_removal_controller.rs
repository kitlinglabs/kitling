//! Remove project: asks, then removes the selected Project from Kitling.

use super::LibrarySessionController;
use crate::routes::library::library_route::LibraryRoute;
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

pub(crate) const REMOVE_PROJECT_DETAIL: &str = "Kitling removes the copies it added to this \
repository and forgets the project on this Mac. Skills added only to this project are turned off. \
The repository's own files stay where they are.";
const REMOVE_PROJECT_FAILED: &str = "Couldn't remove the project. Try again.";
pub(crate) const REMOVE_PROJECT_CONFIRM: &str = "Remove project";

pub(crate) fn remove_project_title(name: &str) -> String {
    format!("Remove “{name}” from Kitling?")
}

impl LibrarySessionController {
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
            .read(cx)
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
                if !this.session.read(cx).same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::ProjectRemoved { .. },
                        ..
                    }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            // Another Project can be shown by now; only the removed one is left.
                            route.accept_project_catalog(&read_model.projects);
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

#[cfg(test)]
mod tests {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use desktop_app::workspace_selection::WorkspaceSelection;

    #[gpui::test]
    fn removing_a_project_leaves_the_one_opened_meanwhile(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        for name in ["first-app", "second-app"] {
            let folder = root.path().join(name);
            std::fs::create_dir(&folder).unwrap_or_else(|error| panic!("{error}"));
            view.update_in(cx, |view, window, cx| {
                view.library.update(cx, |library, cx| {
                    library.add_project_from_path(&folder, window, cx);
                });
            });
            settle_library(cx);
            cx.executor()
                .advance_clock(std::time::Duration::from_secs(5));
            settle_library(cx);
        }
        let id_of = |name: &str, cx: &gpui::VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let projects = &view.library_route.read(cx).model().projects;
                projects
                    .iter()
                    .find(|project| project.name == name)
                    .map_or_else(
                        || panic!("{name} was not added: {projects:?}"),
                        |project| project.id.clone(),
                    )
            })
        };
        let (removed, opened) = (id_of("first-app", cx), id_of("second-app", cx));
        let selected = |cx: &gpui::VisualTestContext| {
            view.read_with(cx, |view, cx| {
                let route = view.library_route.read(cx);
                route.model().workspace_selection.clone()
            })
        };
        let remove = |id: &str, then: Option<&str>, cx: &mut gpui::VisualTestContext| {
            view.update_in(cx, |view, window, cx| {
                view.show_project(id.to_owned(), window, cx);
                view.library.update(cx, |library, cx| {
                    library.remove_project(id.to_owned(), window, cx);
                });
                if let Some(then) = then {
                    view.show_project(then.to_owned(), window, cx);
                }
            });
            settle_library(cx);
        };

        remove(&removed, Some(&opened), cx);
        assert_eq!(selected(cx), WorkspaceSelection::Project(opened.clone()));

        remove(&opened, None, cx);
        assert_eq!(selected(cx), WorkspaceSelection::GlobalVault);
    }
}
