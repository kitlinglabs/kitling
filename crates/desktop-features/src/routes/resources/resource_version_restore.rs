//! The Resources route's side of the version history: opening it in place of the details, and
//! Use this version, which may first discard the inspector's unsaved edit and its stored draft
//! (the Library refuses a restore while a draft exists). A restore of a skill that follows a
//! source pauses its updates, so its notification offers Resume updates; any other restore
//! offers Undo. The same restore runs when a version is chosen in the details' Versions menu
//! ([`RestoreFrom`]), whose Undo, on a skill that followed its source until then, also resumes
//! its updates. The
//! details' Resume updates and Use update run here too, and Undo on a change an agent or a
//! source's update made.

use crate::presenters::CHANGED_SINCE;
use crate::presenters::submission_error_message;
use crate::routes::library::library_changes::UndoChange;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resource_editor::drafts::clear_resource_draft;
use crate::routes::resources::resource_route::ResourceRoute;
use crate::routes::resources::version_history::{
    RESTORE_FAILED, VersionHistory, VersionRestoreRequest, restore_error_message,
};
use crate::routes::resources::version_picker::VersionPicker;
use crate::shell::desktop_shell::MutationState;
use desktop_app::library_session::LibraryOperationAdmission;
use desktop_app::resource_edit_session::ResourceEditSession;
use domain::identifiers::{DraftId, ResourceId, RevisionId};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::upstream::FollowUpdates;
use gpui::{Context, WeakEntity, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};
use runtime::outcomes::{LibraryMutationError, LibraryMutationFailureKind, LibraryMutationUpdate};

/// Where a restore was asked for, which tracks it until it is done or failed: the Version
/// history's Use this version, or a version chosen in the details' Versions menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RestoreFrom {
    History,
    Picker,
}

/// What a restore's notification offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AfterRestore {
    /// The restore paused the skill's updates: Resume updates.
    ResumeUpdates,
    Undo,
    /// A switch in the Versions menu paused the updates of a skill that followed its source:
    /// Undo switches back and resumes them.
    UndoResuming,
}

impl AfterRestore {
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::ResumeUpdates => {
                crate::routes::discover::sources::source_presenters::RESUME_UPDATES
            }
            Self::Undo | Self::UndoResuming => "Undo",
        }
    }
}

/// What a restore did: "Now using version 3 of review" when the restored version's `number` is
/// known.
pub(crate) fn restore_notice(
    name: &str,
    after: AfterRestore,
    attempt_by: Option<&str>,
    number: Option<usize>,
) -> String {
    let name = domain::trust::visible_text(name);
    let done = match (attempt_by, number) {
        (Some(agent), _) => format!("Using {agent}'s version of {name}"),
        (None, Some(number)) => format!("Now using version {number} of {name}"),
        (None, None) => format!("Restored {name}"),
    };
    match after {
        AfterRestore::ResumeUpdates | AfterRestore::UndoResuming => {
            format!("{done}, updates paused")
        }
        AfterRestore::Undo => done,
    }
}

const RESTORE_FILES_FAILED: &str = "Couldn’t restore the files. Try again.";
const RESUME_FAILED: &str = "Couldn’t resume updates. Try again.";
const USE_UPDATE_FAILED: &str = "Couldn’t use the update. Try again.";
const RUN_CHECK_AGAIN_FAILED: &str = "Couldn’t run the check again. Try again.";
const UNDO_FAILED: &str = "Couldn’t undo. Try again.";

