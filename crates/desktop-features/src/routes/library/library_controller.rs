//! Opening and watching the Library, project adding, and Setup's automatic adoption of
//! discovered resources, on the window's Library session.

use super::{LibraryConnectionTask, LibrarySessionController, LibrarySessionEvent};
use crate::features::library_unavailable::UnavailableScreen;
use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use crate::shell::desktop_shell::MutationState;
use desktop_app::diagnostics::{self, Milestone};
use desktop_app::library_session::MUTATION_RECHECK_DELAY;
use desktop_app::setup::{
    AdoptionBatch, SetupAdoptionFailure, SetupAdoptionFailureReason, SetupAdoptionOutcome,
    SetupScanSummary, SetupSession,
};
use desktop_app::workspace_selection::WorkspaceSelection;
use domain::{inputs::AddProjectInput, library::Project};
use engine::{
    mutations::{LibraryMutation, MutationOutcome},
    read_models::SourceRefreshResult,
};
use gpui::{App, Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;
use std::path::Path;
use std::time::Duration;

const IN_USE_RETRY_FIRST: Duration = Duration::from_secs(1);
const IN_USE_RETRY_MAX: Duration = Duration::from_secs(30);

impl LibrarySessionController {
    pub(crate) fn choose_project_folder(window: &Window, cx: &Context<Self>) {
        let folder = crate::features::library_file::choose_folder("Choose project folder", cx);
        cx.spawn_in(window, async move |this, cx| {
            let path = match folder.await {
                Ok(Some(path)) => path,
                Ok(None) => return,
                Err(error) => {
                    let _ = this.update_in(cx, |_, window, cx| {
                        let message = user_operation_error("choose a project folder", &error);
                        window.push_notification(Notification::error(message), cx);
                    });
                    return;
                }
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.add_project_from_path(&path, window, cx);
            });
        })
        .detach();
    }

    pub(crate) fn add_project_from_path(
        &self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_path = path.to_string_lossy().into_owned();
        let project_name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or(&project_path)
            .to_owned();
        let operation = self
            .session
            .read(cx)
            .submit_mutation(LibraryMutation::AddProject {
                input: AddProjectInput {
                    name: project_name,
                    path: project_path,
                },
            });
        let operation = match operation {
            Ok(operation) => operation,
            Err(error) => {
                window.push_notification(
                    Notification::error(crate::presenters::submission_error_message(error)),
                    cx,
                );
                return;
            }
        };
        let (admission, receiver) = operation.into_parts();
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        let mutation_state = self.mutation_state.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| "This action was cancelled".to_owned());
            let _ = mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.session.read(cx).same_library(admission) {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome:
                            MutationOutcome::Project {
                                project_id,
                                project,
                            },
                        ..
                    }) => {
                        let project = Project {
                            id: project.id.clone(),
                            name: project.name.clone(),
                            path: project.path.clone(),
                            resource_ids: Vec::new(),
                        };
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_project(project);
                            route.accept_status(read_model);
                            route.begin_auto_trust_project(project_id.clone());
                        });
                        this.refresh_project_suggestions(cx);
                        cx.emit(LibrarySessionEvent::ProjectAdded(
                            WorkspaceSelection::Project(project_id),
                        ));
                        this.queue_refresh(cx);
                        window.push_notification(Notification::success("Project added"), cx);
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => {
                        let message = user_operation_error(
                            "add this project",
                            "project update completed without an identity",
                        );
                        window.push_notification(Notification::error(message), cx);
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        let message = user_operation_error("add this project", &error);
                        window.push_notification(Notification::error(message), cx);
                    }
                    Err(error) => {
                        let message = user_operation_error("add this project", &error);
                        window.push_notification(Notification::error(message), cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(crate) fn open_library(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.data_root.is_none() {
            return;
        }
        self.update_setup_session(cx, |session| session.begin_source_scan(false));
        self.start_library_watcher(window, cx);
    }

    pub(crate) fn retry_setup(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.update_setup_session(cx, SetupSession::retry);
        self.open_library(window, cx);
    }

    /// The harnesses were chosen outside Setup (Settings › Harnesses): Setup stops waiting for
    /// the choice and brings the person's own files in, scanning again first after a skip.
    pub(crate) fn finish_setup_outside(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.update_setup_session(cx, SetupSession::confirm_outside_setup) {
            self.open_library(window, cx);
        } else {
            self.resume_auto_adoption(cx);
        }
    }

    pub(crate) fn start_library_watcher(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some((data_root, registration)) = self.begin_library_subscription(cx) else {
            return;
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            let registered = registration.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // A Library switch while registering makes this registration stale.
                if this.data_root() != Some(data_root.as_path()) {
                    return;
                }
                let in_use_attempts = this.connection.in_use_attempts();
                let Some((epoch, mailbox)) = this.attach_library_subscription(registered, cx)
                else {
                    this.retry_when_released(in_use_attempts, window, cx);
                    return;
                };
                let task = Self::spawn_library_subscription_task(window, cx, epoch, mailbox);
                this.connection = LibraryConnectionTask::Subscribed {
                    _subscription_task: task,
                };
                let library = this
                    .session
                    .read(cx)
                    .subscription()
                    .map(|subscription| subscription.library_id().clone());
                if let Some(library) = library {
                    this.discover
                        .update(cx, |flow, cx| flow.watch_sources(&library, cx));
                    this.changes
                        .update(cx, |changes, cx| changes.watch(&library, cx));
                    this.requests
                        .update(cx, |requests, cx| requests.watch(library, cx));
                }
                if this.source_scan_wanted {
                    this.queue_refresh(cx);
                }
            });
        });
        if let LibraryConnectionTask::Registering {
            _registration_task: slot,
            ..
        } = &mut self.connection
        {
            *slot = Some(task);
        }
    }

    /// After an open refused because another copy of Kitling (or the `kitling` command) owns
    /// the Library, opens it again once a backoff passes: 1 s, doubling to at most 30 s. The
    /// screen keeps saying it waits; nothing needs pressing.
    fn retry_when_released(&mut self, attempts: u32, window: &Window, cx: &Context<Self>) {
        if self.unavailable_screen(cx) != Some(UnavailableScreen::InUse) {
            return;
        }
        let delay = IN_USE_RETRY_FIRST
            .saturating_mul(1 << attempts.min(5))
            .min(IN_USE_RETRY_MAX);
        let retry_task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.unavailable_screen(cx) == Some(UnavailableScreen::InUse) {
                    this.open_library(window, cx);
                }
            });
        });
        self.connection = LibraryConnectionTask::WaitingInUse {
            attempts: attempts.saturating_add(1),
            _retry_task: retry_task,
        };
    }

    pub(super) fn receive_source_refresh(
        &mut self,
        refresh: SourceRefreshResult,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        self.source_refreshes.set(self.source_refreshes.get() + 1);
        let scan = refresh.into_discovery_scan();
        let summary = SetupScanSummary::from_discovery_report(&scan.report);
        self.update_setup_session(cx, |session| {
            session.receive_scan(Some(scan), Ok(summary));
        });
        // Until Setup has completed once the person is waiting on it, so its adoption runs at
        // once. After that, each delivery fires the watcher and scans come in bursts: background
        // adoption waits for them to pause (`AUTO_ADOPTION_QUIET`), or at the latest
        // `AUTO_ADOPTION_MAX_WAIT` after the first.
        let pending_project_auto_trust = self.library_route.read(cx).has_auto_trusting_projects();
        if self.setup_session(cx, SetupSession::is_settled) && !pending_project_auto_trust {
            self.auto_adoption.request(
                cx,
                |this| &mut this.auto_adoption,
                |this, cx| this.auto_adopt_discovered_resources(cx),
            );
        } else {
            self.auto_adoption.cancel();
            self.auto_adopt_discovered_resources(cx);
            if pending_project_auto_trust
                && self.setup_session(cx, |session| session.adoption_batch().is_none())
            {
                self.settle_pending_auto_trust_projects(cx);
            }
        }
    }

    #[cfg(test)]
    pub(crate) const fn source_refreshes(&self) -> usize {
        self.source_refreshes.get()
    }

    pub(crate) fn resume_auto_adoption(&mut self, cx: &mut Context<Self>) {
        self.auto_adoption.cancel();
        self.auto_adopt_discovered_resources(cx);
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn auto_adopt_discovered_resources(&self, cx: &mut Context<Self>) {
        let Some(candidates) = self.update_setup_session(cx, SetupSession::begin_auto_adoption)
        else {
            return;
        };
        let Some(batch) = self.setup_session(cx, SetupSession::adoption_batch) else {
            return;
        };
        let candidate_ids = candidates
            .iter()
            .map(|candidate| candidate.item.id.clone())
            .collect::<Vec<_>>();
        let candidate_count = candidates.len();
        #[cfg(test)]
        self.adoption_batches.set(self.adoption_batches.get() + 1);
        let library = self.session.read(cx).begin_operation();
        cx.spawn(async move |this, cx| {
            // Keep one pending batch while a busy supervisor drains or a re-open attaches. Source
            // observations cannot submit duplicate work, and a Library switch already dropped the
            // batch, so it invalidates this retry immediately.
            let mut attempts = 0;
            let operation = loop {
                let submission = this.update(cx, |this, cx| {
                    this.session.read(cx).same_library(library).then(|| {
                        this.session.read(cx).submit_mutation(
                            LibraryMutation::AdoptNativeResources {
                                candidates: candidates.clone().into_boxed_slice(),
                            },
                        )
                    })
                });
                match submission {
                    Ok(Some(Ok(operation))) => break operation,
                    Ok(Some(Err(_))) if attempts < 10 => {
                        attempts += 1;
                        cx.background_executor().timer(MUTATION_RECHECK_DELAY).await;
                    }
                    Ok(Some(Err(_))) => {
                        let _ = this.update(cx, |this, cx| {
                            if this.session.read(cx).same_library(library) {
                                this.update_setup_session(cx, |session| {
                                    if session.cancel_auto_adoption(batch) {
                                        session.fail_scan();
                                    }
                                });
                            }
                        });
                        return;
                    }
                    _ => return,
                }
            };
            let (admission, receiver) = operation.into_parts();
            let result = receiver.recv().await;
            let _ = this.update(cx, |this, cx| {
                if !this.session.read(cx).same_library(admission) {
                    return;
                }
                let outcome = match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome:
                            MutationOutcome::Adoption {
                                failures,
                                remaining_review_count,
                                ..
                            },
                        ..
                    }) => {
                        diagnostics::event(Milestone::NativeAdoptionBatch);
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        this.request_library_resource_page(cx);
                        if failures.is_empty() {
                            tracing::info!(
                                candidate_count,
                                "automatically adopted discovered native resources"
                            );
                        }
                        Ok(SetupAdoptionOutcome {
                            remaining_review_count,
                            failed_candidates: failures
                                .into_iter()
                                .map(|failure| SetupAdoptionFailure {
                                    candidate_id: failure.item_id,
                                    reason: SetupAdoptionFailureReason::Rejected,
                                })
                                .collect(),
                        })
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => {
                        tracing::warn!("automatic addition returned an unexpected result");
                        Err(SetupAdoptionFailureReason::BatchFailed)
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        tracing::warn!(%error, "couldn't add discovered items automatically");
                        Err(SetupAdoptionFailureReason::BatchFailed)
                    }
                    Err(_) => {
                        tracing::warn!("automatic addition was cancelled");
                        Err(SetupAdoptionFailureReason::BatchFailed)
                    }
                };
                let outcome = outcome.unwrap_or_else(|reason| SetupAdoptionOutcome {
                    remaining_review_count: candidate_count as u64,
                    failed_candidates: candidate_ids
                        .iter()
                        .map(|candidate_id| SetupAdoptionFailure {
                            candidate_id: candidate_id.clone(),
                            reason,
                        })
                        .collect(),
                });
                this.receive_setup_adoption_batch_result(batch, &candidate_ids, Ok(outcome), cx);
                this.auto_adopt_discovered_resources(cx);
                if this.setup_session(cx, |session| session.adoption_batch().is_none()) {
                    this.settle_pending_auto_trust_projects(cx);
                }
            });
        })
        .detach();
    }

    /// Completes the library-add operation. This never installs or overwrites external
    /// AI-tool files; tracked delivery remains a separate explicit workflow.
    pub(crate) fn receive_setup_adoption_batch_result(
        &self,
        batch: AdoptionBatch,
        candidate_ids: &[String],
        result: Result<SetupAdoptionOutcome, desktop_app::setup::SetupError>,
        cx: &mut App,
    ) {
        // Adding finishing updates the Ready step's counts; only Done finishes Setup.
        self.update_setup_session(cx, |session| {
            session.finish_auto_adoption_batch(batch, candidate_ids, result);
        });
    }
}

