//! Turn off and Turn on: a Skill, Agent or Command
//! stays in the Library and no harness loads it, or loads it again. Both apply at once with no
//! confirmation, because the other undoes it. The details' More actions and Off line, the
//! selection bar, a tag page, and Usage's row actions all come here. However many Resources it
//! acts on, one click is one write ([`LibraryMutation::TurnOff`] or [`LibraryMutation::TurnOn`])
//! and at most one notice.

use super::ResourceRoute;
use crate::presenters::submission_error_message;
use crate::routes::resource_editor::controller::submit_resource_mutation;
use crate::routes::resources::delete_sheet_presenters::{
    plugin_loads_sentence, plugin_maybe_sentence, plugin_switch_sentence, skill_switches,
};
use crate::routes::resources::resource_presenters::{
    turn_off_failed, turn_off_report, turned_off_notice,
};
use domain::identifiers::ResourceId;
use domain::resource::ResourceKind;
use engine::mutations::{LibraryMutation, MutationOutcome, RefusedResource};
use gpui::{Context, Window};
use gpui_component::{WindowExt as _, notification::Notification};
use runtime::outcomes::LibraryMutationUpdate;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnOffTarget {
    pub(crate) resource_id: ResourceId,
    pub(crate) name: String,
    pub(crate) kind: ResourceKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Switch {
    Off,
    On,
}

impl Switch {
    pub(crate) const fn turning_on(turn_on: bool) -> Self {
        if turn_on { Self::On } else { Self::Off }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Announce {
    Always,
    /// A notice only when a Resource stayed as it was: the view shows what changed.
    Refusals,
}

impl ResourceRoute {
    /// Turns `targets` off, or on again, as one write. An Instruction is left as it is (it is
    /// never off), and so is a Resource whose own change is still in flight. Every view shows
    /// them switched from the next frame. Each Resource stands on its own: one the Library
    /// refuses shows as it is again, and one notice says which changed, which didn't, and why.
    pub(crate) fn turn_off_resources(
        &self,
        targets: Vec<TurnOffTarget>,
        switch: Switch,
        announce: Announce,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let targets = {
            let route = self.library_route.read(cx);
            targets
                .into_iter()
                .filter(|target| {
                    target.kind != ResourceKind::Instruction
                        && !route.resource_mutation_pending(&target.resource_id)
                })
                .collect::<Vec<_>>()
        };
        if targets.is_empty() {
            return;
        }
        let resource_ids = targets
            .iter()
            .map(|target| target.resource_id.clone())
            .collect::<Vec<_>>();
        let mutation = match switch {
            Switch::Off => LibraryMutation::TurnOff { resource_ids },
            Switch::On => LibraryMutation::TurnOn { resource_ids },
        };
        let operation = match submit_resource_mutation(&self.library, mutation, cx) {
            Ok(operation) => operation,
            Err(error) => {
                tracing::warn!(?error, "could not submit a Turn off");
                window.push_notification(
                    Notification::error(turn_off_failed(
                        switch,
                        &names(&targets),
                        submission_error_message(error),
                    )),
                    cx,
                );
                return;
            }
        };
        let library = self.library.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = operation.answer().await;
            let _ = cx.update(|window, cx| {
                // The window moved to another Library: its answer ends without a word.
                let Some(result) = library.read(cx).session().read(cx).accept(result) else {
                    return;
                };
                let notification = match result {
                    Ok(LibraryMutationUpdate::Completed { outcome, .. }) => {
                        // A harness that can turn one plugin skill off or on (Codex) is asked
                        // to, so it follows the Library.
                        let (switches, switched_ids) = match &outcome {
                            MutationOutcome::TurnedOff { turned_off, .. } => (
                                skill_switches(
                                    turned_off
                                        .iter()
                                        .flat_map(|resource| resource.plugin_loads.iter()),
                                    false,
                                ),
                                turned_off
                                    .iter()
                                    .map(|resource| resource.resource_id.clone())
                                    .collect::<Vec<_>>(),
                            ),
                            MutationOutcome::TurnedOn {
                                turned_on,
                                plugin_skills_off,
                                ..
                            } => (skill_switches(plugin_skills_off, true), turned_on.clone()),
                            _ => (Vec::new(), Vec::new()),
                        };
                        let _ = this.update(cx, |this, cx| {
                            Self::switch_skills(switches, window, cx);
                            this.prune_switched_selection(switch, &switched_ids, cx);
                        });
                        switched_notice(switch, announce, &targets, &outcome)
                    }
                    Ok(LibraryMutationUpdate::Error(error)) => {
                        tracing::warn!(%error, "a Turn off changed nothing");
                        Some(Notification::error(turn_off_failed(
                            switch,
                            &names(&targets),
                            &error.to_string(),
                        )))
                    }
                    Err(_) => Some(Notification::error(turn_off_failed(
                        switch,
                        &names(&targets),
                        "",
                    ))),
                };
                if let Some(notification) = notification {
                    window.push_notification(notification, cx);
                }
            });
        })
        .detach();
    }

    fn prune_switched_selection(
        &self,
        switch: Switch,
        switched_ids: &[ResourceId],
        cx: &mut Context<Self>,
    ) {
        if switched_ids.is_empty() {
            return;
        }
        let off_filter = self.library_route.read(cx).page_request(cx).off_filter;
        let leaves_page = matches!(
            (switch, off_filter),
            (Switch::Off, engine::queries::ResourceOffFilter::OnlyOn)
                | (Switch::On, engine::queries::ResourceOffFilter::OnlyOff)
        );
        if leaves_page {
            self.selection.update(cx, |selection, cx| {
                selection.remove_many(switched_ids, cx);
            });
        }
    }
}

fn names(targets: &[TurnOffTarget]) -> Vec<String> {
    targets.iter().map(|target| target.name.clone()).collect()
}

fn switched_notice(
    switch: Switch,
    announce: Announce,
    targets: &[TurnOffTarget],
    outcome: &MutationOutcome,
) -> Option<Notification> {
    let refused: &[RefusedResource] = match outcome {
        MutationOutcome::TurnedOff { refused, .. } | MutationOutcome::TurnedOn { refused, .. } => {
            refused
        }
        _ => &[],
    };
    let (left, done): (Vec<_>, Vec<_>) = targets.iter().partition(|target| {
        refused
            .iter()
            .any(|refused| refused.resource_id == target.resource_id)
    });
    let names_of = |targets: Vec<&TurnOffTarget>| {
        targets
            .into_iter()
            .map(|target| target.name.clone())
            .collect::<Vec<_>>()
    };
    let done = names_of(done);
    if let Some(first) = refused.first() {
        return Some(Notification::error(turn_off_report(
            switch,
            &done,
            &names_of(left),
            &first.reason,
        )));
    }
    // What harnesses do with them from their own plugins: one that turns the one skill off, and
    // one that still loads it. The notice always says so, since nothing on screen shows it.
    if let MutationOutcome::TurnedOff { turned_off, .. } = outcome {
        let loads = turned_off
            .iter()
            .map(|resource| resource.plugin_loads.as_slice())
            .collect::<Vec<_>>();
        let them = loads.len() > 1;
        let plugins = [
            plugin_switch_sentence(&loads, them),
            plugin_loads_sentence(&loads, them),
            plugin_maybe_sentence(&loads, them),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        if !plugins.is_empty() {
            return Some(Notification::info(format!(
                "{}. {}",
                turned_off_notice(switch, &done),
                plugins.join(" ")
            )));
        }
    }
    (announce == Announce::Always).then(|| Notification::success(turned_off_notice(switch, &done)))
}

#[cfg(test)]
#[path = "resource_turn_off_tests.rs"]
mod tests;
