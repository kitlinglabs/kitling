//! Deleting several Resources at once, from Usage's selection or a source's Remove: after the
//! Delete sheet, every Resource that can go is deleted with the plan the sheet showed, in one
//! write ([`LibraryMutation::DeleteResources`]), so every Resource keeps its own safety check
//! and the Library publishes once. A Resource that changed since the sheet is skipped, left as
//! it was, and the run deletes the rest; only a failure of the whole run stops it. One notice
//! says what was deleted and what wasn't, grouped by why.

use super::{LIBRARY_BUSY, ResourceDeletionContext, deletion_removed_current_selection};
use crate::presenters::user_operation_error;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::resource_route::{ResourceRoute, ResourceRouteEvent};
use crate::routes::usage::usage_presenters::deletion_report;
use domain::identifiers::ResourceId;
use engine::insights::deletion::ResourceDeletionPlan;
use engine::mutations::{DeletionSkip, LibraryMutation, MutationOutcome};
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

const UNEXPECTED_RESULT: &str =
    "The Library returned an unexpected deletion result. Refresh and check the item.";

/// One Resource of a run: its context, its name, and the plan the sheet showed.
type Queued = (ResourceDeletionContext, String, ResourceDeletionPlan);

/// How one Resource of a run ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MemberEnd {
    Deleted,
    /// Left as it was, for a reason of its own; the run went on.
    Skipped(DeletionSkip),
    /// The run stopped (or never ran) before deleting it.
    Left,
}

/// How a run ended, from the Library's answer.
struct RunEnd {
    /// How each Resource of the run ended, in order.
    ends: Vec<MemberEnd>,
    /// Why the Resources it left stayed, when any did.
    reason: Option<String>,
}

impl ResourceRoute {
    /// The confirmed run: deletes every Resource that has no other change in flight, in one
    /// write. The Library admits them as one change, all or nothing, and every view hides them
    /// from the next frame until the run ends.
    pub(super) fn delete_in_turn(
        &self,
        queue: Vec<Queued>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue = {
            let route = self.library_route.read(cx);
            queue
                .into_iter()
                .filter(|(context, _, _)| !route.resource_mutation_pending(&context.resource_id))
                .collect::<Vec<_>>()
        };
        let Some((first, _, _)) = queue.first() else {
            self.end_selecting(cx);
            cx.emit(ResourceRouteEvent::DeletionsEnded);
            return;
        };
        let context = first.clone();
        let mut names = Vec::with_capacity(queue.len());
        let mut resource_ids = Vec::with_capacity(queue.len());
        let mut plans = Vec::with_capacity(queue.len());
        for (context, name, plan) in queue {
            names.push(name);
            resource_ids.push(context.resource_id);
            plans.push(plan);
        }
        let submitted = submit_resource_mutation(
            &self.library,
            LibraryMutation::DeleteResources { plans },
            cx,
        );
        let Ok((_, receiver)) = submitted else {
            let report = deletion_report(&[], &[], &names, Some(LIBRARY_BUSY));
            window.push_notification(Notification::error(report), cx);
            self.end_selecting(cx);
            cx.emit(ResourceRouteEvent::DeletionsEnded);
            return;
        };
        // Its rows leave the list from the next frame, so nothing stays selected.
        self.end_selecting(cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = receiver.recv().await;
            let _ = view.update_in(cx, |this, window, cx| {
                // The window moved to another Library: the run ends without a word, as every
                // answer of the old Library does.
                if !context.session_matches(this, cx) {
                    return;
                }
                let end = this.run_end(result, &resource_ids, cx);
                this.finish_deletion_run(&resource_ids, names, &end, window, cx);
            });
        })
        .detach();
    }

    /// How the run ended, from the Library's answer; a completed run's status is taken in.
    fn run_end(
        &self,
        result: Result<LibraryMutationUpdate, async_channel::RecvError>,
        resource_ids: &[ResourceId],
        cx: &mut Context<Self>,
    ) -> RunEnd {
        let none_deleted = |reason: String| RunEnd {
            ends: vec![MemberEnd::Left; resource_ids.len()],
            reason: Some(reason),
        };
        match result {
            Ok(LibraryMutationUpdate::Completed {
                read_model,
                outcome:
                    MutationOutcome::ResourcesDeleted {
                        deleted,
                        skipped,
                        stopped,
                    },
                ..
            }) => {
                LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.accept_status(read_model);
                });
                RunEnd {
                    ends: resource_ids
                        .iter()
                        .map(|resource_id| {
                            if deleted
                                .iter()
                                .any(|deleted| deleted.resource_id == *resource_id)
                            {
                                return MemberEnd::Deleted;
                            }
                            skipped
                                .iter()
                                .find(|skipped| skipped.resource_id == *resource_id)
                                .map_or(MemberEnd::Left, |skipped| {
                                    MemberEnd::Skipped(skipped.reason)
                                })
                        })
                        .collect(),
                    reason: stopped
                        .map(|stopped| user_operation_error("delete this item", &stopped.reason)),
                }
            }
            Ok(LibraryMutationUpdate::Completed { .. }) => {
                none_deleted(UNEXPECTED_RESULT.to_owned())
            }
            Ok(LibraryMutationUpdate::Error(error)) => {
                none_deleted(user_operation_error("delete this item", &error))
            }
            Err(_) => none_deleted(user_operation_error(
                "delete this item",
                "This action was cancelled",
            )),
        }
    }

    /// Says which Resources of the run went and which stayed, in one notice: those that stayed
    /// show again as the Library publishes them.
    fn finish_deletion_run(
        &mut self,
        resource_ids: &[ResourceId],
        names: Vec<String>,
        end: &RunEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut deleted = Vec::new();
        let mut skipped = Vec::new();
        let mut left = Vec::new();
        for (name, member) in names.into_iter().zip(&end.ends) {
            match member {
                MemberEnd::Deleted => deleted.push(name),
                MemberEnd::Skipped(why) => skipped.push((name, *why)),
                MemberEnd::Left => left.push(name),
            }
        }
        if resource_ids
            .iter()
            .zip(&end.ends)
            .any(|(resource_id, member)| {
                *member == MemberEnd::Deleted
                    && deletion_removed_current_selection(self.selected_id(cx), resource_id)
            })
        {
            self.select(None, cx);
            self.set_inspector_visible(false, cx);
            self.clear_detail(cx);
        }
        // The Library's page; its sources follow the delete in every window (a deleted member
        // leaves its source's count, and the last one takes the source with it).
        self.library.update(cx, |library, cx| {
            library.request_library_resource_page(cx);
        });
        let report = deletion_report(&deleted, &skipped, &left, end.reason.as_deref());
        let notification = if skipped.is_empty() && left.is_empty() {
            Notification::success(report)
        } else {
            Notification::error(report)
        };
        window.push_notification(notification, cx);
        cx.emit(ResourceRouteEvent::DeletionsEnded);
    }
}
