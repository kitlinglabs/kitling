//! Drives the Review and sync sheet: opens from a Project page's banner, reads the
//! summary off the foreground, and submits the trust grant through the write FIFO. Adding a
//! Project never opens it: the Project's page says what waits and offers it.

use super::super::project_trust::{ProjectTrustSheet, TrustProjectRef};
use super::super::project_trust_presenters::trust_project_title;
use super::super::project_trust_sheet::ProjectTrustSheetView;
use super::LibrarySessionController;
use crate::routes::library::library_route::{AutoTrust, AutoTrustRead, LibraryRoute};
use crate::shell::sheet_dialogs::Sheet;
use desktop_app::supervisor::{ApplicationSupervisor, SupervisorRequestError};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::project_trust::ProjectTrustSummary;
use gpui::{AppContext as _, Context, Focusable as _, IntoElement as _, Window};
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
        if self
            .project_trust
            .existing()
            .is_some_and(|sheet| sheet.read(cx).is_shown())
        {
            return;
        }
        // Opened first: a sheet that cannot open leaves nothing loading behind it.
        if self
            .open_project_trust_sheet(&project.name, window, cx)
            .is_ok()
        {
            self.reload_project_trust(project, window, cx);
        }
    }

    pub(crate) fn retry_project_trust(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(project) = self
            .project_trust
            .existing()
            .and_then(|sheet| sheet.read(cx).project())
        {
            self.reload_project_trust(project, window, cx);
        }
    }

    fn reload_project_trust(
        &self,
        project: TrustProjectRef,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.project_trust.entity(cx).update(cx, |sheet, cx| {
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
            .read(cx)
            .subscription()
            .map(|subscription| subscription.library_id().clone())
        else {
            if let Some(sheet) = self.project_trust.existing() {
                sheet.update(cx, |sheet, cx| {
                    sheet.receive(
                        &project.id,
                        Err(SupervisorRequestError::NotOpen.to_string()),
                        cx,
                    );
                });
            }
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_project_trust(&library, project.id.clone(), cx);
        let started = self.session.read(cx).begin_operation();
        cx.spawn_in(window, async move |this, cx| {
            let result = read.await.map_err(|error| error.to_string());
            let _ = this.update(cx, |this, cx| {
                // Another Library's project can have this id, and its answer fill the sheet.
                if !this.session.read(cx).same_library(started) {
                    return;
                }
                if let Some(sheet) = this.project_trust.existing() {
                    sheet.update(cx, |sheet, cx| sheet.receive(&project.id, result, cx));
                }
            });
        })
        .detach();
    }

    pub(super) fn open_project_trust_sheet(
        &self,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let controller = cx.entity();
        let sheet = self.project_trust.entity(cx);
        let body = cx.new(|cx| {
            ProjectTrustSheetView::new(sheet.clone(), controller.downgrade(), window, cx)
        });
        let title = gpui::SharedString::from(trust_project_title(name));
        let focus = body.read(cx).focus_handle(cx);
        let dialogs = self.sheet_dialogs().clone();
        crate::shell::sheet_dialogs::open_sheet_dialog(
            self.sheet_dialogs(),
            Sheet::ProjectTrust,
            move |_| title.clone(),
            window,
            cx,
            move |spec, _, _| {
                let footer_body = body.clone();
                let spec = spec
                    .id("project-trust-sheet-window")
                    .body(move |_, _| body.clone().into_any_element())
                    .footer(move |_, cx| ProjectTrustSheetView::footer_element(&footer_body, cx))
                    .initial_focus(move |_, _| Some(focus.clone()))
                    .on_ok(|_, _| false)
                    // Escape cancels, except while a trust grant is in flight.
                    .on_cancel(move |_, cx| {
                        controller.update(cx, |this, cx| {
                            let Some(sheet) = this.project_trust.existing() else {
                                return true;
                            };
                            sheet.update(cx, ProjectTrustSheet::close);
                            !sheet.read(cx).is_shown()
                        })
                    })
                    // However it closed (its window went with it), nothing shows any more, unless
                    // another trust sheet opened since.
                    .on_close(move |_, cx| {
                        if dialogs.read(cx).dialog(Sheet::ProjectTrust).is_none() {
                            sheet.update(cx, ProjectTrustSheet::reset);
                        }
                    });
                (spec, ())
            },
        )
    }

    /// "Not now": closes the sheet; the Project stays untrusted and nothing is synced.
    pub(crate) fn dismiss_project_trust(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.project_trust.existing().cloned() else {
            return;
        };
        sheet.update(cx, ProjectTrustSheet::close);
        if !sheet.read(cx).is_shown() {
            self.close_sheet(Sheet::ProjectTrust, cx);
        }
    }

    pub(crate) fn trust_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sheet) = self.project_trust.existing().cloned() else {
            return;
        };
        let Some(grant) = sheet.update(cx, ProjectTrustSheet::begin_trust) else {
            return;
        };
        let operation = match self
            .session
            .read(cx)
            .submit_mutation(LibraryMutation::TrustProject {
                project_id: grant.project_id,
                resources: grant.resources,
                scripts: grant.scripts,
            }) {
            Ok(operation) => operation,
            Err(error) => {
                // Shown in the sheet, never as a toast.
                tracing::warn!(?error, "could not submit a Project trust grant");
                sheet.update(cx, ProjectTrustSheet::trust_failed);
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        crate::shell::native_sheet::detach_in_host(window, cx, async move |this, cx| {
            let result = receiver.recv().await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The switch closed this grant's sheet. A sheet open now is the new Library's.
                if !this.session.read(cx).same_library(admission) {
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
                        if let Some(sheet) = this.project_trust.existing() {
                            sheet.update(cx, ProjectTrustSheet::reset);
                        }
                        this.close_sheet(Sheet::ProjectTrust, cx);
                    }
                    // The files changed since they were shown: show them again, and say so.
                    Ok(LibraryMutationUpdate::Error(error))
                        if error.kind() == LibraryMutationFailureKind::Conflict =>
                    {
                        tracing::info!(%error, "a Project changed while it was reviewed");
                        let reload = this.project_trust.existing().and_then(|sheet| {
                            sheet.update(cx, ProjectTrustSheet::files_changed_since_review)
                        });
                        if let Some(project) = reload {
                            this.read_project_trust(project, window, cx);
                        }
                    }
                    other => {
                        if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                            tracing::warn!(%error, "could not trust a Project");
                        }
                        if let Some(sheet) = this.project_trust.existing() {
                            sheet.update(cx, ProjectTrustSheet::trust_failed);
                        }
                    }
                }
            });
        });
    }

    pub(super) fn clear_pending_auto_trust_projects(&self, cx: &mut Context<Self>) {
        LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::clear_auto_trust_projects,
        );
    }

    fn finish_auto_trust_project(&self, project_id: &str, cx: &mut Context<Self>) {
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.finish_auto_trust_project(project_id);
        });
    }

    /// Reads the trust summary of every Project waiting to sync on its own; one already being
    /// read reads again once it answers.
    pub(super) fn settle_pending_auto_trust_projects(&self, cx: &mut Context<Self>) {
        if self.session.read(cx).subscription().is_none() {
            return;
        }
        let reads = LibraryRoute::mutate(
            &self.library_route,
            cx,
            LibraryRoute::start_auto_trust_reads,
        );
        for project_id in reads {
            self.read_auto_trust(project_id, cx);
        }
    }

    fn read_auto_trust(&self, project_id: String, cx: &mut Context<Self>) {
        let Some(library) = self
            .session
            .read(cx)
            .subscription()
            .map(|subscription| subscription.library_id().clone())
        else {
            self.finish_auto_trust_project(&project_id, cx);
            return;
        };
        let read = cx
            .global::<ApplicationSupervisor>()
            .handle()
            .read_project_trust(&library, project_id.clone(), cx);
        #[cfg(test)]
        self.auto_trust_reads.set(self.auto_trust_reads.get() + 1);
        let started = self.session.read(cx).begin_operation();
        cx.spawn(async move |this, cx| {
            let result = read.await;
            let _ = this.update(cx, |this, cx| {
                if !this.session.read(cx).same_library(started) {
                    return;
                }
                let answer = LibraryRoute::mutate(&this.library_route, cx, |route| {
                    route.finish_auto_trust_read(&project_id)
                });
                match answer {
                    AutoTrustRead::Use => this.auto_trust_read(project_id, result, cx),
                    AutoTrustRead::Again => this.read_auto_trust(project_id, cx),
                    AutoTrustRead::Ended => {}
                }
            });
        })
        .detach();
    }

    fn auto_trust_read(
        &self,
        project_id: String,
        result: Result<ProjectTrustSummary, SupervisorRequestError>,
        cx: &mut Context<Self>,
    ) {
        let Ok(summary) = result else {
            self.finish_auto_trust_project(&project_id, cx);
            return;
        };
        // Wait if the refresh queued for this Project is still pending and no resources have
        // been adopted yet.
        if !summary.needs_trust {
            let scan_pending = self.source_scan_wanted
                || self
                    .session
                    .read(cx)
                    .subscription()
                    .is_some_and(|subscription| subscription.source_check_progress().pending);
            LibraryRoute::mutate(&self.library_route, cx, |route| {
                if scan_pending {
                    route.set_auto_trust(&project_id, AutoTrust::Waiting);
                } else {
                    route.finish_auto_trust_project(&project_id);
                }
            });
            return;
        }
        // Clean projects (no scripts, capability fields, or unreadable files) sync
        // automatically; flagged ones stay withheld for explicit review.
        if !summary.is_clean() {
            self.finish_auto_trust_project(&project_id, cx);
            return;
        }
        let operation = match self
            .session
            .read(cx)
            .submit_mutation(LibraryMutation::TrustProject {
                project_id: summary.project_id,
                resources: summary.resources,
                scripts: summary.scripts,
            }) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not auto-sync clean project");
                self.finish_auto_trust_project(&project_id, cx);
                return;
            }
        };
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.set_auto_trust(&project_id, AutoTrust::Submitting);
        });
        let (admission, receiver) = operation.into_parts();
        cx.spawn(async move |this, cx| {
            let answer = receiver.recv().await;
            let _ = this.update(cx, |this, cx| {
                if !this.session.read(cx).same_library(admission) {
                    return;
                }
                LibraryRoute::mutate(&this.library_route, cx, |route| {
                    if let Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome: MutationOutcome::ProjectTrusted { .. },
                        ..
                    }) = answer
                    {
                        route.accept_project_catalog(&read_model.projects);
                        route.accept_status(read_model);
                    }
                    route.finish_auto_trust_project(&project_id);
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
#[path = "project_trust_controller_tests.rs"]
mod tests;
