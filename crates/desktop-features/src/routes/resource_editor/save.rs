//! Saving the resource editor: create, update, and instruction writes plus their completion.
//!
//! A save runs in three steps on the editor controller: `admit_save` checks the editor can save
//! and builds the mutation, `submit_save` sends it and clears the recovery draft once it
//! commits, and `complete_save` applies the committed or failed result to the editor.

use super::instruction_history::InstructionChange;
use crate::presenters::{ResourceSaveFailure, resource_save_failure, submission_error_message};
use crate::routes::library::library_projection::KindFilter;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::drafts::{
    SaveCompletionNotice, clear_resource_draft, save_completion_notice, save_failure_outcome,
};
use crate::routes::resource_editor::editor_controller::{
    ResourceEditorController, ResourceEditorEvent,
};
use crate::routes::resource_editor::state::ResourceEditorState;
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::resource_edit_session::{
    authoring::AuthoringCommittedHead, authoring::AuthoringSaveCompletion,
    authoring::AuthoringSaveOutcome, authoring::AuthoringSaveRequest,
    authoring::AuthoringSaveRequestError,
};
use desktop_app::supervisor::ApplicationSupervisor;
use domain::identifiers::ResourceId;
use domain::resource::{InvocationPolicy, ResourceKind};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::read_models::LibraryStatusReadModel;
use gpui::{Context, Focusable as _, SharedString, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::{CreatedResourceDelivery, LibraryMutationError, LibraryMutationUpdate};

use super::controller::{CreateResourceContext, submit_resource_mutation};

/// A save the editor admitted and is about to submit.
struct AdmittedSave {
    request: AuthoringSaveRequest,
    /// The mutation that writes it: the request's own, or a new harness instruction file.
    mutation: LibraryMutation,
    create_context: Option<CreateResourceContext>,
    /// The editor edits a harness's instructions, which close without showing a Resource.
    instructions: bool,
    /// The head an update replaces, which the saved notice's Undo restores.
    previous_head: Option<domain::identifiers::RevisionId>,
    /// The saved name and kind, to name a clash the Library refuses.
    name: String,
    kind: ResourceKind,
}

impl AdmittedSave {
    const fn creates_resource(&self) -> bool {
        matches!(self.mutation, LibraryMutation::CreateResource { .. })
    }
}

/// What a committed save closes the editor with.
struct SavedResource {
    resource_id: ResourceId,
    read_model: std::sync::Arc<LibraryStatusReadModel>,
    delivery: Option<Box<CreatedResourceDelivery>>,
}

impl ResourceEditorController {
    /// Saves the open editor, or, when none is open, the inspector's inline edit.
    pub(crate) fn save_resource(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.intent(cx).is_none() && self.resource_route.read(cx).edit_session().is_some() {
            self.resource_route
                .update(
                    cx,
                    crate::routes::resources::resource_route::ResourceRoute::commit_resource_edit,
                )
                .detach();
            return;
        }
        if let Some(save) = self.admit_save(window, cx) {
            self.submit_save(save, window, cx);
        }
    }

    /// Starts a save when the editor can save now, or shows why it cannot.
    fn admit_save(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AdmittedSave> {
        if self.library.read(cx).session().subscription().is_none() {
            self.update_state(cx, |route| {
                route.set_error("Your Library is still loading. Try again in a moment.");
            });
            return None;
        }
        let create_context = self.creation.creation_context().cloned();
        let create_invocation_policy = create_context.as_ref().map_or_else(
            InvocationPolicy::default,
            CreateResourceContext::invocation_policy,
        );
        let project_id = create_context
            .as_ref()
            .and_then(|context| context.workspace.project_id())
            .map(ToOwned::to_owned);
        let draft = self.state.read(cx).current_draft(cx);
        let creates = matches!(self.intent(cx), Some(ResourceAuthoringIntent::Create));
        let instruction_context = self.state.read(cx).instruction_context.clone();
        if instruction_context.is_some() && creates && draft.content.trim().is_empty() {
            self.update_state(cx, |route| {
                route.set_error("Write some instructions before saving.");
            });
            return None;
        }
        let save_request = self.state.update(cx, |route, cx| {
            cx.notify();
            route.begin_save(&draft, create_invocation_policy, project_id)
        });
        let request = match save_request {
            Ok(request) => request,
            Err(AuthoringSaveRequestError::Inactive | AuthoringSaveRequestError::Saving) => {
                return None;
            }
            Err(
                AuthoringSaveRequestError::InvalidName
                | AuthoringSaveRequestError::NameWithoutAsciiLetterOrDigit,
            ) => {
                let name_input = self.state.read(cx).name.clone();
                self.update_state(cx, ResourceEditorState::clear_error);
                name_input.read(cx).focus_handle(cx).focus(window, cx);
                return None;
            }
            Err(AuthoringSaveRequestError::MissingDescription) => {
                let description_input = self.state.read(cx).description.clone();
                self.update_state(cx, ResourceEditorState::clear_error);
                description_input
                    .read(cx)
                    .focus_handle(cx)
                    .focus(window, cx);
                return None;
            }
            Err(AuthoringSaveRequestError::Conflict) => {
                self.update_state(cx, |route| {
                    route.set_error(
                        "This Resource changed while it was open. Reopen it before saving.",
                    );
                });
                return None;
            }
        };
        let (name, kind) = (draft.name.clone(), draft.kind);
        let mutation = if let Some(context) = &instruction_context
            && creates
        {
            LibraryMutation::CreateHarnessInstruction {
                harness: context.harness,
                content: draft.content,
            }
        } else {
            request.mutation().clone()
        };
        Some(AdmittedSave {
            request,
            mutation,
            create_context,
            instructions: instruction_context.is_some(),
            previous_head: match self.intent(cx) {
                Some(ResourceAuthoringIntent::Update {
                    expected_head_revision_id,
                    ..
                }) => Some(expected_head_revision_id),
                _ => None,
            },
            name,
            kind,
        })
    }

    /// Submits an admitted save and, when it commits, clears its recovery draft before
    /// completing it.
    fn submit_save(&self, save: AdmittedSave, window: &Window, cx: &mut Context<Self>) {
        let (admission, receiver) =
            match submit_resource_mutation(&self.library, save.mutation.clone(), cx) {
                Ok(parts) => parts,
                Err(error) => {
                    let message = submission_error_message(error);
                    self.update_state(cx, |route| {
                        let _ = route.complete_save(
                            save.request,
                            AuthoringSaveOutcome::Failed {
                                message: message.into(),
                            },
                        );
                        route.set_error(message);
                    });
                    return;
                }
            };
        self.update_state(cx, ResourceEditorState::clear_error);
        let ticket = self.begin_mutation(cx);
        // A re-open may leave the window detached when the answer arrives; this handle still
        // reaches the save's Library, and cannot reach another.
        let draft_handle = self.library.read(cx).request_handle();

        cx.spawn_in(window, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let same_library = view
                .update(cx, |this, cx| {
                    this.library.read(cx).session().same_library(admission)
                })
                .unwrap_or(false);
            if !same_library {
                let _ = view.update(cx, |this, cx| this.finish_mutation(ticket, cx));
                return;
            }
            let completion_admission = view
                .update(cx, |this, cx| {
                    this.state.read(cx).admit_save_completion(&save.request)
                })
                .ok()
                .flatten();
            let Some(completion_admission) = completion_admission else {
                let _ = view.update(cx, |this, cx| this.finish_mutation(ticket, cx));
                return;
            };
            let draft_cleanup_error = if let (
                Some(draft_id),
                Ok(LibraryMutationUpdate::Completed {
                    outcome:
                        MutationOutcome::Resource { resource_id }
                        | MutationOutcome::ResourceCommitted { resource_id, .. },
                    ..
                }),
            ) = (completion_admission.draft_to_clear, &result)
            {
                match clear_resource_draft(draft_handle, resource_id.clone(), draft_id) {
                    Some(cleared) => cleared.await.err(),
                    None => Some(
                        "The Resource was saved, but its recovery draft was not cleared."
                            .to_owned(),
                    ),
                }
            } else {
                None
            };
            let _ = view.update(cx, |this, cx| this.finish_mutation(ticket, cx));
            let _ = view.update_in(cx, |this, window, cx| {
                this.complete_save(save, result, draft_cleanup_error, window, cx);
            });
        })
        .detach();
    }

    /// Applies a submitted save's result: a commit advances or closes the editor, anything
    /// else is recorded as a failure.
    fn complete_save(
        &mut self,
        save: AdmittedSave,
        result: Result<LibraryMutationUpdate, LibraryMutationError>,
        draft_cleanup_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let creates_resource = save.creates_resource();
        let (read_model, outcome, delivery) = match result {
            Ok(LibraryMutationUpdate::Completed {
                read_model,
                outcome,
                delivery,
            }) => (read_model, outcome, delivery),
            Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                // The editor stays open on the refusal, so it says so there, once.
                let failure = resource_save_failure(&error, Some(save.kind), &save.name);
                let outcome = save_failure_outcome(&error, failure.message().to_owned());
                self.reject_resource_save(creates_resource, save.request, outcome, window, cx);
                if let ResourceSaveFailure::NameTaken(message) = failure {
                    self.show_name_taken(message.into(), window, cx);
                }
                return;
            }
        };
        let (resource_id, head) = match outcome {
            MutationOutcome::Resource { resource_id } => (resource_id, None),
            MutationOutcome::ResourceCommitted {
                resource_id,
                head_revision_id,
                bundle_digest,
                ..
            } => {
                let head = AuthoringCommittedHead {
                    resource_id: resource_id.clone(),
                    head_revision_id: *head_revision_id,
                    bundle_digest: bundle_digest.to_string(),
                };
                (resource_id, Some(head))
            }
            _ => {
                self.reject_resource_save(
                    creates_resource,
                    save.request,
                    AuthoringSaveOutcome::Failed {
                        message: "Save did not finish. Try again.".into(),
                    },
                    window,
                    cx,
                );
                return;
            }
        };
        let new_head = head.as_ref().map(|head| head.head_revision_id.clone());
        let completion = self.state.update(cx, |route, cx| {
            cx.notify();
            route.complete_save(
                save.request,
                AuthoringSaveOutcome::Committed {
                    resource_id: resource_id.clone(),
                    head,
                },
            )
        });
        let AuthoringSaveCompletion::Committed { has_newer_edits } = completion else {
            if completion != AuthoringSaveCompletion::Stale {
                self.update_state(cx, |route| {
                    route.set_error(
                        "The Resource was saved, but the editor could not advance to its new revision.",
                    );
                });
            }
            return;
        };
        if has_newer_edits && save.create_context.is_none() {
            self.keep_editing_saved(&resource_id, read_model, window, cx);
            return;
        }
        if save.instructions {
            LibraryRoute::mutate(&self.library_route, cx, |r| r.accept_status(read_model));
            // Closes the sheet when they were edited in one; the Settings page stays open.
            self.close_editor(window, cx);
            // An update can be undone: Undo restores the version it replaced.
            match (save.previous_head, new_head) {
                (Some(previous_head), Some(new_head)) => self.notify_instruction_change(
                    false,
                    InstructionChange {
                        resource_id,
                        previous_head,
                        new_head,
                    },
                    window,
                    cx,
                ),
                _ => window.push_notification(Notification::success("Instructions saved"), cx),
            }
            return;
        }
        self.close_saved_editor(
            save.create_context.as_ref(),
            SavedResource {
                resource_id,
                read_model,
                delivery,
            },
            draft_cleanup_error,
            window,
            cx,
        );
    }

    /// The save committed while newer edits kept arriving: stay in the editor on the saved
    /// Resource.
    fn keep_editing_saved(
        &self,
        resource_id: &ResourceId,
        read_model: std::sync::Arc<LibraryStatusReadModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        LibraryRoute::mutate(&self.library_route, cx, |route| {
            route.accept_status(read_model);
        });
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
        self.resource_route.update(cx, |route, cx| {
            route.select(Some(resource_id.clone()), cx);
            route.clear_detail(cx);
            route.request_detail(window, cx);
        });
        self.update_state(cx, |route| {
            route.clear_error();
        });
        window.push_notification(Notification::info("Saved. Newer edits remain."), cx);
    }

    /// Closes the editor on a committed save, reports how delivery went, and asks the shell
    /// to show the saved Resource.
    fn close_saved_editor(
        &mut self,
        create_context: Option<&CreateResourceContext>,
        saved: SavedResource,
        draft_cleanup_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let return_scope = create_context.map_or(KindFilter::All, |context| context.return_scope);
        self.creation.end_creation();
        self.update_state(cx, |route| {
            route.clear();
            route.clear_error();
        });
        if !self.close_resource_create_dialog(window, cx) {
            window.close_sheet(cx);
        }
        let draft_cleanup_succeeded = draft_cleanup_error.is_none();
        if let Some(error) = draft_cleanup_error {
            window.push_notification(Notification::error(error), cx);
        }
        let created_with_active_harnesses = create_context.is_some().then(|| {
            !cx.global::<ApplicationSupervisor>()
                .active_harnesses(cx)
                .is_empty()
        });
        match save_completion_notice(
            saved.delivery.as_deref(),
            draft_cleanup_succeeded,
            created_with_active_harnesses,
        ) {
            Some(SaveCompletionNotice::Warning(warning)) => {
                window.push_notification(Notification::warning(warning), cx);
            }
            Some(SaveCompletionNotice::Success(message)) => {
                window.push_notification(Notification::success(message), cx);
            }
            None => {}
        }
        // The shell shows the saved Resource and records the navigation.
        cx.emit(ResourceEditorEvent::Saved {
            resource_id: saved.resource_id,
            return_scope,
            read_model: saved.read_model,
        });
    }

    /// Moves a refused save's message onto the name field, whose name another Resource has,
    /// and focuses it for the rename.
    fn show_name_taken(&self, message: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let name_input = self.state.read(cx).name.clone();
        self.update_state(cx, |route| {
            route.clear_error();
            route.name_error = Some(message);
        });
        name_input.read(cx).focus_handle(cx).focus(window, cx);
    }

    /// Settles a Resource mutation the Library did not commit: records the failure on the editor
    /// and, for a create, reopens the create dialog the save closed.
    fn reject_resource_save(
        &mut self,
        creates_resource: bool,
        save_request: AuthoringSaveRequest,
        outcome: AuthoringSaveOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_state(cx, |route| {
            let message = match &outcome {
                AuthoringSaveOutcome::Failed { message }
                | AuthoringSaveOutcome::Conflict { message } => Some(message.clone()),
                AuthoringSaveOutcome::Committed { .. } => None,
            };
            route.complete_save(save_request, outcome);
            if let Some(message) = message {
                route.set_error(message);
            }
        });
        if creates_resource && !self.creation.create_dialog_open() {
            self.open_resource_create_dialog(window, cx);
        }
    }
}