#[derive(Clone, Debug)]
enum FollowFailure {
    Says(&'static str),
    /// An Undo of a change to this skill: when the skill changed since, [`CHANGED_SINCE`] and
    /// its Version history; otherwise [`UNDO_FAILED`].
    Undo(ResourceId),
}

/// Says that `failure` changed nothing; `changed_since` when the Library refused it because
/// the skill moved on. An Undo refused that way opens the skill's Version history.
fn say_follow_failure(
    failure: FollowFailure,
    changed_since: bool,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    match failure {
        FollowFailure::Undo(resource_id) if changed_since => {
            window.push_notification(Notification::warning(CHANGED_SINCE), cx);
            window.dispatch_action(
                Box::new(crate::actions::ShowVersionHistory(resource_id)),
                cx,
            );
        }
        FollowFailure::Undo(_) => window.push_notification(Notification::error(UNDO_FAILED), cx),
        FollowFailure::Says(line) => window.push_notification(Notification::error(line), cx),
    }
}

struct RestoreNoticeId;

/// The restore a notification describes: which Resource, under what name, and the versions it
/// moved between, so Undo can move back.
struct RestoreDone {
    resource_id: ResourceId,
    name: String,
    after: AfterRestore,
    previous_head: RevisionId,
    new_head: RevisionId,
    attempt_by: Option<String>,
    number: Option<usize>,
}

struct ChosenDiscard {
    from: RestoreFrom,
    resource_id: ResourceId,
    session_id: uuid::Uuid,
    draft_id: DraftId,
    admission: LibraryOperationAdmission,
}

/// Says that a version was not restored once the page that asked shows something else.
pub(crate) fn notify_restore_failed(
    request: &VersionRestoreRequest,
    message: impl Into<gpui::SharedString>,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    crate::shell::native_sheet::push_host_notification(
        window,
        Notification::error(message).title(request.name.clone()),
        cx,
    );
}

impl ResourceRoute {
    pub(crate) fn open_version_history(
        &self,
        select: Option<RevisionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_history(
            window,
            cx,
            |history, resource_id, name, sources, window, cx| {
                history.open(resource_id, name, sources, select, window, cx);
            },
        );
    }

    pub(crate) fn open_waiting_update(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_history(
            window,
            cx,
            |history, resource_id, name, sources, window, cx| {
                history.open_waiting_update(resource_id, name, sources, window, cx);
            },
        );
    }

    fn open_history(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(
            &mut VersionHistory,
            ResourceId,
            gpui::SharedString,
            Vec<domain::resource::NativeSourceRef>,
            &mut Window,
            &mut Context<VersionHistory>,
        ),
    ) {
        let Some(resource_id) = self.selected_id_cloned(cx) else {
            return;
        };
        let detail = self
            .selected_detail()
            .filter(|detail| detail.resource.id == resource_id);
        let name = detail.map_or_default(|detail| detail.resource.name.clone().into());
        let sources = detail.map_or_default(|detail| detail.resource.sources.clone());
        let not_allowed = detail.map_or_default(|detail| {
            detail
                .declined_permissions
                .iter()
                .map(|approval| approval.path.clone())
                .collect()
        });
        self.version_history.update(cx, |history, cx| {
            history.set_not_allowed(not_allowed);
            open(history, resource_id, name, sources, window, cx);
        });
    }

    pub(crate) fn allow_permissions_from_history(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mutation) = self.selected_detail().and_then(
            crate::routes::resources::resource_route::detail_view::allow_declined_mutation,
        ) else {
            return;
        };
        let install = self.library.read(cx).services().install;
        install.update(cx, |flow, cx| {
            flow.submit_target_choice(mutation, window, cx);
        });
        self.version_history.update(cx, |history, cx| {
            history.set_not_allowed(Vec::new());
            history.retry_diff(cx);
        });
    }

    pub(crate) fn close_version_history(&self, cx: &mut Context<Self>) {
        self.version_history.update(cx, VersionHistory::close);
    }

    pub(crate) fn close_sub_views(&self, cx: &mut Context<Self>) {
        self.close_version_history(cx);
        self.version_picker.update(cx, VersionPicker::reset);
    }

    /// The Versions menu opened: read the shown Resource's published versions for it.
    pub(crate) fn load_version_menu(&self, cx: &mut Context<Self>) {
        let Some(detail) = self.selected_detail() else {
            return;
        };
        let resource_id = detail.resource.id.clone();
        let head = detail.head_revision_id.clone();
        let sources = detail.resource.sources.clone();
        let count = self.exact_version_count();
        self.version_picker.update(cx, |picker, cx| {
            picker.load(resource_id, head, count, sources, cx);
        });
    }

    /// A version chosen in the Versions menu: the Resource switches to it at once, after
    /// discarding an unsaved edit if the person agrees. The version in use chooses nothing.
    pub(crate) fn choose_version(
        &mut self,
        revision_id: &RevisionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(detail) = self.selected_detail() else {
            return;
        };
        let resource_id = detail.resource.id.clone();
        let name = detail.resource.name.clone().into();
        let head = detail.head_revision_id.clone();
        let chosen = self.version_picker.update(cx, |picker, _| {
            picker.choose(revision_id, resource_id, name, head)
        });
        if chosen {
            self.use_version(RestoreFrom::Picker, window, cx);
        }
    }

