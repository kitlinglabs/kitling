//! Resource-inspector editing, draft persistence, and save admission for the Resources route.
//! Draft persistence and recovery run through the workflow shared with the editor sheet
//! ([`crate::routes::resource_editor::drafts`]).

use super::InlineEditStatus;
use super::ResourceRoute;
use crate::presenters::{resource_save_failure, submission_error_message};
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resource_editor::controller::{
    RESOURCE_DISCARD_DETAIL, confirm_discard_changes,
};
use crate::routes::resource_editor::drafts::{
    EDITOR_DRAFT_DEBOUNCE_DELAY, ResourceDraftHost, SaveCompletionNotice, clear_host_draft,
    persist_host_draft, recover_host_draft, save_completion_notice, save_failure_is_conflict,
};
use crate::routes::resources::resource_inspector::{ResourceInspectorField, ResourceInspectorView};
use crate::routes::resources::resource_presenters::duplicate_leading_title;
use desktop_app::resource_edit_session::drafts::{
    DraftPersistence, DraftTracker, build_resource_draft,
};
use desktop_app::resource_edit_session::{
    ResourceEditRecoveryRequest, ResourceEditSession, ResourceEditStatus, SaveCompletionAdmission,
    SaveOutcome, SaveRequest,
};
use desktop_app::supervisor::LibraryRequestHandle;
use domain::resource::ResourceKind;
use domain::{
    draft::ResourceDraft,
    identifiers::{DraftId, ResourceId, ResourceSlug},
    inputs::UpdateResourceInput,
};
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{Context, PromptButton, PromptLevel, SharedString, Task, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};

/// One inspector edit: draft work started for it is dropped once the session moves on.
#[derive(Clone, Debug)]
pub(crate) struct ResourceEditIdentity {
    resource_id: ResourceId,
    session_id: uuid::Uuid,
    edit_generation: u64,
}

impl ResourceRoute {
    pub(crate) fn resource_inspector_input_changed(
        &mut self,
        field: ResourceInspectorField,
        cx: &mut Context<Self>,
    ) {
        // Inspector events come from the built inspector, so it exists here.
        let Some(inspector) = self.inspector_view.clone() else {
            return;
        };
        let generation = self
            .workflow
            .edit
            .session
            .as_ref()
            .map(ResourceEditSession::edit_generation);
        let preview_content = {
            let inspector = inspector.read(cx);
            match field {
                ResourceInspectorField::Name => {
                    if let Some(session) = self.workflow.edit.session.as_mut() {
                        session.edit_name_str(&inspector.name().read(cx).value());
                    }
                    false
                }
                ResourceInspectorField::Description => {
                    if let Some(session) = self.workflow.edit.session.as_mut() {
                        session.edit_description_str(&inspector.description().read(cx).value());
                    }
                    false
                }
                ResourceInspectorField::Content => {
                    if let Some(session) = self.workflow.edit.session.as_mut() {
                        session.edit_content_str(&inspector.content().read(cx).value());
                    }
                    true
                }
            }
        };
        // An input set to the value the session already holds (a synced or discarded field) is
        // not an edit.
        if self
            .workflow
            .edit
            .session
            .as_ref()
            .map(ResourceEditSession::edit_generation)
            == generation
        {
            return;
        }
        self.resource_edit_state_changed(preview_content, cx);
    }

    pub(crate) fn set_resource_model_invocation(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.selected_detail().is_none_or(|detail| {
            detail.resource.kind == domain::resource::ResourceKind::Instruction
        }) {
            return;
        }
        let Some(session) = self.workflow.edit.session.as_mut() else {
            return;
        };
        session.edit_model_invocation(enabled);
        self.resource_edit_state_changed(false, cx);
    }

    /// Reacts to an edit-session change; `preview_content` re-renders the preview from the
    /// session's current content without copying it.
    pub(crate) fn resource_edit_state_changed(
        &mut self,
        preview_content: bool,
        cx: &mut Context<Self>,
    ) {
        let (resource_id, session_id, edit_generation, edit_status) = {
            let Some(session) = self.workflow.edit.session.as_mut() else {
                return;
            };
            (
                session.resource_id().clone(),
                session.session_id(),
                session.edit_generation(),
                session.status(),
            )
        };
        if preview_content
            && let Some(inspector) = self.inspector_view.clone()
            && !inspector.read(cx).editing()
            && let Some(session) = self.workflow.edit.session.as_ref()
        {
            inspector.update(cx, |inspector, cx| {
                inspector.replace_preview(session.current_snapshot().content(), cx);
                cx.notify();
            });
            cx.notify();
        }

        if edit_status == ResourceEditStatus::Clean {
            self.workflow.edit.draft_write.cancel();
            if let Some(draft_id) = self.workflow.edit.draft_id.clone() {
                let handle = self.library.read(cx).request_handle();
                self.clear_resource_edit_draft(resource_id, draft_id, handle, cx);
            }
        } else {
            self.workflow.edit.draft_write.schedule(
                EDITOR_DRAFT_DEBOUNCE_DELAY,
                cx,
                move |this, cx| {
                    this.persist_resource_edit_draft(resource_id, session_id, edit_generation, cx);
                    cx.notify();
                },
            );
        }

        cx.notify();
    }

