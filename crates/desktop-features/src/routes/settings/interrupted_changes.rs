//! Settings › General, "Interrupted changes": the changes Kitling stopped partway through and
//! could not close itself, each with what the Library found and the ways to end it.
//!
//! Each change is inspected once when it is first listed. The Library checks the evidence again
//! when a change is ended, so a choice that no longer fits is refused and the change is
//! inspected again.

use super::settings_view::settings_error;
use crate::features::settings_layout::{SettingsGroup, settings_panel};
use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::{
    LibrarySessionController, LibrarySessionEvent,
};
use crate::shell::desktop_shell::MutationState;
use desktop_ui::primitives::button::{ButtonRole, ClaimActivationKeys as _, button as app_button};
use desktop_ui::primitives::setting_row::SettingRow;
use engine::mutations::LibraryMutation;
use engine::read_models::LibraryStatusReadModel;
use engine::recovery::{
    RecoveryInspection, RecoveryJournalPlan, RecoveryRecommendation, RecoveryResolution,
};
use gpui::{
    Context, Entity, IntoElement, Render, SharedString, Subscription, Task, Window, div, prelude::*,
};
use gpui_component::{Disableable as _, h_flex, separator::Separator, v_flex};
use runtime::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use std::collections::BTreeMap;
use std::sync::Arc;

const TITLE: &str = "Interrupted changes";
const DESCRIPTION: &str = "Kitling stopped partway through these changes. Say how each one ends.";
const DISMISS: &str = "Dismiss";

/// One way to end an interrupted change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Ending {
    label: &'static str,
    resolution: RecoveryResolution,
}

const DISMISSED: Ending = Ending {
    label: DISMISS,
    resolution: RecoveryResolution::Failed,
};

/// What an interrupted change was, from its ledger `kind`.
fn change_title(kind: &str, resource_name: Option<&str>) -> String {
    let name = resource_name.map(domain::trust::visible_text);
    let named = |fallback: &str| name.clone().unwrap_or_else(|| fallback.to_owned());
    match kind {
        "install" | "install-linked-group" => {
            format!("Adding {} to an AI harness", named("a copy"))
        }
        "remove-availability" => format!("Removing {} from an AI harness", named("a copy")),
        "delete-resource" => format!("Deleting {}", named("a Library item")),
        "remove-project" => "Removing a Project".to_owned(),
        "turn-off" => "Moving turned-off copies to the Trash".to_owned(),
        "include-target" => format!("Removing a link to {}", named("a copy")),
        _ => "A change to your Library".to_owned(),
    }
}

/// What the inspection found, in plain words, and the ways to end the change. `None` is a change
/// whose evidence could not be read, which can only be dismissed.
fn findings(inspection: Option<&RecoveryInspection>) -> (&'static str, Vec<Ending>) {
    let Some(inspection) = inspection else {
        return (
            "Check the copies in your AI harnesses, then dismiss this.",
            vec![DISMISSED],
        );
    };
    let ending = |label, resolution| Ending { label, resolution };
    // The Library refuses to dismiss a change that is in place.
    if inspection.recommendation == RecoveryRecommendation::Complete {
        return (
            "The change is in place.",
            vec![ending("Mark as done", RecoveryResolution::Complete)],
        );
    }
    match inspection.journal {
        RecoveryJournalPlan::FinalizeCommitted => (
            "The new copy is in place, but your Library has not recorded it.",
            vec![
                ending("Finish", RecoveryResolution::FinalizeCommitted),
                DISMISSED,
            ],
        ),
        RecoveryJournalPlan::RestorePrevious => (
            "The copy that was there before is still saved.",
            vec![
                ending("Restore copy", RecoveryResolution::RestorePrevious),
                DISMISSED,
            ],
        ),
        RecoveryJournalPlan::CleanupStaged => (
            "The copy in the harness did not change. Some temporary files are left.",
            vec![
                ending("Clean up", RecoveryResolution::CleanupStaged),
                DISMISSED,
            ],
        ),
        RecoveryJournalPlan::NotApplicable
        | RecoveryJournalPlan::None
        | RecoveryJournalPlan::Review => findings(None),
    }
}

enum Review {
    Reading { _task: Task<()> },
    Read(Option<RecoveryInspection>),
}

pub(crate) struct InterruptedChangesView {
    library: Entity<LibrarySessionController>,
    library_route: Entity<LibraryRoute>,
    mutation_state: Entity<MutationState>,
    reviews: BTreeMap<String, Review>,
    ending: Option<String>,
    error: Option<SharedString>,
    _subscriptions: [Subscription; 3],
}

impl InterruptedChangesView {
    pub(crate) fn new(library: Entity<LibrarySessionController>, cx: &mut Context<Self>) -> Self {
        let (library_route, mutation_state) = {
            let library = library.read(cx);
            (
                library.library_route().clone(),
                library.mutation_state().clone(),
            )
        };
        let status = library_route.read(cx).status().clone();
        let subscriptions = [
            cx.observe(&status, |this, _, cx| this.inspect_listed(cx)),
            cx.observe(&mutation_state, |this, _, cx| {
                if !this.reviews.is_empty() {
                    cx.notify();
                }
            }),
            cx.subscribe(&library, |this, _, event, cx| match event {
                LibrarySessionEvent::Attached(_) => this.inspect_listed(cx),
                LibrarySessionEvent::Detached => {
                    this.reviews.clear();
                    this.ending = None;
                    this.error = None;
                    cx.notify();
                }
                LibrarySessionEvent::StatusUpdated
                | LibrarySessionEvent::Query(_)
                | LibrarySessionEvent::ResourcePageAccepted
                | LibrarySessionEvent::ProjectAdded(_) => {}
            }),
        ];
        let mut view = Self {
            library,
            library_route,
            mutation_state,
            reviews: BTreeMap::new(),
            ending: None,
            error: None,
            _subscriptions: subscriptions,
        };
        view.inspect_listed(cx);
        view
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.reviews.is_empty()
    }