#[cfg(test)]
mod tests {
    use crate::shell::desktop_shell::KitlingDesktop;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use desktop_app::setup::fixtures::agent_scan;
    use desktop_app::setup::{SetupScanSummary, SetupState};
    use gpui::{Entity, VisualTestContext};

    fn start_adoption(view: &KitlingDesktop, cx: &mut gpui::App) {
        view.library.update(cx, |library, cx| {
            library.update_setup_session(cx, |session| {
                session.receive_scan(
                    Some(agent_scan("agent-0")),
                    Ok(SetupScanSummary {
                        found_count: 1,
                        safe_to_add_count: 1,
                        ..SetupScanSummary::default()
                    }),
                );
            });
            library.auto_adopt_discovered_resources(cx);
        });
        assert_eq!(setup_state(view, cx), SetupState::Adopting);
    }

    fn setup_state(view: &KitlingDesktop, cx: &gpui::App) -> SetupState {
        view.setup_route.read(cx).session().state()
    }

    fn settle_retries(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(desktop_app::library_session::MUTATION_RECHECK_DELAY);
        settle_library(cx);
    }

    fn assert_adoption_ended(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) {
        view.read_with(cx, |view, cx| {
            assert!(
                !view.setup_route.read(cx).session().is_auto_adopting(),
                "Setup still waits for its adoption batch after it answered"
            );
            assert_ne!(setup_state(view, cx), SetupState::Adopting);
        });
    }