    /// Commits a finished inspector edit as a new version: a field lost focus or took
    /// Cmd-Return, Edit was left, Cmd-S was pressed, or the person moved on. Typing alone never
    /// commits; the recovery draft keeps unfinished text. A rename that changes the name AI
    /// harnesses invoke the Resource by asks first. The task resolves `false` when the person
    /// declines the rename, and `true` otherwise.
    pub(crate) fn commit_resource_edit(&mut self, cx: &mut Context<Self>) -> Task<bool> {
        if self.workflow.edit.discard_pending() {
            return Task::ready(true);
        }
        let savable = match self.workflow.edit.status() {
            None | Some(InlineEditStatus::AwaitingRename | InlineEditStatus::Discarding) => {
                return Task::ready(true);
            }
            Some(InlineEditStatus::Saving | InlineEditStatus::SavingWithQueuedCommit) => {
                // Saved once the save in flight completes.
                self.workflow.edit.queue_commit();
                cx.notify();
                return Task::ready(true);
            }
            Some(InlineEditStatus::Dirty | InlineEditStatus::Error) => true,
            Some(
                InlineEditStatus::Clean | InlineEditStatus::Invalid | InlineEditStatus::Conflict,
            ) => false,
        };
        let current = self
            .selected_detail()
            .map(|detail| (detail.resource.kind, detail.resource.slug.clone()));
        let Some(session) = self.workflow.edit.session.as_mut() else {
            return Task::ready(true);
        };
        if session.empties_content() {
            return Task::ready(true);
        }
        if savable
            && let Some((kind, slug)) = current
            && let Some(renamed) = changes_invocation_name(kind, &slug, session)
            && let Some(window) = self.workflow.edit.notice_window
        {
            let from = session.base_snapshot().name().to_owned();
            let to = session.current_snapshot().name().to_owned();
            let session_id = session.session_id();
            let detail = format!("AI harnesses will invoke it as {renamed} instead of {slug}.");
            return self.confirm_rename(session_id, &from, &to, detail, window, cx);
        }
        let Some(request) = session.begin_save() else {
            return Task::ready(true);
        };
        let draft_id = self.workflow.edit.draft_id.clone();
        self.submit_resource_edit_request(request, draft_id, cx);
        cx.notify();
        Task::ready(true)
    }

    /// Asks before a rename changes the Resource's invocation name; `detail` names both. Nothing
    /// is submitted while the person decides: the edit waits in `AwaitingRename`, not `Saving`.
    /// Resolves whether the rename was confirmed.
    fn confirm_rename(
        &mut self,
        session_id: uuid::Uuid,
        from: &str,
        to: &str,
        detail: String,
        window: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.workflow.edit.await_rename();
        cx.notify();
        let title = format!("Rename “{from}” to “{to}”?");
        // The window is mid-update while the route reacts to its input, so prompt afterwards.
        cx.spawn(async move |route, cx| {
            let Ok(prompt) = window.update(cx, |_, window, cx| {
                window.prompt(
                    PromptLevel::Info,
                    &title,
                    Some(&detail),
                    &[PromptButton::cancel("Cancel"), PromptButton::ok("Rename")],
                    cx,
                )
            }) else {
                return false;
            };
            let confirmed = matches!(prompt.await, Ok(1));
            let _ = window.update(cx, |_, window, cx| {
                let _ = route.update(cx, |route, cx| {
                    route.finish_rename_confirmation(session_id, confirmed, window, cx);
                });
            });
            confirmed
        })
    }

    /// Answers the rename prompt of `session_id`: a confirmed rename saves the edit, a declined
    /// one gives the name edit up. The answer applies to the edit it asked about even after the
    /// inspector moved on: Rename saves it, and Cancel leaves it as the recovery draft written
    /// when it was left.
    fn finish_rename_confirmation(
        &mut self,
        session_id: uuid::Uuid,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.workflow.edit.finish_rename(session_id) {
            if let Some(mut left) = self.workflow.edit.take_left_rename(session_id)
                && confirmed
                && let Some(request) = left.session.begin_save()
            {
                let draft_id = left.draft_id.clone();
                self.workflow.edit.keep_left(left);
                self.submit_resource_edit_request(request, draft_id, cx);
            }
            return;
        }
        if !confirmed {
            self.revert_resource_edit_field(ResourceInspectorField::Name, window, cx);
            return;
        }
        if let Some(request) = self
            .workflow
            .edit
            .session
            .as_mut()
            .and_then(ResourceEditSession::begin_save)
        {
            let draft_id = self.workflow.edit.draft_id.clone();
            self.submit_resource_edit_request(request, draft_id, cx);
        }
        cx.notify();
    }

    /// Leaves the edit as the inspector moves on: its recovery draft is written now rather than
    /// after the typing pause, so a save that then fails loses nothing, and the edit is
    /// committed. An edit the person chose to discard is neither written nor committed, and one
    /// Use this version is still asking about is written but not committed.
    pub(crate) fn leave_resource_edit(&mut self, cx: &mut Context<Self>) {
        let edit = &mut self.workflow.edit;
        edit.draft_write.cancel();
        let (write_draft, commit) = edit.leaving_keeps();
        if write_draft
            && let Some(session) = edit
                .session
                .as_ref()
                .filter(|session| session.status() != ResourceEditStatus::Clean)
        {
            let (resource_id, session_id, edit_generation) = (
                session.resource_id().clone(),
                session.session_id(),
                session.edit_generation(),
            );
            self.persist_resource_edit_draft(resource_id, session_id, edit_generation, cx);
        }
        if commit {
            self.commit_resource_edit(cx).detach();
        }
    }

