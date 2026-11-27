//! The local-draft and save-result workflow both Resource editors drive: the editor sheet
//! ([`ResourceEditorState`]) and the inline inspector edit on the Resources route. Each editor
//! implements [`ResourceDraftHost`] to say which draft state a completion still belongs to and
//! how a recovered draft is applied; persisting, clearing, recovering, and classifying save
//! results is written once here. Each editor sends its draft requests straight to the window's
//! Library session. The GPUI-free state lives in [`desktop_app::resource_edit_session::drafts`].

use super::state::{EditorDraft, ResourceEditorState};
use crate::presenters::{created_resource_delivery_warning, request_error_message};
use desktop_app::resource_edit_session::authoring::{
    AuthoringEditIdentity, AuthoringRecoveryRequest, AuthoringSaveOutcome,
};
use desktop_app::resource_edit_session::drafts::{
    DraftFailure, DraftOperation, DraftPersistence, DraftTracker, build_resource_draft,
};
use desktop_app::supervisor::LibraryRequestHandle;
use domain::{
    draft::ResourceDraft,
    identifiers::{DraftId, ResourceId},
};
use engine::responder::Response;
use gpui::{App, Context, Focusable as _, PromptButton, PromptLevel, Window};
use runtime::outcomes::{
    CreatedResourceDelivery, LibraryMutationError, LibraryMutationFailureKind,
};
use std::future::Future;
use std::time::Duration;

pub(crate) const EDITOR_DRAFT_DEBOUNCE_DELAY: Duration = Duration::from_millis(500);

/// Asks whether to load a recovered draft into the editor. Resolves to
/// `Some(true)` to restore it, `Some(false)` to keep the current version and discard it, and
/// `None` when the prompt was dismissed.
pub(crate) fn prompt_draft_recovery(
    compatible: bool,
    window: &mut Window,
    cx: &mut App,
) -> impl Future<Output = Option<bool>> + use<> {
    let (title, detail, restore_label) = if compatible {
        (
            "Restore unsaved changes?",
            "Kitling found a local draft for this version of the Resource.",
            "Restore draft",
        )
    } else {
        (
            "Review an older draft?",
            "This local draft was saved for an earlier version. Review it before deciding whether to save.",
            "Review draft",
        )
    };
    let prompt = window.prompt(
        PromptLevel::Info,
        title,
        Some(detail),
        &[
            PromptButton::cancel("Keep current"),
            PromptButton::ok(restore_label),
        ],
        cx,
    );
    async move {
        match prompt.await {
            Ok(1) => Some(true),
            Ok(0) => Some(false),
            _ => None,
        }
    }
}

/// Clears one local draft and, once it is gone, wakes proposal watchers because the draft may
/// have been an agent proposal under review. `None` means the Library could not take the request.
pub(crate) fn clear_resource_draft(
    handle: Option<LibraryRequestHandle>,
    resource_id: ResourceId,
    draft_id: DraftId,
) -> Option<impl Future<Output = Result<(), String>> + use<>> {
    let handle = handle?;
    let receiver = handle.clear_resource_draft(resource_id, draft_id)?;
    Some(async move {
        let result = receiver
            .recv()
            .await
            .map_err(|error| request_error_message(&error));
        if result.is_ok() {
            handle.proposals_changed();
        }
        result
    })
}

/// An editor entity that owns one local recovery draft. The inspector (on the Resources route) and the
/// editor sheet implement it, so the draft workflow below is written once for both.
pub(crate) trait ResourceDraftHost: Sized + 'static {
    /// Identifies one local edit; draft work started for an older edit is ignored.
    type Edit: Clone + 'static;
    /// Identifies one offer to recover a stored draft.
    type Recovery: Clone + 'static;

    /// The draft state `edit` settles, or `None` once a newer edit or session replaced it.
    fn edit_drafts(&mut self, edit: &Self::Edit) -> Option<&mut DraftTracker>;
    /// The draft state `recovery` settles, or `None` once the offer no longer applies.
    fn recovery_drafts(&mut self, recovery: &Self::Recovery) -> Option<&mut DraftTracker>;
    /// Whether `draft` was written for the Resource head `recovery` was offered for.
    fn recovered_draft_is_compatible(recovery: &Self::Recovery, draft: &ResourceDraft) -> bool;
    /// Loads a recovered draft the person chose to restore.
    fn restore_recovered_draft(
        &mut self,
        recovery: &Self::Recovery,
        draft: &ResourceDraft,
        compatible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    /// Discards a recovered draft the person chose not to restore.
    fn discard_recovered_draft(
        &mut self,
        recovery: &Self::Recovery,
        draft: &ResourceDraft,
        handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    );
}

