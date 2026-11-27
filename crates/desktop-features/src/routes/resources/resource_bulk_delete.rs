//! Deleting several Resources at once, from Usage's selection: after the Delete sheet, each
//! Resource that can go is deleted in turn with the plan the sheet showed, so every Resource
//! keeps its own safety check. The run stops at the first Resource that can't go and says
//! which were deleted and which weren't.

use super::{ResourceDeletionContext, deletion_removed_current_selection};
use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::library::library_session_controller::LibrarySessionController;
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use crate::routes::usage::usage_presenters::deletion_report;
use crate::shell::desktop_shell::MutationState;
use engine::insights::deletion::ResourceDeletionPlan;
use engine::mutations::{LibraryMutation, MutationOutcome};
use gpui::{AsyncWindowContext, Context, WeakEntity, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

const UNEXPECTED_RESULT: &str =
    "The Library returned an unexpected deletion result. Refresh and check the item.";

/// Where a turn stands once its delete was submitted.
enum Submitted {
    Receiver(async_channel::Receiver<LibraryMutationUpdate>),
    Stop(String),
    Gone,
}

/// How one Resource's turn ended.
enum Turn {
    Deleted,
    /// Not deleted, and why; the run stops here.
    Stopped(String),
    /// The window moved to another Library: the run ends without a word, as every answer of
    /// the old Library does.
    Gone,
}

/// One Resource of a run: its context, its name, and the plan the sheet showed.
type Queued = (ResourceDeletionContext, String, ResourceDeletionPlan);

impl ResourceRoute {
    /// The confirmed run: holds every Resource, then plans and deletes each in turn.
    pub(super) fn delete_in_turn(
        &self,
        queue: Vec<Queued>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // Nothing may start on a Resource of the run until its turn ends.
        let queue = queue
            .into_iter()
            .filter(|(context, _, _)| {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.begin_resource_deletion(context.resource_id.clone())
                })
            })
            .collect::<Vec<_>>();
        let ticket = self.mutation_state.update(cx, MutationState::begin);
        cx.spawn_in(window, async move |view, cx| {
            let mut deleted = Vec::new();
            let mut not_deleted = Vec::new();
            let mut reason = None;
            let mut gone = false;
            for (context, name, plan) in queue {
                if reason.is_some() || gone {
                    let _ = view.update(cx, |this, cx| {
                        LibraryRoute::mutate(&this.library_route, cx, |route| {
                            route.reject_resource_deletion(&context.resource_id);
                        });
                    });
                    not_deleted.push(name);
                    continue;
                }
                match Self::delete_turn(&view, &context, plan, cx).await {
                    Turn::Deleted => deleted.push(name),
                    Turn::Stopped(why) => {
                        reason = Some(why);
                        not_deleted.push(name);
                    }
                    Turn::Gone => gone = true,
                }
            }
            let _ = view.update_in(cx, |this, window, cx| {
                this.mutation_state
                    .update(cx, |state, cx| state.finish(ticket, cx));
                if gone {
                    return;
                }
                this.library
                    .update(cx, LibrarySessionController::request_library_resource_page);
                let report = deletion_report(&deleted, &not_deleted, reason.as_deref());
                let notification = if not_deleted.is_empty() {
                    Notification::success(report)
                } else {
                    Notification::error(report)
                };
                window.push_notification(notification, cx);
                this.end_selecting(cx);
                cx.emit(ResourceRouteEvent::DeletionsEnded);
            });
        })
        .detach();
    }

    /// One Resource's turn: its Delete with the plan the sheet showed.
    #[allow(
        clippy::future_not_send,
        reason = "it runs on the window's foreground executor"
    )]
    async fn delete_turn(
        view: &WeakEntity<Self>,
        context: &ResourceDeletionContext,
        plan: ResourceDeletionPlan,
        cx: &mut AsyncWindowContext,
    ) -> Turn {
        let stop = |view: &WeakEntity<Self>, why: String, cx: &mut AsyncWindowContext| {
            let _ = view.update(cx, |this, cx| {
                LibraryRoute::mutate(&this.library_route, cx, |route| {
                    route.reject_resource_deletion(&context.resource_id);
                });
            });
            Turn::Stopped(why)
        };
        let submitted =
            view.update(cx, |this, cx| {
                if !context.session_matches(this, cx) {
                    return Submitted::Gone;
                }
                let Ok(operation) = this.library.read(cx).session().submit_mutation(
                    LibraryMutation::DeleteResource {
                        plan: Box::new(plan),
                    },
                ) else {
                    return Submitted::Stop(super::LIBRARY_BUSY.into());
                };
                LibraryRoute::mutate(&this.library_route, cx, |route| {
                    route.submit_resource_deletion(context.resource_id.clone());
                });
                Submitted::Receiver(operation.into_parts().1)
            });
        let receiver = match submitted {
            Ok(Submitted::Receiver(receiver)) => receiver,
            Ok(Submitted::Stop(why)) => return stop(view, why, cx),
            Ok(Submitted::Gone) | Err(_) => return Turn::Gone,
        };
        let result = receiver
            .recv()
            .await
            .map_err(|_| "This action was cancelled".to_owned());
        let turn = view.update(cx, |this, cx| {
            if !context.session_matches(this, cx) {
                return Turn::Gone;
            }
            let failure = match result {
                Ok(LibraryMutationUpdate::Completed {
                    read_model,
                    outcome: MutationOutcome::ResourceDeleted { resource_id, .. },
                    ..
                }) if resource_id == context.resource_id => {
                    LibraryRoute::mutate(&this.library_route, cx, |route| {
                        route.accept_status(read_model);
                        route.commit_resource_deletion(&resource_id);
                    });
                    if deletion_removed_current_selection(this.selected_id(cx), &resource_id) {
                        this.select(None, cx);
                        this.set_inspector_visible(false, cx);
                        this.clear_detail(cx);
                    }
                    return Turn::Deleted;
                }
                Ok(LibraryMutationUpdate::Completed { .. }) => UNEXPECTED_RESULT.to_owned(),
                Ok(LibraryMutationUpdate::Error(error)) => {
                    user_operation_error("delete this item", &error)
                }
                Err(error) => user_operation_error("delete this item", &error),
            };
            LibraryRoute::mutate(&this.library_route, cx, |route| {
                route.reject_resource_deletion(&context.resource_id);
            });
            Turn::Stopped(failure)
        });
        turn.unwrap_or(Turn::Gone)
    }
}