    /// Whether `resource_id` has an inspector edit that is not saved, or a stored draft.
    pub(crate) fn has_unsaved_edit(&self, resource_id: &ResourceId) -> bool {
        self.workflow
            .edit
            .session
            .as_ref()
            .filter(|session| session.resource_id() == resource_id)
            .is_some_and(|session| {
                session.status() != ResourceEditStatus::Clean
                    || self.workflow.edit.drafts.persistence() != DraftPersistence::Clean
            })
    }

    /// Escape while editing: leaves Edit without committing, as Escape cancels the editor sheet
    /// and the New resource dialog. Unsaved edits are asked about first, with the sheet's
    /// question: Discard changes drops them (as the unsaved row's Discard does), Keep editing
    /// stays. While a save or a rename question is in flight, Escape does nothing. A clean edit
    /// is first checked against the fields' text, so text the edit was not yet told about still
    /// counts as unsaved.
    pub(crate) fn cancel_resource_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow.edit.status() == Some(InlineEditStatus::Clean) {
            for field in [
                ResourceInspectorField::Name,
                ResourceInspectorField::Description,
                ResourceInspectorField::Content,
            ] {
                self.resource_inspector_input_changed(field, cx);
            }
        }
        match self.workflow.edit.status() {
            None | Some(InlineEditStatus::Clean) => self.stop_resource_editing(cx),
            Some(
                InlineEditStatus::Dirty
                | InlineEditStatus::Invalid
                | InlineEditStatus::Error
                | InlineEditStatus::Conflict,
            ) => {
                let discard = confirm_discard_changes(RESOURCE_DISCARD_DETAIL, window, cx);
                cx.spawn_in(window, async move |route, cx| {
                    if !discard.await {
                        return;
                    }
                    let _ = route.update_in(cx, |route, window, cx| {
                        route.discard_and_finish_editing(window, cx);
                    });
                })
                .detach();
            }
            Some(
                InlineEditStatus::Saving
                | InlineEditStatus::SavingWithQueuedCommit
                | InlineEditStatus::AwaitingRename
                | InlineEditStatus::Discarding,
            ) => {}
        }
    }

    /// The header's Cancel: drops what changed, without asking (Cancel is the answer), and
    /// returns to reading. With nothing changed it only returns to reading. While a save or a
    /// rename question is in flight it does nothing.
    pub(crate) fn discard_and_finish_editing(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.workflow.edit.status() {
            None | Some(InlineEditStatus::Clean) => {}
            Some(
                InlineEditStatus::Dirty
                | InlineEditStatus::Invalid
                | InlineEditStatus::Error
                | InlineEditStatus::Conflict,
            ) => self.discard_resource_edit(window, cx),
            Some(
                InlineEditStatus::Saving
                | InlineEditStatus::SavingWithQueuedCommit
                | InlineEditStatus::AwaitingRename
                | InlineEditStatus::Discarding,
            ) => return,
        }
        self.stop_resource_editing(cx);
    }

    /// Save (the header's button or its shortcut): while editing, a changed edit becomes a
    /// version and the details return to reading, since leaving Edit commits; with nothing
    /// changed it does nothing. An unsaved edit outside Edit (a restored draft) is committed.
    pub(crate) fn save_and_finish_editing(&mut self, cx: &mut Context<Self>) {
        let editing = self
            .inspector_view
            .as_ref()
            .is_some_and(|inspector| inspector.read(cx).editing());
        if !editing {
            self.commit_resource_edit(cx).detach();
            return;
        }
        if self.workflow.edit.status() == Some(InlineEditStatus::Dirty) {
            self.update_resource_inspector(cx, ResourceInspectorView::finish_editing);
        }
    }

    /// Returns the details to reading. Nothing is unsaved by now, so leaving Edit commits nothing.
    fn stop_resource_editing(&self, cx: &mut Context<Self>) {
        self.update_resource_inspector(cx, ResourceInspectorView::finish_editing);
    }

    /// Discard in the unsaved row: every field shows the current version again and the stored
    /// draft is deleted.
    pub(crate) fn discard_resource_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(snapshot) = self
            .workflow
            .edit
            .session
            .as_mut()
            .map(ResourceEditSession::discard_edits)
        else {
            return;
        };
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.replace_edit_snapshot(&snapshot, window, cx);
        });
        self.resource_edit_state_changed(true, cx);
    }

    /// Discards `resource_id`'s inspector edit for Use this version, once the caller deleted its
    /// stored draft: no draft work is started here.
    pub(crate) fn discard_resource_edit_of(
        &mut self,
        resource_id: &ResourceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self
            .workflow
            .edit
            .session
            .as_mut()
            .filter(|session| session.resource_id() == resource_id)
            .map(ResourceEditSession::discard_edits)
        else {
            return;
        };
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.replace_edit_snapshot(&snapshot, window, cx);
        });
        let edit = &mut self.workflow.edit;
        edit.draft_write.cancel();
        edit.drafts.set(DraftPersistence::Clean);
        cx.notify();
    }

    /// Gives up `field`'s edit (a declined rename): it shows the current version's value again.
    /// Once nothing else is edited, the recovery draft is deleted.
    pub(crate) fn revert_resource_edit_field(
        &mut self,
        field: ResourceInspectorField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.workflow.edit.session.as_mut() else {
            return;
        };
        let value = match field {
            ResourceInspectorField::Name => session.revert_name(),
            ResourceInspectorField::Description => session.revert_description(),
            ResourceInspectorField::Content => return,
        };
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.set_field_value(field, &value, window, cx);
        });
        self.resource_edit_state_changed(false, cx);
    }

    /// "Title appears twice · Remove one": the body loses its repeated opening `# Title` as an
    /// ordinary edit, shown in the inspector and committed as a version. Does nothing while
    /// another edit is open or when the body does not repeat its title.
    pub(crate) fn remove_duplicate_title(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.workflow.edit.status() != Some(InlineEditStatus::Clean) {
            return;
        }
        let Some(session) = self.workflow.edit.session.as_mut() else {
            return;
        };
        let Some(content) = duplicate_leading_title(session.current_snapshot().content()) else {
            return;
        };
        session.edit_content_str(&content);
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.set_field_value(ResourceInspectorField::Content, &content, window, cx);
        });
        self.resource_edit_state_changed(true, cx);
        self.commit_resource_edit(cx).detach();
    }

    fn resource_edit_accepts(
        &self,
        resource_id: &ResourceId,
        session_id: uuid::Uuid,
        edit_generation: u64,
    ) -> bool {
        self.workflow.edit.session.as_ref().is_some_and(|session| {
            session.accepts_generation(resource_id, session_id, edit_generation)
        })
    }

    /// The active session's identity when it edits `resource_id`.
    fn resource_edit_identity(&self, resource_id: &ResourceId) -> Option<ResourceEditIdentity> {
        self.workflow
            .edit
            .session
            .as_ref()
            .filter(|session| session.resource_id() == resource_id)
            .map(|session| ResourceEditIdentity {
                resource_id: resource_id.clone(),
                session_id: session.session_id(),
                edit_generation: session.edit_generation(),
            })
    }

    fn persist_resource_edit_draft(
        &mut self,
        resource_id: ResourceId,
        session_id: uuid::Uuid,
        edit_generation: u64,
        cx: &mut Context<Self>,
    ) {
        let edit = ResourceEditIdentity {
            resource_id,
            session_id,
            edit_generation,
        };
        if self.edit_drafts(&edit).is_none() {
            return;
        }
        let Some(draft_id) = self.workflow.edit.draft_id.clone() else {
            return;
        };
        let Some(detail) = self.selected_detail() else {
            return;
        };
        let Some(snapshot) = self
            .workflow
            .edit
            .session
            .as_ref()
            .map(|session| session.current_snapshot().clone())
        else {
            return;
        };
        let base_bundle_digest = self
            .workflow
            .edit
            .base_bundle_digest
            .clone()
            .unwrap_or_else(|| detail.resource.bundle_digest.to_string());
        let draft = build_resource_draft(
            draft_id,
            edit.resource_id.clone(),
            detail.head_revision_id.clone(),
            base_bundle_digest,
            detail.resource.kind,
            &snapshot,
            edit_generation,
        )
        .map(|draft| draft.with_invocation_policy(snapshot.invocation_policy()));
        let handle = self.library.read(cx).request_handle();
        persist_host_draft(self, edit, draft, handle, cx);
    }

    pub(crate) fn request_resource_edit_draft(&self, window: &Window, cx: &Context<Self>) {
        let Some(request) = self
            .workflow
            .edit
            .session
            .as_ref()
            .and_then(ResourceEditSession::recovery_request)
        else {
            return;
        };
        let handle = self.library.read(cx).request_handle();
        let Some(response) = handle
            .as_ref()
            .and_then(|handle| handle.request_resource_draft(request.resource_id().clone()))
        else {
            return;
        };
        recover_host_draft(request, response, handle, window, cx);
    }

    fn clear_resource_edit_draft(
        &mut self,
        resource_id: ResourceId,
        draft_id: DraftId,
        handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        let edit = self.resource_edit_identity(&resource_id);
        clear_host_draft(self, edit, resource_id, draft_id, handle, cx);
    }

    /// Submits `request`. `draft_id` is the draft this save makes obsolete; it travels with the
    /// save, because the session that names it may be gone by the answer, even when the
    /// Resource is selected again.
    fn submit_resource_edit_request(
        &mut self,
        request: SaveRequest,
        draft_id: Option<DraftId>,
        cx: &mut Context<Self>,
    ) {
        let mutation = LibraryMutation::UpdateResource {
            input: UpdateResourceInput {
                id: request.resource_id().clone(),
                name: request.snapshot().name().to_owned(),
                description: request.snapshot().description().to_owned(),
                content: request.snapshot().content().to_owned(),
                tags: request.snapshot().tags().to_vec(),
                invocation_policy: request.snapshot().invocation_policy(),
            },
            precondition: domain::lineage::Precondition::Head(
                request.expected_head_revision_id().clone(),
            ),
        };
        let (admission, receiver) =
            match crate::routes::resource_editor::controller::submit_resource_mutation(
                &self.library,
                mutation,
                cx,
            ) {
                Ok(parts) => parts,
                Err(error) => {
                    let outcome = SaveOutcome::Failed {
                        message: submission_error_message(error).into(),
                    };
                    self.complete_resource_edit_save(request, draft_id, outcome, None, None, cx);
                    return;
                }
            };
        // A re-open may leave the window detached when the answer arrives; this handle still
        // reaches the save's Library, and cannot reach another.
        let draft_handle = self.library.read(cx).request_handle();
        // What a refused name is called: a Skill named "Review" clashes only with Skills.
        let kind = self
            .selected_detail()
            .filter(|detail| &detail.resource.id == request.resource_id())
            .map(|detail| detail.resource.kind);
        cx.spawn(async move |view, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This save was cancelled"));
            let _ = view.update(cx, |this, cx| {
                if !this.library.read(cx).session().same_library(admission) {
                    return;
                }
                let outcome = inspector_save_outcome(&result, kind, request.snapshot().name());
                let notice = inspector_save_notice(&result);
                if let (
                    SaveOutcome::Committed { .. },
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }),
                ) = (&outcome, result)
                {
                    this.library_route.update(cx, |route, cx| {
                        route.accept_status(read_model);
                        cx.notify();
                    });
                }
                this.complete_resource_edit_save(
                    request,
                    draft_id,
                    outcome,
                    notice,
                    draft_handle,
                    cx,
                );
                cx.notify();
            });
        })
        .detach();
    }

    fn complete_resource_edit_save(
        &mut self,
        request: SaveRequest,
        draft_id: Option<DraftId>,
        outcome: SaveOutcome,
        notice: Option<SaveCompletionNotice>,
        draft_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        let resource_id = request.resource_id().clone();
        let owned = self
            .workflow
            .edit
            .session
            .as_ref()
            .is_some_and(|session| session.owns(&request));
        if !owned {
            self.complete_left_resource_edit_save(request, outcome, draft_handle, cx);
            return;
        }
        let committed_identity = match &outcome {
            SaveOutcome::Committed {
                head_revision_id,
                bundle_digest,
                updated_at,
            } => Some((
                head_revision_id.clone(),
                bundle_digest.clone(),
                updated_at.clone(),
            )),
            SaveOutcome::Failed { .. } | SaveOutcome::Conflict { .. } => None,
        };
        let committed_snapshot = request.snapshot().clone();
        let follow_up = self.workflow.edit.take_queued();
        let Some(session) = self.workflow.edit.session.as_mut() else {
            return;
        };
        let admission = session.complete_save_with_follow_up(
            request,
            outcome,
            follow_up && !self.saves_suspended,
        );
        let committed_identity = committed_identity
            .filter(|_| matches!(&admission, SaveCompletionAdmission::Committed { .. }));
        let settled = matches!(
            &admission,
            SaveCompletionAdmission::Committed { follow_up: None }
        );
        // The draft may hold edits newer than this save; it goes only once nothing is unsaved.
        let clean = session.status() == ResourceEditStatus::Clean;
        if let SaveCompletionAdmission::Committed {
            follow_up: Some(request),
        } = admission
        {
            self.submit_resource_edit_request(request, draft_id.clone(), cx);
        }
        let Some((head_revision_id, bundle_digest, updated_at)) = committed_identity else {
            return;
        };
        self.workflow.edit.base_bundle_digest = Some(bundle_digest.clone());
        self.workflow.inspector.replace_committed_resource(
            resource_id.as_str(),
            &committed_snapshot,
            &bundle_digest,
            &updated_at,
            head_revision_id,
        );
        cx.notify();
        if clean && let Some(draft_id) = draft_id {
            self.workflow.edit.drafts.set(DraftPersistence::Clean);
            self.clear_resource_edit_draft(resource_id.clone(), draft_id, draft_handle, cx);
        }
        self.library
            .update(cx, LibrarySessionController::request_library_resource_page);
        match notice {
            // An inline save confirms quietly; a warning needs the person's attention.
            Some(SaveCompletionNotice::Warning(warning)) => {
                if let Some(window) = self.workflow.edit.notice_window {
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, cx| {
                            window.push_notification(Notification::warning(warning), cx);
                        });
                    });
                }
            }
            Some(SaveCompletionNotice::Success(_)) if settled => {
                self.update_resource_inspector(cx, |inspector, cx| {
                    inspector.show_saved_feedback(cx);
                });
            }
            Some(SaveCompletionNotice::Success(_)) | None => {}
        }
    }

    /// Settles a save of an edit the inspector moved away from, perhaps back to the same
    /// Resource with a new session. A commit saves the edit queued behind it, as it would have
    /// without moving on, and deletes the draft only once nothing newer is unsaved. A save that
    /// fails, or leaves the edit unsaved, tells the person, naming the Resource; its text stays
    /// as the recovery draft written when the inspector moved on.
    fn complete_left_resource_edit_save(
        &mut self,
        request: SaveRequest,
        outcome: SaveOutcome,
        draft_handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        let Some(mut left) = self.workflow.edit.take_left_owner(&request) else {
            return;
        };
        let follow_up = left.hold == super::CommitHold::Queued && !self.saves_suspended;
        left.hold = super::CommitHold::None;
        match left
            .session
            .complete_save_with_follow_up(request, outcome, follow_up)
        {
            SaveCompletionAdmission::Stale => self.workflow.edit.keep_left(left),
            SaveCompletionAdmission::Committed {
                follow_up: Some(request),
            } => {
                let draft_id = left.draft_id.clone();
                self.workflow.edit.keep_left(left);
                self.submit_resource_edit_request(request, draft_id, cx);
            }
            SaveCompletionAdmission::Committed { follow_up: None }
                if left.session.status() == ResourceEditStatus::Clean =>
            {
                if let Some(draft_id) = left.draft_id {
                    let resource_id = left.session.resource_id().clone();
                    clear_host_draft(self, None, resource_id, draft_id, draft_handle, cx);
                }
            }
            SaveCompletionAdmission::Committed { .. } | SaveCompletionAdmission::Failed => {
                let Some(window) = self.workflow.edit.notice_window else {
                    return;
                };
                let message = left_save_failure_message(left.session.current_snapshot().name());
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, cx| {
                        window.push_notification(Notification::error(message), cx);
                    });
                });
            }
        }
    }
}

