//! Drives the Copy to your other agents sheet: opens from a Project page's banner, reads the
//! summary off the foreground, and submits the trust grant through the write FIFO. Adding a
//! Project never opens it: the Project's page says what waits and offers it.

use super::super::project_trust::{ProjectTrustSheet, TrustProjectRef};
use super::super::project_trust_presenters::trust_project_title;
use super::super::project_trust_sheet::{PROJECT_TRUST_SHEET_WIDTH, ProjectTrustSheetView};
use super::super::sheet_dialogs::Sheet;
use super::LibrarySessionController;
use crate::routes::library::library_route::LibraryRoute;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{AppContext as _, Context, Focusable as _, ParentElement as _, Styled as _, Window, px};
use gpui_component::WindowExt as _;
use runtime::outcomes::{LibraryMutationFailureKind, LibraryMutationUpdate};

impl LibrarySessionController {
    /// Opens the sheet for the Project whose page is shown, from its banner.
    pub(crate) fn review_project_trust(&self, window: &mut Window, cx: &mut Context<Self>) {
        let route = self.library_route.read(cx).model();
        let Some(project) = route
            .workspace_selection
            .project_id()
            .and_then(|id| route.projects.iter().find(|project| project.id == id))
            .map(|project| TrustProjectRef {
                id: project.id.clone(),
                name: project.name.clone(),
            })
        else {
            return;
        };
        if self.project_trust.read(cx).is_shown() {
            return;
        }
        self.reload_project_trust(project.clone(), window, cx);
        self.open_project_trust_sheet(&project.name, window, cx);
    }

    /// "Try again" after the summary could not be read.
    pub(crate) fn retry_project_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.project_trust.read(cx).project() {
            self.reload_project_trust(project, window, cx);
        }
    }

    /// Shows the sheet loading in place and reads `project`'s summary again.
    fn reload_project_trust(
        &self,
        project: TrustProjectRef,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.project_trust.update(cx, |sheet, cx| {
            sheet.begin_loading(project.clone(), cx);
        });
        self.read_project_trust(project, window, cx);
    }

    /// Reads `project`'s summary off the foreground and hands it to the sheet.
    fn read_project_trust(
        &self,
        project: TrustProjectRef,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(library) = self
            .session
            .subscription()
            .map(|subscription| subscription.library_id().clone())
        else {
            self.project_trust.update(cx, |sheet, cx| {
                sheet.receive(
                    &project.id,
                    Err(SupervisorRequestError::NotOpen.to_string()),
                    cx,
                );
            });
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_project_trust(&library, project.id.clone(), cx);
        let started = self.session.begin_operation();
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await.map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                // Another Library's project can have this id, and its answer fill the sheet.
                if !this.session.same_library(started) {
                    return;
                }
                this.project_trust
                    .update(cx, |sheet, cx| sheet.receive(&project.id, result, cx));
            });
        })
        .detach();
    }

    pub(super) fn open_project_trust_sheet(
        &self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let controller = cx.entity();
        let sheet = self.project_trust.clone();
        let body =
            cx.new(|cx| ProjectTrustSheetView::new(sheet, controller.downgrade(), window, cx));
        let title = trust_project_title(name);
        let focus = body.read(cx).focus_handle(cx);
        // Escape cancels, except while a trust grant is in flight.
        let cancel = std::rc::Rc::new(super::tracked_cancel(self.sheet_dialogs(), move |_, cx| {
            controller.update(cx, |this, cx| {
                this.project_trust.update(cx, ProjectTrustSheet::close);
                !this.project_trust.read(cx).is_shown()
            })
        }));
        let opened = cancel.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let cancel = cancel.clone();
            dialog
                .title(title.clone())
                .accessibility_label(title.clone())
                .w(px(PROJECT_TRUST_SHEET_WIDTH))
                .px(px(28.))
                .py(px(28.))
                .close_button(false)
                .overlay_closable(false)
                .child(body.clone())
                // A bare Return never grants trust: Trust takes a click, Space, or ⌘Return.
                .on_ok(|_, _, _| false)
                .on_cancel(move |_, window, cx| cancel.call(window, cx))
        });
        super::track_dialog(
            self.sheet_dialogs(),
            Sheet::ProjectTrust,
            opened.dialog(),
            window,
            cx,
        );
        focus.focus(window, cx);
    }

    /// "Not now": closes the sheet; the Project stays untrusted and nothing is copied.
    pub(crate) fn dismiss_project_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_trust.update(cx, ProjectTrustSheet::close);
        if !self.project_trust.read(cx).is_shown() {
            self.close_sheet(Sheet::ProjectTrust, window, cx);
        }
    }

    /// Submits the trust grant for exactly the summary shown. The sheet stays busy until the
    /// mutation answers.
    pub(crate) fn trust_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(grant) = self
            .project_trust
            .update(cx, ProjectTrustSheet::begin_trust)
        else {
            return;
        };
        let operation = match self.session.submit_mutation(LibraryMutation::TrustProject {
            project_id: grant.project_id,
            resources: grant.resources,
            scripts: grant.scripts,
        }) {
            Ok(operation) => operation,
            Err(error) => {
                // Shown in the sheet, never as a toast.
                tracing::warn!(?error, "could not submit a Project trust grant");
                self.project_trust
                    .update(cx, ProjectTrustSheet::trust_failed);
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The switch closed this grant's sheet. A sheet open now is the new Library's.
                if !this.session.same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::ProjectTrusted { .. },
                        ..
                    }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_project_catalog(&read_model.projects);
                            route.accept_status(read_model);
                        });
                        this.project_trust.update(cx, ProjectTrustSheet::trusted);
                        this.close_sheet(Sheet::ProjectTrust, window, cx);
                    }
                    // The files changed since they were shown: show them again, and say so.
                    Ok(LibraryMutationUpdate::Error(error))
                        if error.kind() == LibraryMutationFailureKind::Conflict =>
                    {
                        tracing::info!(%error, "a Project changed while it was reviewed");
                        let reload = this
                            .project_trust
                            .update(cx, ProjectTrustSheet::files_changed_since_review);
                        if let Some(project) = reload {
                            this.read_project_trust(project, window, cx);
                        }
                    }
                    other => {
                        if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                            tracing::warn!(%error, "could not trust a Project");
                        }
                        this.project_trust
                            .update(cx, ProjectTrustSheet::trust_failed);
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "project_trust_controller_tests.rs"]
mod tests;
