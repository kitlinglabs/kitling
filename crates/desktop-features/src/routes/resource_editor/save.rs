//! Saving the resource editor: create, update, and instruction writes plus their completion.

use super::instruction_history::InstructionChange;
use crate::presenters::{ResourceSaveFailure, resource_save_failure, submission_error_message};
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
use gpui_component::notification::Notification;
use runtime::outcomes::{CreatedResourceDelivery, LibraryMutationError, LibraryMutationUpdate};

use super::controller::{CreateResourceContext, submit_resource_mutation};

struct AdmittedSave {
    request: AuthoringSaveRequest,
    mutation: LibraryMutation,
    create_context: Option<CreateResourceContext>,
    instructions: bool,
    previous_head: Option<domain::identifiers::RevisionId>,
    name: String,
    kind: ResourceKind,
}

impl AdmittedSave {
    const fn creates_resource(&self) -> bool {
        matches!(self.mutation, LibraryMutation::CreateResource { .. })
    }
}

struct SavedResource {
    resource_id: ResourceId,
    read_model: std::sync::Arc<LibraryStatusReadModel>,
    delivery: Option<Box<CreatedResourceDelivery>>,
}

impl ResourceEditorController {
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

    fn admit_save(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AdmittedSave> {
        if self
            .library
            .read(cx)
            .session()
            .read(cx)
            .subscription()
            .is_none()
        {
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
                        "This Resource changed while it was open. Keep your version, or cancel.",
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

    /// Saves a conflicted edit over the version that replaced the one it started from, which
    /// stays in Version history.
    pub(crate) fn keep_own_version(&self, window: &Window, cx: &Context<Self>) {
        let Some(ResourceAuthoringIntent::Update { resource_id, .. }) = self.intent(cx) else {
            return;
        };
        let Some(handle) = self.library.read(cx).request_handle(cx) else {
            return;
        };
        let read = handle.read_resource_detail(resource_id, cx);
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            let _ = this.update_in(cx, |this, window, cx| match read {
                Ok(detail) => {
                    let kept = this.state.update(cx, |state, cx| {
                        state.clear_error();
                        cx.notify();
                        state.authoring.keep_edit_over(&detail)
                    });
                    if kept {
                        this.save_resource(window, cx);
                    }
                }
                Err(error) => this.update_state(cx, |state| {
                    state.set_error(format!(
                        "The version saved elsewhere couldn’t be read: {}",
                        error.detail
                    ));
                }),
            });
        })
        .detach();
    }

    fn submit_save(&self, save: AdmittedSave, window: &Window, cx: &mut Context<Self>) {
        let (admission, receiver) =
            match submit_resource_mutation(&self.library, save.mutation.clone(), cx) {
                Ok(parts) => parts,
                Err(error) => {
                    let message = submission_error_message(error);
                    self.state.update(cx, |route, cx| {
                        let outcome = AuthoringSaveOutcome::Failed {
                            message: message.into(),
                        };
                        let _ = route.complete_save(save.request, outcome, cx);
                        route.set_error(message);
                        cx.notify();
                    });
                    return;
                }
            };
        self.update_state(cx, ResourceEditorState::clear_error);
        let ticket = self.begin_mutation(cx);
        // A re-open may leave the window detached when the answer arrives; this handle still
        // reaches the save's Library, and cannot reach another.
        let draft_handle = self.library.read(cx).request_handle(cx);

        crate::shell::native_sheet::detach_in_host(window, cx, async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let same_library = view
                .update(cx, |this, cx| {
                    this.library
                        .read(cx)
                        .session()
                        .read(cx)
                        .same_library(admission)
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
        });
    }

    #[expect(
        clippy::too_many_lines,
        reason = "Save completion branches (failure, newer edits, instructions, resource)"
    )]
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
                cx,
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
            self.close_editor(cx);
            if let Some(warning) = delivery
                .as_deref()
                .and_then(crate::presenters::instructions_not_updated)
            {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::warning(warning),
                    cx,
                );
                return;
            }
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
                _ => crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::success("Instructions saved"),
                    cx,
                ),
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
        crate::shell::native_sheet::push_host_notification(
            window,
            Notification::info("Saved. Newer edits remain."),
            cx,
        );
    }

    fn close_saved_editor(
        &mut self,
        create_context: Option<&CreateResourceContext>,
        saved: SavedResource,
        draft_cleanup_error: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let created = create_context.map(|context| context.kind);
        self.creation.end_creation();
        self.update_state(cx, |route| {
            route.clear();
            route.clear_error();
        });
        self.close_active_sheet(cx);
        let draft_cleanup_succeeded = draft_cleanup_error.is_none();
        if let Some(error) = draft_cleanup_error {
            crate::shell::native_sheet::push_host_notification(
                window,
                Notification::error(error),
                cx,
            );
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
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::warning(warning),
                    cx,
                );
            }
            // A new Resource before Setup is confirmed reaches no harness.
            Some(SaveCompletionNotice::Success(_))
                if create_context.is_some()
                    && desktop_app::setup_stage::SetupStageModel::get(cx)
                        .read(cx)
                        .stage()
                        == desktop_app::setup_stage::SetupStage::NotSetUp =>
            {
                crate::shell::setup_toasts::show_not_delivered(window, cx);
            }
            Some(SaveCompletionNotice::Success(message)) => {
                crate::shell::native_sheet::push_host_notification(
                    window,
                    Notification::success(message),
                    cx,
                );
            }
            None => {}
        }
        cx.emit(ResourceEditorEvent::Saved {
            resource_id: saved.resource_id,
            created,
            read_model: saved.read_model,
        });
    }

    fn show_name_taken(&self, message: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let name_input = self.state.read(cx).name.clone();
        self.update_state(cx, |route| {
            route.clear_error();
            route.name_error = Some(message);
        });
        let focus = name_input.read(cx).focus_handle(cx);
        crate::shell::native_sheet::focus_in_sheet_or_window(
            self.active_sheet.as_ref(),
            &focus,
            window,
            cx,
        );
    }

    fn reject_resource_save(
        &mut self,
        creates_resource: bool,
        save_request: AuthoringSaveRequest,
        outcome: AuthoringSaveOutcome,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |route, cx| {
            let message = match &outcome {
                AuthoringSaveOutcome::Failed { message }
                | AuthoringSaveOutcome::Conflict { message } => Some(message.clone()),
                AuthoringSaveOutcome::Committed { .. } => None,
            };
            route.complete_save(save_request, outcome, cx);
            if let Some(message) = message {
                route.set_error(message);
            }
            cx.notify();
        });
        if creates_resource && !self.has_open_sheet(cx) {
            self.open_resource_create_dialog(window, cx);
        }
    }
}