    /// Adding finishing while the person is still on Sources fills in the Ready step's counts
    /// but does not finish Setup: quitting now reopens it on Sources. Done finishes it.
    #[gpui::test]
    fn only_done_finishes_setup(cx: &mut gpui::TestAppContext) {
        use crate::routes::setup::setup_route::SetupStep;
        use runtime::preferences::SavedSetupStep;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        let saved = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0)
        };
        view.update_in(cx, |view, _, cx| {
            view.setup_route
                .update(cx, |route, cx| route.set_step(SetupStep::Sources, cx));
            start_adoption(view, cx);
        });
        settle_library(cx);
        settle_retries(cx);
        view.read_with(cx, |view, cx| {
            assert_eq!(setup_state(view, cx), SetupState::Complete);
        });
        let after_adding = saved(cx);
        assert!(after_adding.is_setup_unfinished(), "{after_adding:?}");
        assert_eq!(after_adding.setup_step(), SavedSetupStep::Sources);

        view.update_in(cx, |view, window, cx| {
            view.return_to_library(&crate::actions::ReturnToLibrary, window, cx);
        });
        settle_library(cx);
        let done = saved(cx);
        assert!(done.is_completed(), "{done:?}");
        assert_eq!(done.setup_step(), SavedSetupStep::Tools);
    }

    #[gpui::test]
    fn an_adoption_batch_answered_after_a_reopen_ends(cx: &mut gpui::TestAppContext) {
        for steps in 0..2_000 {
            let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
            let (view, cx) = open_library(cx, &library);
            view.update_in(cx, |view, _, cx| start_adoption(view, cx));
            for _ in 0..steps {
                cx.executor().tick();
            }
            let answered = view.read_with(cx, |view, cx| {
                !view.setup_route.read(cx).session().is_auto_adopting()
            });
            if answered {
                assert!(steps > 0, "the batch was not in flight");
                return;
            }
            view.update_in(cx, |view, window, cx| {
                view.library
                    .update(cx, |library, cx| library.open_library(window, cx));
            });
            settle_library(cx);
            settle_retries(cx);
            assert_adoption_ended(&view, cx);
        }
        panic!("the batch never answered");
    }

    #[gpui::test]
    fn an_adoption_batch_not_yet_submitted_at_a_reopen_ends(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            start_adoption(view, cx);
            view.library
                .update(cx, |library, cx| library.open_library(window, cx));
        });
        settle_library(cx);
        settle_retries(cx);
        assert_adoption_ended(&view, cx);
    }

    #[gpui::test]
    fn a_source_scan_of_the_old_library_does_not_cross_a_switch(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        library
            .create_skill("Review", "# Review")
            .unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let root = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
        let project = root.path().join("comfy-app");
        std::fs::create_dir_all(&project).unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.add_project_from_path(&project, window, cx);
            });
        });
        settle_library(cx);
        assert!(
            view.read_with(cx, |view, cx| view.library.read(cx).source_scan_wanted),
            "the add wanted no scan, so nothing could cross the switch"
        );
        view.update_in(cx, |view, window, cx| {
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        assert!(
            !view.read_with(cx, |view, cx| view.library.read(cx).source_scan_wanted),
            "the new Library inherited the old Library's scan"
        );
    }

    #[gpui::test]
    fn an_adoption_batch_in_flight_at_a_switch_ends(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            start_adoption(view, cx);
            view.switch_to_library(other.path(), window, cx);
        });
        settle_library(cx);
        settle_retries(cx);
        assert_adoption_ended(&view, cx);
    }

    /// How many times the window found its Library in use and waits to open it again; `None`
    /// while it is not waiting.
    fn in_use_waits(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Option<u32> {
        view.read_with(cx, |view, cx| match &view.library.read(cx).connection {
            super::super::LibraryConnectionTask::WaitingInUse { attempts, .. } => Some(*attempts),
            _ => None,
        })
    }

    /// Another owner holds the Library: the window opens it again after 1 s, then a wait that
    /// doubles up to 30 s, and attaches once the owner lets go.
    #[gpui::test]
    fn an_in_use_library_is_opened_again_after_a_growing_wait(cx: &mut gpui::TestAppContext) {
        use std::time::Duration;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let location = storage::library_location::resolve_library_location(library.path())
            .unwrap_or_else(|error| panic!("{error}"));
        let owner = runtime::owner::RuntimeOwner::acquire(&location)
            .unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        assert_eq!(in_use_waits(&view, cx), Some(1));
        let last_millisecond = Duration::from_millis(1);
        for (waits, millis) in [
            (1, 1_000),
            (2, 2_000),
            (3, 4_000),
            (4, 8_000),
            (5, 16_000),
            (6, 30_000),
            (7, 30_000),
        ] {
            cx.executor()
                .advance_clock(Duration::from_millis(millis - 1));
            settle_library(cx);
            assert_eq!(
                in_use_waits(&view, cx),
                Some(waits),
                "opened again before {millis} ms"
            );
            cx.executor().advance_clock(last_millisecond);
            settle_library(cx);
            assert_eq!(
                in_use_waits(&view, cx),
                Some(waits + 1),
                "not opened again after {millis} ms"
            );
        }
        drop(owner);
        cx.executor().advance_clock(Duration::from_secs(30));
        settle_library(cx);
        view.read_with(cx, |view, cx| {
            assert!(
                matches!(
                    view.library.read(cx).connection,
                    super::super::LibraryConnectionTask::Subscribed { .. }
                ),
                "the Library did not attach once its owner let go"
            );
        });
    }

    fn refresh_finding(id: &str) -> engine::read_models::SourceRefreshResult {
        let scan = agent_scan(id);
        engine::read_models::SourceRefreshResult {
            report: scan.report,
            candidates: scan
                .candidates
                .into_iter()
                .map(|candidate| engine::read_models::SourceRefreshCandidate {
                    tracking: candidate.item.status.tracking(),
                    candidate,
                })
                .collect(),
            missing_sources: Vec::new(),
            watch_roots: Vec::new(),
            settling_edits: None,
        }
    }

    fn receive_refresh(
        view: &Entity<KitlingDesktop>,
        id: &str,
        cx: &mut VisualTestContext,
    ) -> usize {
        view.update_in(cx, |view, _, cx| {
            view.library.update(cx, |library, cx| {
                library.receive_source_refresh(refresh_finding(id), cx);
                library.adoption_batches.get()
            })
        })
    }

    fn adoption_batches(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> usize {
        cx.run_until_parked();
        view.read_with(cx, |view, cx| view.library.read(cx).adoption_batches.get())
    }

    fn restore_setup(view: &Entity<KitlingDesktop>, completed: bool, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, _, cx| {
            view.library.update(cx, |library, cx| {
                library.update_setup_session(cx, |session| {
                    *session = desktop_app::setup::SetupSession::restored(completed, false);
                });
            });
        });
    }

    #[gpui::test]
    fn a_first_run_adoption_starts_without_waiting_for_scans_to_pause(
        cx: &mut gpui::TestAppContext,
    ) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        restore_setup(&view, false, cx);
        let before = adoption_batches(&view, cx);

        assert_eq!(receive_refresh(&view, "agent-0", cx), before + 1);
        assert_eq!(view.read_with(cx, setup_state), SetupState::Adopting);
    }

    #[gpui::test]
    fn background_scans_inside_the_quiet_window_coalesce_into_one_adoption(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::super::AUTO_ADOPTION_QUIET;
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        restore_setup(&view, true, cx);
        let before = adoption_batches(&view, cx);
        let half = AUTO_ADOPTION_QUIET / 2;

        assert_eq!(receive_refresh(&view, "agent-0", cx), before);
        cx.executor().advance_clock(half);
        assert_eq!(receive_refresh(&view, "agent-0", cx), before);
        cx.executor().advance_clock(half);
        assert_eq!(
            adoption_batches(&view, cx),
            before,
            "the second scan waits for its own quiet window"
        );

        cx.executor().advance_clock(half);

        assert_eq!(
            adoption_batches(&view, cx),
            before + 1,
            "the burst is added once"
        );
    }

    fn one_safe_copy() -> SetupScanSummary {
        SetupScanSummary {
            found_count: 1,
            safe_to_add_count: 1,
            ..SetupScanSummary::default()
        }
    }

    #[gpui::test]
    fn a_scan_answering_after_skip_does_not_start_adoption(cx: &mut gpui::TestAppContext) {
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.update_setup_session(cx, desktop_app::setup::SetupSession::retry);
            });
            assert_eq!(setup_state(view, cx), SetupState::Scanning);
            view.skip_setup(&crate::actions::SkipSetup, window, cx);
            view.library.update(cx, |library, cx| {
                library.update_setup_session(cx, |session| {
                    session.receive_scan(Some(agent_scan("agent-0")), Ok(one_safe_copy()));
                });
                library.auto_adopt_discovered_resources(cx);
            });
            assert_eq!(setup_state(view, cx), SetupState::Skipped);
            assert!(
                !view.setup_route.read(cx).session().is_auto_adopting(),
                "a scan answering after Skip started adoption"
            );
        });
    }

    #[gpui::test]
    fn a_switch_drops_the_old_librarys_setup_scan(cx: &mut gpui::TestAppContext) {
        use desktop_app::setup::{
            SetupAdoptionFailure, SetupAdoptionFailureReason, SetupAdoptionOutcome,
        };
        let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
        let (view, cx) = open_library(cx, &library);
        view.update_in(cx, |view, window, cx| {
            view.library.update(cx, |library, cx| {
                library.update_setup_session(cx, |session| {
                    session.receive_scan(Some(agent_scan("agent-0")), Ok(one_safe_copy()));
                    let batch = session.begin_auto_adoption();
                    assert!(batch.is_some(), "adoption did not start");
                    session.finish_auto_adoption_batch(
                        session.current_adoption_batch(),
                        &["agent-0".to_owned()],
                        Ok(SetupAdoptionOutcome {
                            remaining_review_count: 1,
                            failed_candidates: vec![SetupAdoptionFailure {
                                candidate_id: "agent-0".into(),
                                reason: SetupAdoptionFailureReason::Rejected,
                            }],
                        }),
                    );
                });
            });
            view.switch_to_library(other.path(), window, cx);
            let session = view.setup_route.read(cx).session();
            assert!(session.scan().is_none(), "the old Library's scan stayed");
            assert_eq!(session.summary(), &SetupScanSummary::default());
            view.library.update(cx, |library, cx| {
                library.update_setup_session(cx, |session| {
                    session.receive_scan(Some(agent_scan("agent-0")), Ok(one_safe_copy()));
                    assert!(
                        session.begin_auto_adoption().is_some(),
                        "the old Library's refusal held the copy back from the new one"
                    );
                });
            });
        });
    }
}