    pub(crate) fn restore_version_history(
        &self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.version_history.read(cx).is_open() == open {
            return;
        }
        if open {
            self.open_version_history(None, window, cx);
        } else {
            self.close_version_history(cx);
        }
    }

    pub(crate) fn focus_version_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        let history = self.version_history.read(cx);
        if history.is_open() {
            let focus = history.focus_handle.clone();
            focus.focus(window, cx);
        }
    }

    /// The Version history's Use this version.
    pub(crate) fn use_selected_version(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.use_version(RestoreFrom::History, window, cx);
    }

    /// The Resource `from` would restore a version of, while it shows one.
    fn restoring_resource(&self, from: RestoreFrom, cx: &Context<Self>) -> Option<ResourceId> {
        match from {
            RestoreFrom::History => {
                let history = self.version_history.read(cx);
                history
                    .is_open()
                    .then(|| history.resource_id().cloned())
                    .flatten()
            }
            RestoreFrom::Picker => self.version_picker.read(cx).switching().cloned(),
        }
    }

    fn use_version(&mut self, from: RestoreFrom, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resource_id) = self.restoring_resource(from, cx) else {
            return;
        };
        if !self.has_unsaved_edit(&resource_id) {
            self.restore_version(from, window, cx);
            return;
        }
        let Some((session_id, draft_id)) = self
            .workflow
            .edit
            .session
            .as_ref()
            .map(ResourceEditSession::session_id)
            .zip(self.workflow.edit.draft_id.clone())
        else {
            self.restore_version(from, window, cx);
            return;
        };
        let admission = self.library.read(cx).session().read(cx).begin_operation();
        self.workflow.edit.confirm_discard();
        let prompt = window.prompt(
            gpui::PromptLevel::Warning,
            "You have unsaved edits. Discard them and use this version?",
            None,
            &[
                gpui::PromptButton::cancel("Keep editing"),
                gpui::PromptButton::ok("Discard and use"),
            ],
            cx,
        );
        let discard = ChosenDiscard {
            from,
            resource_id,
            session_id,
            draft_id,
            admission,
        };
        cx.spawn_in(window, async move |route, cx| {
            let confirmed = matches!(prompt.await, Ok(1));
            let _ = route.update_in(cx, |route, window, cx| {
                route.discard_edit_then_restore(discard, confirmed, window, cx);
            });
        })
        .detach();
    }

    /// Discard and use, once the person answered, in this order:
    ///
    /// 1. Clearing the draft. The stored draft goes first, because the Library refuses a restore
    ///    while one exists. The edit is Discarding meanwhile: its draft write pauses and moving
    ///    on neither rewrites nor commits it. If the Library is busy or the delete fails,
    ///    nothing was discarded: the edit stays on screen, its draft write resumes, and the
    ///    notice says so.
    /// 2. Discarding the edit. Only once the draft is gone does the inspector show the current
    ///    version again.
    /// 3. Restoring, only while the history (or the chosen switch) is still of that Resource, which
    ///    then tracks the restore until it is done or failed.
    ///
    /// Moving on while the person decides keeps the edit as its draft; Discard and use then
    /// deletes that draft and restores nothing. A Library switch ends it all.
    fn discard_edit_then_restore(
        &mut self,
        discard: ChosenDiscard,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .library
            .read(cx)
            .session()
            .read(cx)
            .same_library(discard.admission)
        {
            return;
        }
        let current = self
            .workflow
            .edit
            .answer_discard(discard.session_id, confirmed);
        if !confirmed {
            return;
        }
        if current {
            self.cancel_draft_work();
        }
        let handle = self.library.read(cx).request_handle(cx);
        let resource_id = discard.resource_id.clone();
        let Some(clear) = clear_resource_draft(handle, resource_id, discard.draft_id.clone())
        else {
            self.end_discard(&discard, false, cx);
            window.push_notification(
                Notification::error("Your Library is busy. Your edits were not discarded."),
                cx,
            );
            return;
        };
        cx.spawn_in(window, async move |route, cx| {
            let result = clear.await;
            let _ = route.update_in(cx, |route, window, cx| {
                if !route
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(discard.admission)
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        if route.end_discard(&discard, true, cx) {
                            route.discard_resource_edit_of(&discard.resource_id, window, cx);
                            if route.restoring_resource(discard.from, cx).as_ref()
                                == Some(&discard.resource_id)
                            {
                                route.restore_version(discard.from, window, cx);
                            }
                        }
                    }
                    Err(error) => {
                        route.end_discard(&discard, false, cx);
                        window.push_notification(Notification::error(error), cx);
                    }
                }
            });
        })
        .detach();
    }

    fn end_discard(
        &mut self,
        discard: &ChosenDiscard,
        deleted: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.workflow.edit.end_discard(discard.session_id) {
            return false;
        }
        if !deleted {
            self.resource_edit_state_changed(false, cx);
        }
        true
    }

    fn begin_restore_in(
        &self,
        from: RestoreFrom,
        cx: &mut Context<Self>,
    ) -> Result<VersionRestoreRequest, &'static str> {
        match from {
            RestoreFrom::History => self.version_history.update(cx, |history, cx| {
                cx.notify();
                history.begin_restore()
            }),
            RestoreFrom::Picker => self.version_picker.update(cx, |picker, cx| {
                cx.notify();
                picker.begin_restore()
            }),
        }
    }

    fn fail_restore_in(
        &self,
        from: RestoreFrom,
        request: &VersionRestoreRequest,
        message: impl Into<gpui::SharedString>,
        stale: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = message.into();
        match from {
            RestoreFrom::History => {
                let shown = self.version_history.update(cx, |history, cx| {
                    cx.notify();
                    history.fail_restore(request, message.clone(), stale)
                });
                if !shown {
                    notify_restore_failed(request, message, window, cx);
                }
            }
            // The menu has closed: the failure says itself, and the version in use stays.
            RestoreFrom::Picker => {
                if self
                    .version_picker
                    .update(cx, |picker, _| picker.end_restore(request))
                {
                    window.push_notification(Notification::error(message), cx);
                } else {
                    notify_restore_failed(request, message, window, cx);
                }
            }
        }
    }

    fn finish_restore_in(
        &self,
        from: RestoreFrom,
        request: &VersionRestoreRequest,
        cx: &mut Context<Self>,
    ) {
        match from {
            RestoreFrom::History => self.version_history.update(cx, |history, cx| {
                history.finish_restore(request, cx);
            }),
            RestoreFrom::Picker => self.version_picker.update(cx, |picker, cx| {
                picker.end_restore(request);
                cx.notify();
            }),
        }
    }

    fn restore_version(&self, from: RestoreFrom, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(request) = self.begin_restore_in(from, cx) else {
            return;
        };
        // Read before the restore, which pauses a following skill's updates.
        let updates = self
            .library
            .read(cx)
            .sources()
            .read(cx)
            .for_resource(&request.resource_id)
            .map(|status| status.updates_of(&request.resource_id));
        let after = match updates {
            None => AfterRestore::Undo,
            Some(Some(engine::upstream::FollowState::Following)) if from == RestoreFrom::Picker => {
                AfterRestore::UndoResuming
            }
            Some(_) => AfterRestore::ResumeUpdates,
        };
        let (admission, receiver) =
            match submit_resource_mutation(&self.library, request.mutation(), cx) {
                Ok(parts) => parts,
                Err(error) => {
                    self.fail_restore_in(
                        from,
                        &request,
                        submission_error_message(error),
                        false,
                        window,
                        cx,
                    );
                    return;
                }
            };
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        let mutation_state = self.mutation_state.downgrade();
        cx.spawn_in(window, async move |route, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
            let _ = route.update_in(cx, |route, window, cx| {
                if route
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(admission)
                {
                    route.settle_restore(from, &request, after, result, window, cx);
                }
            });
        })
        .detach();
    }

    fn settle_restore(
        &mut self,
        from: RestoreFrom,
        request: &VersionRestoreRequest,
        after: AfterRestore,
        result: Result<LibraryMutationUpdate, LibraryMutationError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (message, stale) = match result {
            Ok(LibraryMutationUpdate::Completed {
                read_model,
                outcome:
                    MutationOutcome::ResourceCommitted {
                        head_revision_id, ..
                    },
                ..
            }) => {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_status(read_model);
                });
                self.library.update(cx, |library, cx| {
                    library.request_library_resource_page(cx);
                });
                // The Evals page lists another skill's attempts in the same history: only the
                // Library's own selection has details to read again.
                if self.selected_id_cloned(cx).as_ref() == Some(&request.resource_id) {
                    self.request_detail(window, cx);
                }
                self.finish_restore_in(from, request, cx);
                let done = RestoreDone {
                    resource_id: request.resource_id.clone(),
                    name: request.name.to_string(),
                    after,
                    previous_head: request.expected_head_revision_id.clone(),
                    new_head: *head_revision_id,
                    attempt_by: request.attempt_by.clone(),
                    number: request.number,
                };
                Self::notify_restored(cx.weak_entity(), done, window, cx);
                return;
            }
            Ok(LibraryMutationUpdate::Completed { .. }) => (RESTORE_FAILED, false),
            Ok(LibraryMutationUpdate::Error(error)) | Err(error) => restore_error_message(&error),
        };
        self.fail_restore_in(from, request, message, stale, window, cx);
    }
}