/// Stores `draft` as the recovery draft for `edit`. A draft that could not be built or a Library
/// that cannot take the write is reported on the editor, never dropped.
pub(crate) fn persist_host_draft<T: ResourceDraftHost>(
    host: &mut T,
    edit: T::Edit,
    draft: Result<ResourceDraft, domain::errors::ValidationError>,
    handle: Option<LibraryRequestHandle>,
    cx: &mut Context<T>,
) {
    let Some(drafts) = host.edit_drafts(&edit) else {
        return;
    };
    let draft = match draft {
        Ok(draft) => draft,
        Err(error) => {
            drafts.fail(DraftFailure::Message(error.to_string()));
            cx.notify();
            return;
        }
    };
    let generation = draft.generation().value();
    let Some(receiver) = handle.and_then(|handle| handle.persist_resource_draft(draft)) else {
        drafts.fail(DraftFailure::LibraryBusy(DraftOperation::Save));
        cx.notify();
        return;
    };
    drafts.set(DraftPersistence::Saving);
    cx.notify();
    cx.spawn(async move |host, cx| {
        let result = receiver
            .recv()
            .await
            .map_err(|error| request_error_message(&error));
        let _ = host.update(cx, |host, cx| {
            if let Some(drafts) = host.edit_drafts(&edit) {
                drafts.complete_write(result, generation);
                cx.notify();
            }
        });
    })
    .detach();
}

/// Removes the recovery draft `draft_id`. `edit` names the edit whose draft state the outcome
/// settles; `None` clears a draft no open editor shows anymore.
pub(crate) fn clear_host_draft<T: ResourceDraftHost>(
    host: &mut T,
    edit: Option<T::Edit>,
    resource_id: ResourceId,
    draft_id: DraftId,
    handle: Option<LibraryRequestHandle>,
    cx: &mut Context<T>,
) {
    let Some(cleared) = clear_resource_draft(handle, resource_id.clone(), draft_id) else {
        if let Some(drafts) = edit.as_ref().and_then(|edit| host.edit_drafts(edit)) {
            drafts.fail(DraftFailure::LibraryBusy(DraftOperation::Clear));
            cx.notify();
        }
        return;
    };
    cx.spawn(async move |host, cx| {
        let result = cleared.await;
        if let Err(error) = &result {
            tracing::warn!(%resource_id, %error, "Resource draft cleanup failed");
        }
        let _ = host.update(cx, |host, cx| {
            if let Some(drafts) = edit.as_ref().and_then(|edit| host.edit_drafts(edit)) {
                drafts.complete_cleanup(result);
                cx.notify();
            }
        });
    })
    .detach();
}

/// Offers the stored draft `response` resolves to: a read failure is reported on the editor, a
/// draft is classified as compatible or older, and the person restores or discards it.
pub(crate) fn recover_host_draft<T: ResourceDraftHost>(
    recovery: T::Recovery,
    response: Response<Option<ResourceDraft>>,
    handle: Option<LibraryRequestHandle>,
    window: &Window,
    cx: &Context<T>,
) {
    cx.spawn_in(window, async move |host, cx| {
        let draft = match response.recv().await {
            Ok(Some(draft)) => draft,
            Ok(None) => return,
            Err(error) => {
                let message = request_error_message(&error);
                let _ = host.update(cx, |host, cx| {
                    if let Some(drafts) = host.recovery_drafts(&recovery) {
                        drafts.fail(DraftFailure::Message(message));
                        cx.notify();
                    }
                });
                return;
            }
        };
        if !host
            .update(cx, |host, _| host.recovery_drafts(&recovery).is_some())
            .unwrap_or(false)
        {
            return;
        }
        let compatible = T::recovered_draft_is_compatible(&recovery, &draft);
        let Ok(restore) = cx.update(|window, cx| prompt_draft_recovery(compatible, window, cx))
        else {
            return;
        };
        match restore.await {
            Some(true) => {
                let _ = host.update_in(cx, |host, window, cx| {
                    host.restore_recovered_draft(&recovery, &draft, compatible, window, cx);
                });
            }
            Some(false) => {
                let _ = host.update(cx, |host, cx| {
                    if host.recovery_drafts(&recovery).is_some() {
                        host.discard_recovered_draft(&recovery, &draft, handle, cx);
                    }
                });
            }
            None => {}
        }
    })
    .detach();
}