/// The notice for a failed save of a Resource the inspector no longer shows.
fn left_save_failure_message(name: &str) -> String {
    format!("Couldn’t save “{name}”. Your edits are kept; open it to try again.")
}

/// The slug committing `session` moves the Resource to, when AI harnesses would invoke it by
/// another name: Skills, Agents, and Commands are delivered under their slug (the Skill's folder
/// and the `name` field), so a slug change renames the delivered copy. `slug` is the Resource's
/// own; storage derives the new one the same way ([`ResourceSlug::after_rename`]). Instructions
/// keep their fixed file names.
fn changes_invocation_name(
    kind: ResourceKind,
    slug: &ResourceSlug,
    session: &ResourceEditSession,
) -> Option<ResourceSlug> {
    let from = session.base_snapshot().name();
    let to = session.current_snapshot().name();
    if kind == ResourceKind::Instruction || from == to {
        return None;
    }
    Some(slug.after_rename(to, kind)).filter(|renamed| renamed != slug)
}

/// Maps what the mutation lane returned for an inspector save onto the edit session's outcome,
/// with the same typed-conflict rule and failure copy as the editor sheet.
fn inspector_save_outcome(
    result: &Result<LibraryMutationUpdate, LibraryMutationError>,
    kind: Option<ResourceKind>,
    name: &str,
) -> SaveOutcome {
    match result {
        Ok(LibraryMutationUpdate::Completed {
            outcome:
                MutationOutcome::ResourceCommitted {
                    head_revision_id,
                    bundle_digest,
                    updated_at,
                    ..
                },
            ..
        }) => SaveOutcome::Committed {
            head_revision_id: (**head_revision_id).clone(),
            bundle_digest: bundle_digest.to_string(),
            updated_at: (**updated_at).clone(),
        },
        Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
            let message = resource_save_failure(error, kind, name)
                .message()
                .to_owned();
            if save_failure_is_conflict(error) {
                SaveOutcome::Conflict { message }
            } else {
                SaveOutcome::Failed { message }
            }
        }
        Ok(LibraryMutationUpdate::Completed { .. }) => SaveOutcome::Failed {
            message: "The Resource save returned no committed head.".into(),
        },
    }
}

