//! The toasts about where Setup is. Before Setup is confirmed, a Resource saved or installed is
//! in the Library but reaches no harness yet; once it is confirmed, a harness found on this Mac
//! is offered the Library once. Both float bottom-right in the window's notification layer, inform
//! rather than warn, and stay until answered. Pushing one again replaces it, so they never stack.

use std::cell::Cell;
use std::rc::Rc;

use desktop_app::preference_writer::{PreferenceWriter, SetupPreferenceChange, change_setup};
use desktop_app::setup_stage::{SetupStage, SetupStageModel};
use desktop_app::supervisor::ApplicationSupervisor;
use domain::harness::HarnessId;
use engine::harness_catalog::{harnesses_from_mask, harnesses_to_mask};
use gpui::{Anchor, App, Context, Subscription, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};

use super::desktop_shell::KitlingDesktop;
use crate::actions::ShowSetup;
use crate::presenters::FINISH_SETUP;
use crate::routes::discover::discover_presenters::harness_names;
use desktop_app::navigation::Route;

pub(crate) struct NotDeliveredToast;

pub(crate) struct NewHarnessToast;

pub(crate) const SAVED_TO_LIBRARY: &str = "Saved to your Library";
pub(crate) const NOT_DELIVERED_YET: &str = "Not delivered to any AI harness yet.";
pub(crate) const DELIVER_THERE_TOO: &str = "Deliver your Library there too?";
pub(crate) const DELIVER: &str = "Deliver";
/// The new-harness toast's close: closing it means the person passed on those harnesses.
pub(crate) const NOT_NOW: &str = "Not now";

/// "Claude Code and Cursor found".
pub(crate) fn found_title(harnesses: &[HarnessId]) -> String {
    format!("{} found", harness_names(harnesses))
}

/// The harnesses a window offers the Library to now. None before Setup is confirmed: Setup shows
/// the harnesses it finds itself.
pub(crate) fn offer_now(
    stage: SetupStage,
    detected: &[HarnessId],
    enabled: &[HarnessId],
    offered: &[HarnessId],
) -> Vec<HarnessId> {
    if stage == SetupStage::NotSetUp {
        return Vec::new();
    }
    engine::harness_catalog::harnesses_to_offer(detected, enabled, offered)
}

/// After a new Resource's first save or an install, before Setup is confirmed: it is in the
/// Library but no harness gets it yet. Finish setup closes the toast and opens Setup.
pub(crate) fn show_not_delivered(window: &mut Window, cx: &mut App) {
    if SetupStageModel::get(cx).read(cx).stage() != SetupStage::NotSetUp {
        return;
    }
    let toast = Notification::info(NOT_DELIVERED_YET)
        .title(SAVED_TO_LIBRARY)
        .placement(Anchor::BottomRight)
        .close_button_inline()
        .action(|_, _, cx| {
            let toast = cx.entity().downgrade();
            Button::new("not-delivered-finish-setup")
                .label(FINISH_SETUP)
                .on_click(move |_, window, cx| {
                    let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                    crate::shell::editor_lifecycle::dispatch_to_shell(&ShowSetup, cx);
                })
        })
        .id::<NotDeliveredToast>();
    crate::shell::native_sheet::push_host_notification(window, toast, cx);
}

/// The new-harness toast a window shows, and whether it was answered (Deliver, or replaced), so
/// closing it only then records nothing.
pub(crate) struct ShownOffer {
    harnesses: Vec<HarnessId>,
    answered: Rc<Cell<bool>>,
}

impl KitlingDesktop {
    /// Watches the harnesses found and the saved choice, and keeps the window's new-harness
    /// toast in step with what there is to offer.
    pub(super) fn observe_new_harnesses(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let Some(availability) = cx
            .try_global::<ApplicationSupervisor>()
            .map(|supervisor| supervisor.harness_availability().clone())
        else {
            return Vec::new();
        };
        // The window's notification layer exists once its first update ends.
        cx.defer_in(window, Self::follow_new_harnesses);
        vec![
            cx.observe_in(&availability, window, |this, _, window, cx| {
                this.follow_new_harnesses(window, cx);
            }),
            cx.observe_global_in::<PreferenceWriter>(window, |this, window, cx| {
                this.follow_new_harnesses(window, cx);
            }),
        ]
    }

