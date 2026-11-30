//! Turn off and Turn on (docs/library-control-plan.md, Phase 2): a Skill, Agent or Command
//! stays in the Library and no harness loads it, or loads it again. Both apply at once with no
//! confirmation, because the other undoes it. The details' More actions and Off line, the
//! selection bar, and Usage's row actions all come here.

use super::ResourceRoute;
use crate::presenters::submission_error_message;
use crate::routes::library::library_route::LibraryRoute;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::resource_presenters::{turn_off_failed, turned_off_notice};
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use engine::mutations::LibraryMutation;
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

/// One Resource a Turn off or Turn on acts on, by the name its notices use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnOffTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
}

impl ResourceRoute {
    /// Turns `targets` off, or on again when `turn_on`. An Instruction is left as it is (it is
    /// never off), and so is a Resource whose own change is still in flight. Each is its own
    /// mutation, so one refused leaves the rest; a refusal says which and why. With `announce`
    /// a notice also says what was done, for callers whose rows do not show it at once.
    pub(crate) fn turn_off_resources(
        &self,
        targets: Vec<TurnOffTarget>,
        turn_on: bool,
        announce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut submitted = Vec::new();
        for target in targets {
            if target.kind == ResourceKind::Instruction
                || !LibraryRoute::mutate(&self.library_route, cx, |route| {
                    route.begin_turn_off(target.resource_id.clone())
                })
            {
                continue;
            }
            let resource_id = target.resource_id.clone();
            let mutation = if turn_on {
                LibraryMutation::TurnOn { resource_id }
            } else {
                LibraryMutation::TurnOff { resource_id }
            };
            match submit_resource_mutation(&self.library, mutation, cx) {
                Ok((_, receiver)) => submitted.push((target, receiver)),
                Err(error) => {
                    tracing::warn!(?error, "could not submit a Turn off");
                    LibraryRoute::mutate(&self.library_route, cx, |route| {
                        route.end_turn_off(&target.resource_id);
                    });
                    window.push_notification(
                        Notification::error(submission_error_message(error)),
                        cx,
                    );
                }
            }
        }
        if submitted.is_empty() {
            return;
        }
        let library_route = self.library_route.clone();
        cx.spawn_in(window, async move |_, cx| {
            let mut done = Vec::new();
            for (target, receiver) in submitted {
                let result = receiver.recv().await;
                let _ = cx.update(|window, cx| {
                    LibraryRoute::mutate(&library_route, cx, |route| {
                        route.end_turn_off(&target.resource_id);
                    });
                    let reason = match result {
                        Ok(LibraryMutationUpdate::Completed { .. }) => {
                            done.push(target.name);
                            return;
                        }
                        Ok(LibraryMutationUpdate::Error(error)) => {
                            tracing::warn!(%error, "a Turn off changed nothing");
                            error.to_string()
                        }
                        Err(_) => String::new(),
                    };
                    window.push_notification(
                        Notification::error(turn_off_failed(turn_on, &target.name, &reason)),
                        cx,
                    );
                });
            }
            if announce && !done.is_empty() {
                let _ = cx.update(|window, cx| {
                    window.push_notification(
                        Notification::success(turned_off_notice(turn_on, &done)),
                        cx,
                    );
                });
            }
        })
        .detach();
    }
}