/// The notice an inspector save raises once it commits, chosen as for the editor sheet.
fn inspector_save_notice(
    result: &Result<LibraryMutationUpdate, LibraryMutationError>,
) -> Option<SaveCompletionNotice> {
    let Ok(LibraryMutationUpdate::Completed { delivery, .. }) = result else {
        return None;
    };
    save_completion_notice(delivery.as_deref(), true, None)
}

impl ResourceRoute {
    /// The inspector's local-draft state and the failure it shows, if any.
    pub(crate) fn resource_edit_draft_status(&self) -> (DraftPersistence, Option<SharedString>) {
        let drafts = &self.workflow.edit.drafts;
        (
            drafts.persistence(),
            drafts
                .failure()
                .map(|failure| crate::presenters::draft_failure_message(failure).into()),
        )
    }
}

impl ResourceDraftHost for ResourceRoute {
    type Edit = ResourceEditIdentity;
    type Recovery = ResourceEditRecoveryRequest;

    fn edit_drafts(&mut self, edit: &ResourceEditIdentity) -> Option<&mut DraftTracker> {
        self.resource_edit_accepts(&edit.resource_id, edit.session_id, edit.edit_generation)
            .then_some(&mut self.workflow.edit.drafts)
    }

    fn recovery_drafts(
        &mut self,
        recovery: &ResourceEditRecoveryRequest,
    ) -> Option<&mut DraftTracker> {
        self.workflow
            .edit
            .session
            .as_ref()
            .is_some_and(|session| session.accepts_recovery(recovery))
            .then_some(&mut self.workflow.edit.drafts)
    }