    fn harnesses_to_offer_now(cx: &mut App) -> Vec<HarnessId> {
        let Some(supervisor) = cx.try_global::<ApplicationSupervisor>() else {
            return Vec::new();
        };
        let availability = supervisor.harness_availability().read(cx);
        // Before the first detection pass nothing reads as found yet.
        if !availability.detection_landed() {
            return Vec::new();
        }
        let detected: Vec<HarnessId> = availability
            .read_model()
            .harnesses
            .iter()
            .filter(|state| state.detected)
            .map(|state| state.harness)
            .collect();
        let stage = SetupStageModel::get(cx).read(cx).stage();
        let (saved, _) = desktop_app::preference_writer::load_setup(cx);
        offer_now(
            stage,
            &detected,
            &harnesses_from_mask(saved.enabled_harnesses_mask),
            &saved.offered_harnesses(),
        )
    }

    pub(crate) fn follow_new_harnesses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.root::<gpui_component::Root>().flatten().is_none() {
            return;
        }
        // Setup shows the harnesses it finds itself, under where the toast would sit.
        let offer = if self.route(cx) == Route::Setup {
            Vec::new()
        } else {
            Self::harnesses_to_offer_now(cx)
        };
        let shown = self
            .new_harness_toast
            .as_ref()
            .map(|shown| shown.harnesses.as_slice());
        if shown == Some(offer.as_slice()) || (shown.is_none() && offer.is_empty()) {
            return;
        }
        // What was shown no longer applies: closing it now is not the person's answer.
        if let Some(shown) = self.new_harness_toast.take() {
            shown.answered.set(true);
        }
        if offer.is_empty() {
            window.remove_notification::<NewHarnessToast>(cx);
            return;
        }
        let answered = Rc::new(Cell::new(false));
        window.push_notification(new_harness_toast(&offer, Rc::clone(&answered)), cx);
        self.new_harness_toast = Some(ShownOffer {
            harnesses: offer,
            answered,
        });
    }
}

/// "{names} found / Deliver your Library there too?" with Deliver, and ✕ named Not now.
fn new_harness_toast(harnesses: &[HarnessId], answered: Rc<Cell<bool>>) -> Notification {
    let mask = harnesses_to_mask(harnesses.iter().copied());
    let closed = Rc::clone(&answered);
    Notification::info(DELIVER_THERE_TOO)
        .title(found_title(harnesses))
        .placement(Anchor::BottomRight)
        .close_button_inline()
        .close_label(NOT_NOW)
        // Closed without Deliver: the person passed on them, so they are not offered again.
        .on_close(move |_, cx| {
            if !closed.replace(true) {
                drop(change_setup(
                    SetupPreferenceChange::HarnessesOffered(mask),
                    cx,
                ));
            }
        })
        .action(move |_, _, cx| {
            let toast = cx.entity().downgrade();
            let answered = Rc::clone(&answered);
            Button::new("new-harness-deliver")
                .label(DELIVER)
                .on_click(move |_, window, cx| {
                    answered.set(true);
                    deliver_to(mask, cx);
                    let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                })
        })
        .id::<NewHarnessToast>()
}

/// Turns the harnesses in `mask` on as Settings › Harnesses does, recording them as offered.
fn deliver_to(mask: u16, cx: &mut App) {
    let (saved, _) = desktop_app::preference_writer::load_setup(cx);
    drop(change_setup(
        SetupPreferenceChange::Harnesses {
            confirmed: true,
            enabled_mask: saved.enabled_harnesses_mask | mask,
            offered_mask: mask,
        },
        cx,
    ));
}

#[cfg(test)]
#[path = "setup_toasts_tests.rs"]
mod tests;