impl ResourceRoute {
    fn notify_restored(
        route: WeakEntity<Self>,
        done: RestoreDone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = restore_notice(
            &done.name,
            done.after,
            done.attempt_by.as_deref(),
            done.number,
        );
        let key = gpui::SharedString::from(done.resource_id.to_string());
        let done = std::rc::Rc::new(done);
        let notification = Notification::success(message).action(move |_, _, _| {
            let route = route.clone();
            let done = std::rc::Rc::clone(&done);
            let id = match done.after {
                AfterRestore::ResumeUpdates => "restore-resume-updates",
                AfterRestore::Undo | AfterRestore::UndoResuming => "restore-undo",
            };
            Button::new(id)
                .label(done.after.label())
                .on_click(move |_, window, cx| {
                    let _ = route.update(cx, |route, cx| match done.after {
                        AfterRestore::ResumeUpdates => {
                            route.resume_updates(done.resource_id.clone(), window, cx);
                        }
                        AfterRestore::Undo | AfterRestore::UndoResuming => {
                            let resume = (done.after == AfterRestore::UndoResuming)
                                .then(|| done.resource_id.clone());
                            route.submit_follow_change(
                                LibraryMutation::RestoreRevision {
                                    resource_id: done.resource_id.clone(),
                                    revision_id: done.previous_head.clone(),
                                    expected_head_revision_id: done.new_head.clone(),
                                },
                                FollowFailure::Undo(done.resource_id.clone()),
                                move |route, _, window, cx| {
                                    if let Some(resource_id) = resume {
                                        route.resume_updates(resource_id, window, cx);
                                    }
                                },
                                window,
                                cx,
                            );
                        }
                    });
                })
        });
        window.push_notification(notification.id1::<RestoreNoticeId>(key), cx);
    }

