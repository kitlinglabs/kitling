//! Version history in the instruction editor.
//!
//! User-wide instructions never show in the Library, so their versions open in their own
//! editor, in place of the text. A restore and a save each offer Undo, which restores the
//! version before.

use super::controller::submit_resource_mutation;
use super::editor_controller::ResourceEditorController;
use super::state::{EditorDraft, EditorSurface};
use crate::presenters::submission_error_message;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resources::resource_route::version_restore::notify_restore_failed;
use crate::routes::resources::version_history::{
    RESTORE_DRAFT_PENDING, RESTORE_FAILED, restore_error_message,
};
use desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent;
use desktop_app::resource_edit_session::drafts::new_app_draft_id;
use domain::identifiers::{ResourceId, RevisionId};
use domain::resource::NativeSourceRef;
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::read_models::{RevisionFileContent, RevisionFiles};
use gpui::{Context, Focusable as _, SharedString, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};

const UNDO_FAILED: &str = "Couldn’t undo. Try again.";

struct InstructionChangeNoticeId;

#[derive(Clone)]
pub(super) struct InstructionChange {
    pub(super) resource_id: ResourceId,
    pub(super) previous_head: RevisionId,
    pub(super) new_head: RevisionId,
}

impl ResourceEditorController {
    /// Loads the open instruction's versions, so the editor offers Version history only when
    /// there are earlier ones.
    pub(super) fn preload_instruction_history(
        &self,
        resource_id: ResourceId,
        name: SharedString,
        sources: Vec<NativeSourceRef>,
        cx: &mut Context<Self>,
    ) {
        self.instruction_history.update(cx, |history, cx| {
            history.preload(resource_id, name, sources, cx);
        });
    }