impl ResourceDraftHost for ResourceEditorState {
    type Edit = AuthoringEditIdentity;
    type Recovery = AuthoringRecoveryRequest;

    fn edit_drafts(&mut self, edit: &AuthoringEditIdentity) -> Option<&mut DraftTracker> {
        self.accepts_completion(edit.session_generation, edit.draft_generation)
            .then_some(&mut self.drafts)
    }

    fn recovery_drafts(
        &mut self,
        recovery: &AuthoringRecoveryRequest,
    ) -> Option<&mut DraftTracker> {
        self.accepts_recovery(recovery).then_some(&mut self.drafts)
    }

    fn recovered_draft_is_compatible(
        recovery: &AuthoringRecoveryRequest,
        draft: &ResourceDraft,
    ) -> bool {
        recovery.is_compatible(draft)
    }

    fn restore_recovered_draft(
        &mut self,
        recovery: &AuthoringRecoveryRequest,
        draft: &ResourceDraft,
        compatible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.begin_recovery_application(recovery) {
            return;
        }
        let recovered = EditorDraft {
            kind: draft.kind(),
            name: draft.name().to_owned(),
            description: draft.description().to_owned(),
            tags: draft.tags().join(", "),
            content: draft.content().to_owned(),
        };
        self.set_values(&recovered, window, cx);
        self.apply_recovered_draft(
            recovery,
            &recovered,
            draft.draft_id().clone(),
            draft.generation().value(),
            compatible,
        );
        self.content.read(cx).focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn discard_recovered_draft(
        &mut self,
        recovery: &AuthoringRecoveryRequest,
        draft: &ResourceDraft,
        handle: Option<LibraryRequestHandle>,
        cx: &mut Context<Self>,
    ) {
        let edit = AuthoringEditIdentity {
            session_generation: recovery.session_generation,
            draft_generation: recovery.draft_generation,
        };
        clear_host_draft(
            self,
            Some(edit),
            recovery.resource_id.clone(),
            draft.draft_id().clone(),
            handle,
            cx,
        );
    }
}

impl ResourceEditorState {
    pub(crate) fn request_draft_restore(
        &self,
        resource_id: &ResourceId,
        handle: Option<LibraryRequestHandle>,
        window: &Window,
        cx: &Context<Self>,
    ) {
        let Some(recovery) = self.recovery_request(resource_id) else {
            return;
        };
        let Some(response) = handle
            .as_ref()
            .and_then(|handle| handle.request_resource_draft(resource_id.clone()))
        else {
            return;
        };
        recover_host_draft(recovery, response, handle, window, cx);
    }

    /// Writes the latest edit as the recovery draft when `edit` is still that edit.
    pub(crate) fn persist_draft(&mut self, edit: AuthoringEditIdentity, cx: &mut Context<Self>) {
        self.draft_write.cancel();
        let Some(identity) =
            self.draft_write_identity(edit.session_generation, edit.draft_generation)
        else {
            return;
        };
        let Some((kind, snapshot)) = self.authoring.current() else {
            return;
        };
        let draft = build_resource_draft(
            identity.draft_id,
            identity.resource_id,
            identity.base_revision_id,
            identity.base_bundle_digest,
            kind,
            snapshot,
            edit.draft_generation,
        );
        let handle = self.library.read(cx).request_handle();
        persist_host_draft(self, edit, draft, handle, cx);
    }

    /// Waits for typing to pause, then writes the latest edit as the recovery draft.
    pub(crate) fn schedule_draft_write(&mut self, edit: AuthoringEditIdentity, cx: &Context<Self>) {
        self.draft_write
            .schedule(EDITOR_DRAFT_DEBOUNCE_DELAY, cx, move |state, cx| {
                state.persist_draft(edit, cx);
            });
    }
}

/// The single notification shown after a committed save.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SaveCompletionNotice {
    Warning(String),
    Success(&'static str),
}

/// A delivery warning always wins; otherwise a successful save is confirmed unless draft cleanup
/// already surfaced an error. `created_with_active_harnesses` is `Some` only for a create.
pub(crate) fn save_completion_notice(
    delivery: Option<&CreatedResourceDelivery>,
    draft_cleanup_succeeded: bool,
    created_with_active_harnesses: Option<bool>,
) -> Option<SaveCompletionNotice> {
    if let Some(warning) = delivery.and_then(created_resource_delivery_warning) {
        return Some(SaveCompletionNotice::Warning(warning));
    }
    draft_cleanup_succeeded.then(|| {
        SaveCompletionNotice::Success(match delivery {
            Some(CreatedResourceDelivery::ProvidedByPlugin) => {
                crate::presenters::CREATED_PROVIDED_BY_PLUGIN
            }
            Some(CreatedResourceDelivery::AwaitingPluginCheck) => {
                crate::presenters::CREATED_AWAITING_PLUGIN_CHECK
            }
            _ => created_with_active_harnesses.map_or("Saved", created_resource_notification),
        })
    })
}

const fn created_resource_notification(has_active_harnesses: bool) -> &'static str {
    if has_active_harnesses {
        "Created and available in your AI harnesses"
    } else {
        "Created in Library. Enable an AI harness to make it available there."
    }
}

