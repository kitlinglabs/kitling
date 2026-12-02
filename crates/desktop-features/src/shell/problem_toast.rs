//! The problem toast: something went wrong that is worth reporting. Kitling quit unexpectedly
//! last time, or a delivery choice changed nothing. It floats bottom-right in the window's
//! notification layer (so nothing under it moves), warns rather than informs, and stays until
//! dismissed. Report problem opens the Report a problem sheet with a pill naming what happened.

use desktop_app::help::{CrashNotice, UncleanExit};
use gpui::{Anchor, App, Entity, SharedString, Window};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};

use crate::routes::library::library_route::LibraryRoute;
use crate::routes::settings::help_presenters::{QUIT_UNEXPECTEDLY, REPORT_PROBLEM};
use crate::routes::settings::report_problem_sheet::{self, ReportTrigger};

/// Keys the unexpected-quit toast, so a window shows one and every window can remove it.
pub(crate) struct UnexpectedQuitToast;

/// Keys the delivery error toast: a newer error replaces the one showing.
struct DeliveryErrorToast;

/// "Kitling quit unexpectedly last time." Reporting or dismissing it ends the notice in every
/// window.
pub(crate) fn show_unexpected_quit(
    crash: UncleanExit,
    route: &Entity<LibraryRoute>,
    window: &mut Window,
    cx: &mut App,
) {
    let toast = problem_toast(
        ReportTrigger::UnexpectedQuit(crash),
        QUIT_UNEXPECTEDLY,
        route,
    )
    .on_close(|_, cx| CrashNotice::dismiss(cx))
    .id::<UnexpectedQuitToast>();
    window.push_notification(toast, cx);
}

/// A delivery choice that changed nothing, saying why in `message`.
pub(crate) fn show_delivery_error(
    message: impl Into<SharedString>,
    route: &Entity<LibraryRoute>,
    window: &mut Window,
    cx: &mut App,
) {
    let toast =
        problem_toast(ReportTrigger::DeliveryError, message, route).id::<DeliveryErrorToast>();
    window.push_notification(toast, cx);
}

/// The toast for `trigger`, saying `message`, with Report problem and a dismiss button beside
/// it. Report problem opens the sheet for the Library `route` shows, then closes the toast.
fn problem_toast(
    trigger: ReportTrigger,
    message: impl Into<SharedString>,
    route: &Entity<LibraryRoute>,
) -> Notification {
    let message = message.into();
    let route = route.downgrade();
    let label = SharedString::from(format!("{REPORT_PROBLEM}: {message}"));
    // An action keeps it until dismissed.
    Notification::warning(message)
        .placement(Anchor::BottomRight)
        .close_button_inline()
        .action(move |_, _, cx| {
            let toast = cx.entity().downgrade();
            let route = route.clone();
            let trigger = trigger.clone();
            Button::new("problem-toast-report")
                .label(REPORT_PROBLEM)
                .accessibility_label(label.clone())
                .on_click(move |_, window, cx| {
                    let status = route
                        .upgrade()
                        .and_then(|route| route.read(cx).model().library_status_read_model.clone());
                    report_problem_sheet::open(
                        status.as_deref(),
                        Some(trigger.clone()),
                        window,
                        cx,
                    );
                    let _ = toast.update(cx, |toast, cx| toast.dismiss(window, cx));
                })
        })
}

#[cfg(test)]
#[path = "problem_toast_tests.rs"]
mod tests;