    fn recovered_draft_is_compatible(
        recovery: &ResourceEditRecoveryRequest,
        draft: &ResourceDraft,
    ) -> bool {
        recovery.is_compatible(draft)
    }

    fn restore_recovered_draft(
        &mut self,
        recovery: &ResourceEditRecoveryRequest,
        draft: &ResourceDraft,
        _compatible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(snapshot) = self
            .workflow
            .edit
            .session
            .as_mut()
            .and_then(|session| session.restore_recovery(recovery, draft))
        else {
            return;
        };
        self.workflow.edit.draft_id = Some(draft.draft_id().clone());
        self.workflow.edit.drafts.set(DraftPersistence::Clean);
        cx.notify();
        self.update_resource_inspector(cx, |inspector, cx| {
            inspector.replace_edit_snapshot(&snapshot, window, cx);
        });
        self.resource_edit_state_changed(true, cx);
    }

    fn discard_recovered_draft(
        &mut self,
        recovery: &ResourceEditRecoveryRequest,
        draft: &ResourceDraft,
        handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        let resource_id = recovery.resource_id().clone();
        let edit = self.resource_edit_identity(&resource_id);
        clear_host_draft(
            self,
            edit,
            resource_id,
            draft.draft_id().clone(),
            handle,
            cx,
        );
    }
}

