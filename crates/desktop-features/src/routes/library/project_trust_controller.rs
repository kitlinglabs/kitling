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
use gpui::{AppContext as _, Context, Focusable as _, IntoElement as _, Window, px};
use runtime::outcomes::{LibraryMutationFailureKind, LibraryMutationUpdate};

impl LibrarySessionController {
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

    pub(crate) fn retry_project_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self.project_trust.read(cx).project() {
            self.reload_project_trust(project, window, cx);
        }
    }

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
        let dialogs = self.sheet_dialogs().clone();
        let close_dialogs = dialogs.clone();
        let slot: std::rc::Rc<std::cell::RefCell<Option<gpui::AnyWindowHandle>>> =
            std::rc::Rc::default();
        let close_slot = slot.clone();
        // Escape cancels, except while a trust grant is in flight.
        let footer_body = body.clone();
        let spec = crate::shell::native_sheet::NativeSheetSpec::new(
            title,
            gpui::size(px(PROJECT_TRUST_SHEET_WIDTH), px(340.)),
            move |_, _| body.clone().into_any_element(),
        )
        .id("project-trust-sheet-window")
        .min_size(gpui::size(px(400.), px(260.)))
        .resizable(true)
        .scrollable_body(true)
        .footer(move |_, cx| ProjectTrustSheetView::footer_element(&footer_body, cx))
        .on_ok(|_, _| false)
        .on_cancel(move |_, cx| {
            controller.update(cx, |this, cx| {
                this.project_trust.update(cx, ProjectTrustSheet::close);
                !this.project_trust.read(cx).is_shown()
            })
        })
        .on_close(move |cx| {
            if let Some(handle) = close_slot.borrow_mut().take() {
                close_dialogs.update(cx, |dialogs, _| dialogs.forget(handle));
            }
        })
        .initial_focus(move |_, _| Some(focus.clone()));
        if let Ok(handle) = crate::shell::native_sheet::open_native_sheet(window, cx, spec) {
            super::record_native_sheet(&dialogs, Sheet::ProjectTrust, &slot, handle, cx);
        }
    }

    /// "Not now": closes the sheet; the Project stays untrusted and nothing is copied.
    pub(crate) fn dismiss_project_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.project_trust.update(cx, ProjectTrustSheet::close);
        if !self.project_trust.read(cx).is_shown() {
            self.close_sheet(Sheet::ProjectTrust, window, cx);
        }
    }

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
        if let Some(task) =
            crate::shell::native_sheet::spawn_in_host(window, cx, async move |this, cx| {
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
        {
            task.detach();
        }
    }
    pub(super) fn clear_pending_auto_trust_projects(&mut self, cx: &mut Context<Self>) {
        self.auto_trust_in_flight.clear();
        LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::clear_auto_trust_projects,
        );
    }

    fn finish_auto_trust_project(&mut self, project_id: &str, cx: &mut Context<Self>) {
        self.auto_trust_in_flight.remove(project_id);
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.finish_auto_trust_project(project_id);
        });
    }

    pub(super) fn settle_pending_auto_trust_projects(&mut self, cx: &Context<Self>) {
        let Some(library) = self
            .session
            .subscription()
            .map(|subscription| subscription.library_id().clone())
        else {
            return;
        };
        let pending = self.library_route.read(cx).auto_trusting_project_ids();
        if pending.is_empty() {
            return;
        }
        let handle = cx.global::<ApplicationSupervisor>().handle();
        for project_id in pending {
            if !self.auto_trust_in_flight.insert(project_id.clone()) {
                continue;
            }
            let read = handle.read_project_trust(&library, project_id.clone(), cx);
            let started = self.session.begin_operation();
            cx.spawn(async move |this, cx| {
                let result = read.await;
                let _ = this.update(cx, |this, cx| {
                    if !this.session.same_library(started) {
                        return;
                    }
                    let Ok(summary) = result else {
                        this.finish_auto_trust_project(&project_id, cx);
                        return;
                    };
                    // Wait if the refresh queued for this Project is still pending and no
                    // resources have been adopted yet.
                    if !summary.needs_trust {
                        let scan_pending = this.source_scan_wanted
                            || this.session.subscription().is_some_and(|subscription| {
                                subscription.source_check_progress().pending
                            });
                        this.auto_trust_in_flight.remove(&project_id);
                        if !scan_pending {
                            LibraryRoute::mutate(&this.library_route, cx, |route| {
                                route.finish_auto_trust_project(&project_id);
                            });
                        }
                        return;
                    }
                    // Clean projects (no scripts, capability fields, or unreadable files) sync
                    // automatically; flagged ones stay withheld for explicit review.
                    if !summary.is_clean() {
                        this.finish_auto_trust_project(&project_id, cx);
                        return;
                    }
                    let operation =
                        match this.session.submit_mutation(LibraryMutation::TrustProject {
                            project_id: summary.project_id,
                            resources: summary.resources,
                            scripts: summary.scripts,
                        }) {
                            Ok(operation) => operation,
                            Err(error) => {
                                tracing::warn!(?error, "could not auto-sync clean project");
                                this.finish_auto_trust_project(&project_id, cx);
                                return;
                            }
                        };
                    let (admission, receiver) = operation.into_parts();
                    let project_id_done = project_id.clone();
                    cx.spawn(async move |this, cx| {
                        let answer = receiver.recv().await;
                        let _ = this.update(cx, |this, cx| {
                            if !this.session.same_library(admission) {
                                return;
                            }
                            if let Ok(LibraryMutationUpdate::Completed {
                                read_model,
                                outcome: MutationOutcome::ProjectTrusted { .. },
                                ..
                            }) = answer
                            {
                                LibraryRoute::mutate(&this.library_route, cx, |route| {
                                    route.accept_project_catalog(&read_model.projects);
                                    route.accept_status(read_model);
                                    route.finish_auto_trust_project(&project_id_done);
                                });
                                this.auto_trust_in_flight.remove(&project_id_done);
                            } else {
                                this.finish_auto_trust_project(&project_id_done, cx);
                            }
                        });
                    })
                    .detach();
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
#[path = "project_trust_controller_tests.rs"]
mod tests;