    pub(crate) fn resume_updates(
        &self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_follow_change(
            LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: FollowUpdates::Following,
            },
            FollowFailure::Says(RESUME_FAILED),
            |_, _, _, _| {},
            window,
            cx,
        );
    }

    /// Puts the current version's saved files back over the Resource's damaged ones.
    pub(crate) fn restore_files(
        &self,
        resource_id: ResourceId,
        head: RevisionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_follow_change(
            LibraryMutation::RestoreRevision {
                resource_id,
                revision_id: head.clone(),
                expected_head_revision_id: head,
            },
            FollowFailure::Says(RESTORE_FILES_FAILED),
            |_, _, _, _| {},
            window,
            cx,
        );
    }

    pub(crate) fn use_source_update(
        &self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_follow_change(
            LibraryMutation::UseSourceVersion { resource_id },
            FollowFailure::Says(USE_UPDATE_FAILED),
            |_, _, _, _| {},
            window,
            cx,
        );
    }

    pub(crate) fn run_eval_check_again(
        &self,
        resource_id: ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let runs = self
            .library
            .read(cx)
            .sources()
            .read(cx)
            .eval_runs()
            .cloned();
        if let Some(runs) = runs {
            // A stopped check's update still waits on it: it starts again as it is.
            if runs.read(cx).check_stopped(&resource_id) {
                runs.update(cx, |runs, cx| runs.restart_stopped_check(&resource_id, cx));
                return;
            }
            runs.update(cx, |runs, _| runs.check_again(&resource_id));
        }
        self.submit_follow_change(
            LibraryMutation::SetUpstreamUpdates {
                resource_id,
                updates: FollowUpdates::HeldForCheck,
            },
            FollowFailure::Says(RUN_CHECK_AGAIN_FAILED),
            |_, _, _, _| {},
            window,
            cx,
        );
    }

    pub(crate) fn undo_change(
        &self,
        resource_id: ResourceId,
        name: String,
        undo: UndoChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Read before the restore, which pauses a following skill's updates.
        let after = if self
            .library
            .read(cx)
            .sources()
            .read(cx)
            .for_resource(&resource_id)
            .is_some()
        {
            AfterRestore::ResumeUpdates
        } else {
            AfterRestore::Undo
        };
        let previous_head = undo.revision_id.clone();
        self.submit_follow_change(
            LibraryMutation::RestoreRevision {
                resource_id: resource_id.clone(),
                revision_id: undo.previous_revision_id,
                expected_head_revision_id: undo.revision_id,
            },
            FollowFailure::Undo(resource_id.clone()),
            move |_, outcome, window, cx| {
                if let MutationOutcome::ResourceCommitted {
                    head_revision_id, ..
                } = outcome
                {
                    let done = RestoreDone {
                        resource_id,
                        name,
                        after,
                        previous_head,
                        new_head: (**head_revision_id).clone(),
                        attempt_by: None,
                        number: None,
                    };
                    Self::notify_restored(cx.weak_entity(), done, window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn submit_follow_change(
        &self,
        mutation: LibraryMutation,
        failed: FollowFailure,
        then: impl FnOnce(&mut Self, &MutationOutcome, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (admission, receiver) = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(parts) => parts,
            Err(error) => {
                tracing::warn!(?error, "could not submit a change to a skill's updates");
                say_follow_failure(failed, false, window, cx);
                return;
            }
        };
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        let mutation_state = self.mutation_state.downgrade();
        cx.spawn_in(window, async move |route, cx| {
            let result = receiver.recv().await;
            let _ = mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
            let _ = route.update_in(cx, |route, window, cx| {
                if !route
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(admission)
                {
                    return;
                }
                match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome,
                        ..
                    }) => {
                        LibraryRoute::mutate(&route.library_route, cx, |library| {
                            library.accept_status(read_model);
                        });
                        route.library.update(cx, |library, cx| {
                            library.request_library_resource_page(cx);
                        });
                        route.request_detail(window, cx);
                        route.version_history.update(cx, |history, cx| {
                            if history.is_open() {
                                history.request_list(cx);
                            }
                        });
                        then(route, &outcome, window, cx);
                    }
                    other => {
                        let changed_since = matches!(
                            &other,
                            Ok(LibraryMutationUpdate::Error(error))
                                if error.kind() == LibraryMutationFailureKind::Conflict
                        );
                        if let Ok(LibraryMutationUpdate::Error(error)) = &other {
                            tracing::warn!(%error, "a change to a skill's updates changed nothing");
                        }
                        say_follow_failure(failed, changed_since, window, cx);
                    }
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::{AfterRestore, restore_notice};

    #[test]
    fn the_restore_notice_says_whether_updates_paused() {
        assert_eq!(
            restore_notice("study", AfterRestore::ResumeUpdates, None, None),
            "Restored study, updates paused"
        );
        assert_eq!(AfterRestore::ResumeUpdates.label(), "Resume updates");
        assert_eq!(
            restore_notice("study", AfterRestore::Undo, None, None),
            "Restored study"
        );
        assert_eq!(
            restore_notice("study", AfterRestore::Undo, None, Some(3)),
            "Now using version 3 of study"
        );
        assert_eq!(AfterRestore::Undo.label(), "Undo");
        // Using a version an agent tried names whose it was.
        assert_eq!(
            restore_notice("study", AfterRestore::Undo, Some("Claude"), None),
            "Using Claude's version of study"
        );
    }
}