#[cfg(test)]
mod draft_recovery_tests {
    use super::*;
    use desktop_app::resource_edit_session::ResourceEditSnapshot;
    use domain::identifiers::{BundleDigest, DraftGeneration};

    #[test]
    fn recovery_preserves_legacy_policy_and_honors_explicit_policy_reset()
    -> Result<(), Box<dyn std::error::Error>> {
        let draft = ResourceDraft::try_new(
            DraftId::try_new("draft:policy")?,
            ResourceId::try_new("resource:policy")?,
            None,
            BundleDigest::try_new("policy-digest")?,
            domain::resource::ResourceKind::Skill,
            "Recovered name".into(),
            "Recovered description".into(),
            vec!["tag".into()],
            "Recovered content".into(),
            DraftGeneration::try_new(1)?,
            "1".into(),
        )?;
        let policy = domain::resource::InvocationPolicy {
            allow_model_invocation: true,
            user: domain::resource::InvocationSetting::Deny,
        };
        assert_eq!(
            ResourceEditSnapshot::from_draft(&draft, policy).invocation_policy(),
            policy
        );
        let explicit = draft
            .clone()
            .with_invocation_policy(domain::resource::InvocationPolicy::default());
        assert_eq!(
            ResourceEditSnapshot::from_draft(&explicit, policy).invocation_policy(),
            domain::resource::InvocationPolicy::default()
        );
        let restored = ResourceEditSnapshot::from_draft(
            &draft.with_invocation_policy(policy),
            domain::resource::InvocationPolicy::default(),
        );
        assert_eq!(restored.invocation_policy(), policy);
        assert_eq!(restored.name(), "Recovered name");
        assert_eq!(restored.description(), "Recovered description");
        assert_eq!(restored.tags(), ["tag"]);
        assert_eq!(restored.content(), "Recovered content");
        Ok(())
    }

    // Drift pins: the inspector and the editor sheet share one draft workflow, so the busy and
    // unreadable-draft cases below each have a sheet twin in `resource_editor/state/tests.rs`.
    // The hosts enter that workflow through their own persist and status methods, which
    // `ResourceDraftHost` does not cover, so the twins cannot share one parametrised test.

    const LIBRARY_BUSY_DRAFT: &str = "Your Library is busy. The draft was not saved.";

    /// Selects `resource:one` so the inspector opens a clean edit session for it.
    fn open_inspector_edit(
        view: &mut ResourceRoute,
        window: &mut Window,
        cx: &mut Context<ResourceRoute>,
    ) {
        view.select(Some(desktop_app::test_id("resource:one")), cx);
        view.replace_detail(
            desktop_app::resource_test_support::test_resource_detail(
                "resource:one",
                "revision:one",
                "# Base",
            ),
            window,
            cx,
        );
        assert!(
            view.workflow.edit.session.is_some(),
            "the detail opens an edit session"
        );
    }

