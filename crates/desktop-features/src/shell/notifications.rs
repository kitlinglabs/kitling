//! Posting a system notification, and showing one macOS won't deliver (a dev build outside an
//! app bundle, an unsigned tester build, or permission denied) as a toast in a Kitling window.

use gpui::{App, ElementId, SharedString, SystemNotification, SystemNotificationResponse};
use gpui_component::{WindowExt as _, button::Button, notification::Notification};

use crate::shell::menu_bar::route_notification_response;

/// Posts `notification` to Notification Center. One macOS won't deliver comes back to the
/// handler [`install`] registers.
pub(crate) fn show(notification: SystemNotification, cx: &App) {
    cx.show_system_notification(notification);
}

/// Takes away the notification with `tag`, also one shown as a toast.
pub(crate) fn dismiss(tag: &SharedString, cx: &mut App) {
    cx.dismiss_system_notification(tag).detach();
    for window in cx.windows() {
        // Fails only when the window closed or is mid-update, or draws no toasts.
        window
            .update(cx, |_, window, cx| {
                window.remove_notification1::<NotificationToast>(tag.clone(), cx);
            })
            .ok();
    }
}

/// Shows every notification macOS won't deliver as a toast in a Kitling window instead.
pub fn install(cx: &mut App) {
    cx.on_system_notification_undeliverable(show_in_window);
}

struct NotificationToast;

fn show_in_window(notification: SystemNotification, cx: &mut App) {
    // The key window can be a sheet, which may be closing: the toast goes to the window under it.
    let Some(window) = cx
        .active_window()
        .or_else(|| cx.windows().first().copied())
        .map(|window| crate::shell::native_sheet::host_window(window, cx))
    else {
        tracing::info!(tag = %notification.tag, "notification dropped: no Kitling window open");
        return;
    };
    let tag = notification.tag;
    // One click routes once: the action button's click also reaches the toast's own handler,
    // which then leaves it to the button.
    let routed = std::rc::Rc::new(std::cell::Cell::new(false));
    let mut toast = Notification::new()
        .title(notification.title.clone())
        .message(notification.body)
        .id1::<NotificationToast>(tag.clone())
        .on_click({
            let tag = tag.clone();
            let routed = std::rc::Rc::clone(&routed);
            move |_, _, cx| {
                if routed.replace(true) {
                    return;
                }
                route_notification_response(
                    &SystemNotificationResponse {
                        tag: tag.clone(),
                        action_id: None,
                    },
                    cx,
                );
            }
        });
    if let Some(action) = notification.actions.into_iter().next() {
        let accessible = format!("{}: {}", action.label, notification.title);
        toast = toast.action(move |_, _, cx| {
            let toast = cx.entity().downgrade();
            let routed = std::rc::Rc::clone(&routed);
            let response = SystemNotificationResponse {
                tag: tag.clone(),
                action_id: Some(action.id.clone()),
            };
            Button::new(ElementId::Name(action.id.clone()))
                .label(action.label.clone())
                .accessibility_label(accessible.clone())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    if routed.replace(true) {
                        return;
                    }
                    toast.update(cx, |toast, cx| toast.dismiss(window, cx)).ok();
                    route_notification_response(&response, cx);
                })
        });
    }
    // Fails only when the window closed or is mid-update; the toast is best-effort.
    window
        .update(cx, |_, window, cx| window.push_notification(toast, cx))
        .ok();
}

#[cfg(test)]
#[path = "notifications_tests.rs"]
mod tests;