    pub(crate) fn open_instruction_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        let blocked = self.is_dirty(cx).then(|| RESTORE_DRAFT_PENDING.into());
        self.instruction_history.update(cx, |history, cx| {
            history.set_use_blocked(blocked, cx);
            history.focus(window, cx);
        });
        self.update_state(cx, |state| state.instruction_history_open = true);
        window.refresh();
    }

    pub(crate) fn close_instruction_history(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_state(cx, |state| state.instruction_history_open = false);
        let content = self.state.read(cx).content.clone();
        let focus = content.read(cx).focus_handle(cx);
        crate::shell::native_sheet::focus_in_sheet_or_window(
            self.active_sheet.as_ref(),
            &focus,
            window,
            cx,
        );
    }

    pub(super) fn use_instruction_version(&self, window: &Window, cx: &mut Context<Self>) {
        if self.is_dirty(cx) {
            return;
        }
        let request = self.instruction_history.update(cx, |history, cx| {
            cx.notify();
            history.begin_restore()
        });
        let Ok(request) = request else {
            return;
        };
        let (admission, receiver) =
            match submit_resource_mutation(&self.library, request.mutation(), cx) {
                Ok(parts) => parts,
                Err(error) => {
                    self.instruction_history.update(cx, |history, cx| {
                        history.fail_restore(&request, submission_error_message(error), false);
                        cx.notify();
                    });
                    return;
                }
            };
        let ticket = self.begin_mutation(cx);
        crate::shell::native_sheet::detach_in_host(window, cx, async move |editor, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = editor.update_in(cx, |this, window, cx| {
                this.finish_mutation(ticket, cx);
                if !this
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(admission)
                {
                    return;
                }
                let (message, stale) = match result {
                    Ok(LibraryMutationUpdate::Completed {
                        read_model,
                        outcome:
                            MutationOutcome::ResourceCommitted {
                                head_revision_id, ..
                            },
                        ..
                    }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        this.instruction_history.update(cx, |history, cx| {
                            history.finish_restore(&request, cx);
                        });
                        let change = InstructionChange {
                            resource_id: request.resource_id.clone(),
                            previous_head: request.expected_head_revision_id.clone(),
                            new_head: *head_revision_id,
                        };
                        this.close_instruction_history(window, cx);
                        this.reload_instruction(
                            change.resource_id.clone(),
                            change.new_head.clone(),
                            window,
                            cx,
                        );
                        this.notify_instruction_change(true, change, window, cx);
                        return;
                    }
                    Ok(LibraryMutationUpdate::Completed { .. }) => (RESTORE_FAILED, false),
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        restore_error_message(&error)
                    }
                };
                let shown = this.instruction_history.update(cx, |history, cx| {
                    cx.notify();
                    history.fail_restore(&request, message, stale)
                });
                if !shown {
                    notify_restore_failed(&request, message, window, cx);
                }
            });
        });
    }

    pub(super) fn notify_instruction_change(
        &self,
        restored: bool,
        change: InstructionChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file_name = self
            .global_instruction_file_name(&change.resource_id, cx)
            .unwrap_or_else(|| "Instructions".to_owned());
        let message = if restored {
            format!("Restored {file_name}")
        } else {
            format!("{file_name} saved")
        };
        let key = gpui::SharedString::from(change.resource_id.to_string());
        let editor = cx.weak_entity();
        let notification = Notification::success(message).action(move |_, _, _| {
            let editor = editor.clone();
            let change = change.clone();
            Button::new("instruction-undo")
                .label("Undo")
                .on_click(move |_, window, cx| {
                    let _ = editor.update(cx, |this, cx| {
                        this.undo_instruction_change(&change, window, cx);
                    });
                })
        });
        crate::shell::native_sheet::push_host_notification(
            window,
            notification.id1::<InstructionChangeNoticeId>(key),
            cx,
        );
    }

    fn undo_instruction_change(
        &self,
        change: &InstructionChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mutation = LibraryMutation::RestoreRevision {
            resource_id: change.resource_id.clone(),
            revision_id: change.previous_head.clone(),
            expected_head_revision_id: change.new_head.clone(),
        };
        let Ok((admission, receiver)) = submit_resource_mutation(&self.library, mutation, cx)
        else {
            window.push_notification(Notification::error(UNDO_FAILED), cx);
            return;
        };
        let resource_id = change.resource_id.clone();
        let ticket = self.begin_mutation(cx);
        cx.spawn_in(window, async move |editor, cx| {
            let result = receiver.recv().await;
            let _ = editor.update_in(cx, |this, window, cx| {
                this.finish_mutation(ticket, cx);
                if !this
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
                        outcome:
                            MutationOutcome::ResourceCommitted {
                                head_revision_id, ..
                            },
                        ..
                    }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                        this.reload_instruction(resource_id, *head_revision_id, window, cx);
                    }
                    _ => window.push_notification(Notification::error(UNDO_FAILED), cx),
                }
            });
        })
        .detach();
    }

    fn global_instruction_file_name(
        &self,
        resource_id: &ResourceId,
        cx: &Context<Self>,
    ) -> Option<String> {
        crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            None,
        )
        .into_iter()
        .find(|entry| entry.id == *resource_id)
        .map(|entry| entry.title())
    }

    /// Keeps the open instruction on its current version when something other than this editor
    /// saves it: read again while unedited, and otherwise a conflict to settle. The Library's
    /// status names the change; its details never reach the editor through the selection.
    pub(super) fn follow_outside_change(&mut self, window: &Window, cx: &Context<Self>) {
        let state = self.state.read(cx);
        let Some(ResourceAuthoringIntent::Update {
            resource_id,
            base_bundle_digest,
            ..
        }) = state.intent()
        else {
            return;
        };
        if state.instruction_context.is_none()
            || state.is_saving()
            || state.authoring.is_conflicted()
            || self
                .library_route
                .read(cx)
                .resource_mutation_pending(resource_id)
        {
            return;
        }
        let Some(current) = self.instruction_digest(resource_id, cx) else {
            return;
        };
        if current == *base_bundle_digest {
            return;
        }
        let session = state.authoring.session_generation();
        let followed = Some((session, current));
        if self.followed_version == followed {
            return;
        }
        let Some(handle) = self.library.read(cx).request_handle(cx) else {
            return;
        };
        let resource_id = resource_id.clone();
        self.followed_version = followed;
        let read = handle.read_resource_detail(resource_id.clone(), cx);
        cx.spawn_in(window, async move |editor, cx| {
            let read = read.await;
            let _ = editor.update_in(cx, |this, window, cx| {
                if this.state.read(cx).authoring.session_generation() != session {
                    return;
                }
                let head = match read {
                    Ok(detail) => detail.head_revision_id,
                    Err(error) => {
                        tracing::warn!(error = %error.detail, "could not read the instruction saved elsewhere");
                        this.followed_version = None;
                        return;
                    }
                };
                // The status can also be the one that is behind.
                let opened_at_head = matches!(
                    this.intent(cx),
                    Some(ResourceAuthoringIntent::Update { expected_head_revision_id, .. })
                        if expected_head_revision_id == head
                );
                if opened_at_head {
                    return;
                }
                if this.is_dirty(cx) {
                    this.update_state(cx, |state| state.authoring.replaced_elsewhere(&resource_id));
                } else {
                    this.reload_instruction(resource_id, head, window, cx);
                }
            });
        })
        .detach();
    }

    fn instruction_digest(&self, resource_id: &ResourceId, cx: &Context<Self>) -> Option<String> {
        crate::routes::library::library_projection::global_instruction_summaries_from_read_model(
            self.library_route
                .read(cx)
                .model()
                .library_status_read_model
                .as_deref(),
            None,
        )
        .into_iter()
        .find(|entry| entry.id == *resource_id)
        .map(|entry| entry.bundle_digest)
    }

    /// Reloads the editor open on `resource_id`, unedited, at `head`, from that version's file:
    /// the Library never lists user-wide instructions, so their detail cannot load through its
    /// selection. Nothing happens when the editor shows something else or holds edits.
    pub(super) fn reload_instruction(
        &self,
        resource_id: ResourceId,
        head: RevisionId,
        window: &Window,
        cx: &Context<Self>,
    ) {
        if !self.editing_unchanged_instruction(&resource_id, cx) {
            return;
        }
        let Some(receiver) = self
            .library
            .read(cx)
            .request_handle(cx)
            .and_then(|handle| handle.request_revision_files(resource_id.clone(), head))
        else {
            return;
        };
        cx.spawn_in(window, async move |editor, cx| {
            let Ok(files) = receiver.recv().await else {
                return;
            };
            let _ = editor.update_in(cx, |this, window, cx| {
                this.finish_instruction_reload(&resource_id, &files, window, cx);
            });
        })
        .detach();
    }

    fn editing_unchanged_instruction(&self, resource_id: &ResourceId, cx: &Context<Self>) -> bool {
        matches!(
            self.intent(cx),
            Some(ResourceAuthoringIntent::Update { resource_id: ref id, .. }) if id == resource_id
        ) && !self.is_dirty(cx)
            && self.state.read(cx).instruction_context.is_some()
    }

    fn finish_instruction_reload(
        &self,
        resource_id: &ResourceId,
        files: &RevisionFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ([instruction_file], true) = (
            files.files.as_slice(),
            self.editing_unchanged_instruction(resource_id, cx),
        ) else {
            return;
        };
        let RevisionFileContent::Text(text) = &instruction_file.content else {
            return;
        };
        let Some(ResourceAuthoringIntent::Update {
            invocation_policy,
            expected_head_revision_id,
            ..
        }) = self.intent(cx)
        else {
            return;
        };
        if expected_head_revision_id == files.revision_id {
            return;
        }
        let intent = ResourceAuthoringIntent::Update {
            resource_id: resource_id.clone(),
            expected_head_revision_id: files.revision_id.clone(),
            base_bundle_digest: files.bundle_digest.to_string(),
            invocation_policy,
        };
        let draft_id = new_app_draft_id().ok();
        let history = self.instruction_history.read(cx);
        let name = history.resource_name().clone();
        let sources = history.sources().to_vec();
        self.state.update(cx, |state, cx| {
            let draft = EditorDraft {
                content: text.clone(),
                ..state.current_draft(cx)
            };
            let instruction_context = state.instruction_context.clone();
            let reading = state.surface == EditorSurface::Preview;
            state.clear();
            if state.start_editor(intent, &draft, window, cx) {
                if let Some(draft_id) = draft_id {
                    state.set_draft_id(draft_id);
                }
                state.instruction_context = instruction_context;
                // A page that was read is not opened for editing by a new version.
                if reading {
                    state.set_surface(EditorSurface::Preview, window, cx);
                }
            }
            cx.notify();
        });
        self.preload_instruction_history(resource_id.clone(), name, sources, cx);
    }
}