    fn status(&self, cx: &Context<Self>) -> Option<Arc<LibraryStatusReadModel>> {
        self.library_route
            .read(cx)
            .model()
            .library_status_read_model
            .clone()
    }

    /// Follows the changes the Library lists: forgets one that ended and inspects a new one.
    fn inspect_listed(&mut self, cx: &mut Context<Self>) {
        let status = self.status(cx);
        let listed = status
            .as_deref()
            .map_or(&[][..], |status| &status.recovery_operations);
        if listed.is_empty() && self.reviews.is_empty() {
            return;
        }
        self.reviews.retain(|operation_id, _| {
            listed
                .iter()
                .any(|operation| operation.operation_id == *operation_id)
        });
        if let Some(handle) = self.library.read(cx).request_handle(cx) {
            for operation in listed {
                let operation_id = &operation.operation_id;
                if self.reviews.contains_key(operation_id) {
                    continue;
                }
                let read = handle.inspect_recovery(operation_id.clone(), cx);
                let inspected = operation_id.clone();
                let task = cx.spawn(async move |this, cx| {
                    let inspection = read
                        .await
                        .inspect_err(|error| {
                            tracing::warn!(%error, "could not inspect an interrupted change");
                        })
                        .ok();
                    let _ = this.update(cx, |this, cx| {
                        this.reviews.insert(inspected, Review::Read(inspection));
                        cx.notify();
                    });
                });
                self.reviews
                    .insert(operation_id.clone(), Review::Reading { _task: task });
            }
        }
        cx.notify();
    }

    fn end(&mut self, operation_id: String, ending: Ending, cx: &mut Context<Self>) {
        if self.mutation_state.read(cx).is_busy() {
            return;
        }
        self.error = None;
        let submitted = self.library.read(cx).session().read(cx).submit_mutation(
            LibraryMutation::ResolveRecovery {
                operation_id: operation_id.clone(),
                resolution: ending.resolution,
                reason: format!("{} in Settings", ending.label),
            },
        );
        let Ok(operation) = submitted else {
            self.error = Some("Your Library is busy. Try again in a moment.".into());
            cx.notify();
            return;
        };
        let (admission, receiver) = operation.into_parts();
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        let mutation_state = self.mutation_state.downgrade();
        self.ending = Some(operation_id.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = receiver
                .recv()
                .await
                .map_err(|_| LibraryMutationError::rejected("This action was cancelled"));
            let _ = mutation_state.update(cx, |state, cx| state.finish(ticket, cx));
            let _ = this.update(cx, |this, cx| {
                if !this
                    .library
                    .read(cx)
                    .session()
                    .read(cx)
                    .same_library(admission)
                {
                    return;
                }
                this.ending = None;
                match result {
                    Ok(LibraryMutationUpdate::Completed { read_model, .. }) => {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.accept_status(read_model);
                        });
                    }
                    Ok(LibraryMutationUpdate::Error(error)) | Err(error) => {
                        this.error = Some(user_operation_error("end this change", &error).into());
                        // What the Library found may have changed since it was inspected.
                        this.reviews.remove(&operation_id);
                    }
                }
                this.inspect_listed(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn row(
        &self,
        index: usize,
        operation: &engine::recovery::RecoveryOperationSummary,
        cx: &Context<Self>,
    ) -> SettingRow {
        let id = |part: &str| SharedString::from(format!("interrupted-change-{part}{index}"));
        let review = self.reviews.get(&operation.operation_id);
        let inspection = match review {
            Some(Review::Read(inspection)) => inspection.as_ref(),
            Some(Review::Reading { .. }) | None => {
                return SettingRow::new(id(""), change_title(&operation.kind, None))
                    .described("Checking what was changed");
            }
        };
        let title = change_title(
            &operation.kind,
            inspection.and_then(|inspection| inspection.resource_name.as_deref()),
        );
        let (found, endings) = findings(inspection);
        let busy = self.mutation_state.read(cx).is_busy();
        let ending_this = self.ending.as_ref() == Some(&operation.operation_id);
        let buttons = endings.into_iter().map(|ending| {
            let operation_id = operation.operation_id.clone();
            let part = if ending == DISMISSED {
                "dismiss-"
            } else {
                "end-"
            };
            app_button(id(part), ButtonRole::Neutral)
                .label(ending.label)
                .accessibility_label(format!("{}: {title}", ending.label))
                .claim_activation_keys()
                .disabled(busy || ending_this)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.end(operation_id.clone(), ending, cx);
                }))
        });
        SettingRow::new(id(""), title.clone())
            .described(found)
            .field(h_flex().gap_2().children(buttons))
    }

    fn rows(&self, status: &LibraryStatusReadModel, cx: &Context<Self>) -> SettingsGroup {
        let rows = status
            .recovery_operations
            .iter()
            .enumerate()
            .map(|(index, operation)| {
                v_flex()
                    .gap_2()
                    .when(index > 0, |this| this.child(Separator::horizontal()))
                    .child(self.row(index, operation, cx))
            });
        settings_panel(TITLE)
            .description(DESCRIPTION)
            .children(rows)
            .children(
                self.error
                    .clone()
                    .map(|error| settings_error("interrupted-changes-error", error)),
            )
    }
}

impl Render for InterruptedChangesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().children(self.status(cx).map(|status| self.rows(&status, cx)))
    }
}

#[cfg(test)]
#[path = "interrupted_changes_tests.rs"]
mod tests;