/// A typed stale-revision rejection opens conflict review in either editor; any other failure,
/// whatever its copy says, is retryable.
pub(crate) fn save_failure_is_conflict(error: &LibraryMutationError) -> bool {
    error.kind() == LibraryMutationFailureKind::Conflict
}

/// The editor sheet's outcome for a save the Library refused.
pub(crate) fn save_failure_outcome(
    error: &LibraryMutationError,
    message: String,
) -> AuthoringSaveOutcome {
    if save_failure_is_conflict(error) {
        AuthoringSaveOutcome::Conflict { message }
    } else {
        AuthoringSaveOutcome::Failed { message }
    }
}

#[cfg(test)]
mod save_failure_tests {
    use super::{
        AuthoringSaveOutcome, CreatedResourceDelivery, LibraryMutationError, SaveCompletionNotice,
        save_completion_notice, save_failure_outcome,
    };
    use domain::harness::HarnessId;
    use runtime::outcomes::DeliveryOutcome;

    #[test]
    fn partial_delivery_failure_surfaces_as_a_warning_notification() {
        let partial = CreatedResourceDelivery::Attempted(DeliveryOutcome {
            delivered: Vec::new(),
            failed: vec![HarnessId::Codex],
            collisions: Vec::new(),
        });
        let Some(SaveCompletionNotice::Warning(copy)) =
            save_completion_notice(Some(&partial), true, Some(true))
        else {
            panic!("a partial delivery must warn");
        };
        assert!(copy.contains("Codex"), "{copy}");
    }

    #[test]
    fn complete_delivery_confirms_the_create() {
        let complete = CreatedResourceDelivery::Attempted(DeliveryOutcome::default());
        assert_eq!(
            save_completion_notice(Some(&complete), true, Some(true)),
            Some(SaveCompletionNotice::Success(
                "Created and available in your AI harnesses"
            ))
        );
        assert_eq!(
            save_completion_notice(None, true, None),
            Some(SaveCompletionNotice::Success("Saved"))
        );
        assert_eq!(save_completion_notice(None, false, None), None);
    }

    /// Every active Harness loads the new Resource from a plugin: the create confirms, saying
    /// so in plain words, rather than warning.
    #[test]
    fn a_create_every_harness_loads_from_a_plugin_confirms_in_plain_words() {
        assert_eq!(
            save_completion_notice(
                Some(&CreatedResourceDelivery::ProvidedByPlugin),
                true,
                Some(true)
            ),
            Some(SaveCompletionNotice::Success(
                "Created. Your AI harnesses load it from a plugin."
            ))
        );
    }

    /// A create that waits for Kitling's first check of harness plugins says when it arrives,
    /// not that something could not be read back.
    #[test]
    fn a_create_waiting_for_the_plugin_check_says_it_arrives_after_it() {
        assert_eq!(
            save_completion_notice(
                Some(&CreatedResourceDelivery::AwaitingPluginCheck),
                true,
                Some(true)
            ),
            Some(SaveCompletionNotice::Success(
                "Created. It reaches your AI harnesses once Kitling has checked their plugins."
            ))
        );
    }

    #[test]
    fn only_a_typed_conflict_opens_conflict_review() {
        assert!(matches!(
            save_failure_outcome(
                &LibraryMutationError::conflict("The Resource changed since it was opened."),
                "stale".into()
            ),
            AuthoringSaveOutcome::Conflict { .. }
        ));
        // Copy that merely mentions a change is not a conflict; the failure kind decides.
        assert!(matches!(
            save_failure_outcome(
                &LibraryMutationError::rejected("The Resource changed since it was opened."),
                "rejected".into()
            ),
            AuthoringSaveOutcome::Failed { .. }
        ));
    }
}