    #[gpui::test]
    fn busy_library_reports_the_unsaved_inspector_draft(cx: &mut gpui::TestAppContext) {
        let (shell, cx) = crate::test_harness::shell_window(cx);
        let view = shell.read_with(cx, |shell, _| shell.resource_route.clone());
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                open_inspector_edit(view, window, cx);
                let session = view
                    .workflow
                    .edit
                    .session
                    .as_mut()
                    .unwrap_or_else(|| panic!("edit session"));
                session.edit_content_str("# Local");
                let identity = (
                    session.resource_id().clone(),
                    session.session_id(),
                    session.edit_generation(),
                );
                view.persist_resource_edit_draft(identity.0, identity.1, identity.2, cx);
                assert_eq!(
                    view.resource_edit_draft_status(),
                    (DraftPersistence::Error, Some(LIBRARY_BUSY_DRAFT.into())),
                    "a busy Library must say the draft was not saved, as the editor sheet does"
                );
            });
        });
    }

    /// Remove one, on a body that opens with its title twice, is an ordinary edit: the
    /// inspector shows the body without the repeat and the edit is committed as a version.
    #[gpui::test]
    fn removing_a_duplicated_title_saves_an_edit(cx: &mut gpui::TestAppContext) {
        let (shell, cx) = crate::test_harness::shell_window(cx);
        let view = shell.read_with(cx, |shell, _| shell.resource_route.clone());
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.select(Some(desktop_app::test_id("resource:one")), cx);
                view.replace_detail(
                    desktop_app::resource_test_support::test_resource_detail(
                        "resource:one",
                        "revision:one",
                        "# Base\n\n# Base\n\nDo it.\n",
                    ),
                    window,
                    cx,
                );
                view.remove_duplicate_title(window, cx);
                let session = view
                    .workflow
                    .edit
                    .session
                    .as_ref()
                    .unwrap_or_else(|| panic!("edit session"));
                assert_eq!(session.current_snapshot().content(), "# Base\n\nDo it.\n");
                let content = view
                    .inspector_view
                    .as_ref()
                    .map(|inspector| inspector.read(cx).content().read(cx).value());
                assert_eq!(content.as_deref(), Some("# Base\n\nDo it.\n"));
                assert!(
                    matches!(
                        view.workflow.edit.status(),
                        Some(InlineEditStatus::Saving | InlineEditStatus::Error)
                    ),
                    "the edit is submitted as a version, not left as a draft: {:?}",
                    view.workflow.edit.status()
                );
            });
        });
    }

    #[gpui::test]
    fn unreadable_recovery_draft_is_reported_by_the_inspector(cx: &mut gpui::TestAppContext) {
        let (shell, cx) = crate::test_harness::shell_window(cx);
        let view = shell.read_with(cx, |shell, _| shell.resource_route.clone());
        let (responder, response) = engine::responder::channel();
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                open_inspector_edit(view, window, cx);
                let request = view
                    .workflow
                    .edit
                    .session
                    .as_ref()
                    .and_then(ResourceEditSession::recovery_request)
                    .unwrap_or_else(|| panic!("a clean session offers recovery"));
                recover_host_draft::<ResourceRoute>(request, response, None, window, cx);
            });
        });
        let error = engine::errors::RequestError::Busy {
            reason: "queue full".into(),
        };
        let _ = responder.respond(Err(error.clone()));
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(
                view.resource_edit_draft_status(),
                (
                    DraftPersistence::Error,
                    Some(crate::presenters::request_error_message(&error).into())
                ),
                "a draft that could not be read must not be dropped silently"
            );
        });
    }

    fn inspector_save_request() -> (
        ResourceEditSession,
        desktop_app::resource_edit_session::SaveRequest,
    ) {
        let mut session = ResourceEditSession::new(
            desktop_app::test_id("resource:one"),
            desktop_app::test_id("revision:one"),
            ResourceEditSnapshot::new("Resource", "", Vec::new(), "# Base"),
        );
        session.edit_content_str("# Local");
        let request = session
            .begin_save()
            .unwrap_or_else(|| panic!("a dirty session saves"));
        (session, request)
    }

    /// The inspector maps a save's result through the sheet's rules (`save_failure_is_conflict`,
    /// `save_completion_notice`, tested in `resource_editor::drafts`); these pins check the
    /// inspector's own wiring: which result reaches which rule, and what the session becomes.
    #[test]
    fn inspector_saves_follow_the_shared_conflict_and_notice_rules() {
        let (mut session, request) = inspector_save_request();
        let _ = session.complete_save(
            request,
            inspector_save_outcome(
                &Ok(LibraryMutationUpdate::Error(
                    LibraryMutationError::conflict("The Resource changed since it was opened."),
                )),
                Some(ResourceKind::Skill),
                "Review",
            ),
        );
        assert_eq!(session.status(), ResourceEditStatus::Conflict);

        let (mut session, request) = inspector_save_request();
        let _ = session.complete_save(
            request,
            inspector_save_outcome(
                &Err(LibraryMutationError::rejected(
                    "The Resource changed since it was opened.",
                )),
                Some(ResourceKind::Skill),
                "Review",
            ),
        );
        assert_eq!(session.status(), ResourceEditStatus::Error);

        let partial = runtime::outcomes::CreatedResourceDelivery::Attempted(
            runtime::outcomes::DeliveryOutcome {
                delivered: Vec::new(),
                failed: vec![domain::harness::HarnessId::Codex],
                collisions: Vec::new(),
            },
        );
        let committed = Ok(LibraryMutationUpdate::Completed {
            read_model: std::sync::Arc::new(engine::read_models::LibraryStatusReadModel::empty(
                engine::ids::LibraryId::from_u128(1),
            )),
            outcome: MutationOutcome::ResourceCommitted {
                resource_id: desktop_app::test_id("resource:one"),
                head_revision_id: Box::new(desktop_app::test_id("revision:two")),
                previous_revision_id: None,
                bundle_digest: Box::new(desktop_app::test_id("digest-two")),
                authored_digest: Box::new(desktop_app::test_id(format!(
                    "sha256:{}",
                    "b".repeat(64)
                ))),
                updated_at: Box::new("2026-09-10T00:00:00.000Z".into()),
            },
            delivery: Some(Box::new(partial)),
        });
        assert!(matches!(
            inspector_save_notice(&committed),
            Some(SaveCompletionNotice::Warning(_))
        ));
        assert_eq!(
            inspector_save_notice(&Err(LibraryMutationError::rejected("refused"))),
            None,
            "a refused save raises no completion notice"
        );
    }
}
