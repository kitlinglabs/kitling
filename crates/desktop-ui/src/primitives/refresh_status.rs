//! The inline status a refresh leaves beside content that is already shown.

use gpui::{App, ElementId, IntoElement, RenderOnce, Role, SharedString, Window, prelude::*};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
};

/// What the refresh is doing.
enum State {
    Updating,
    Failed { retry: Box<Button> },
}

/// A refresh in flight or failed, drawn beside the content it refreshes, which stays.
///
/// One muted line, announced as a status named by its message: a spinner and "Updating…"
/// while it runs, or the failure and a quiet retry. When to show the spinner (for example only
/// after a short delay) is the caller's decision.
#[derive(gpui::IntoElement)]
pub struct RefreshStatus {
    id: ElementId,
    message: SharedString,
    state: State,
}

impl RefreshStatus {
    /// A refresh running: a spinner and `label` followed by an ellipsis, announced as `label`.
    pub fn updating(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            message: label.into(),
            state: State::Updating,
        }
    }

    /// A refresh that failed: `message` and the caller's `retry` (a plain `Button` with its id,
    /// label, and click handler). The status sizes and colours the button to match the message.
    pub fn failed(
        id: impl Into<ElementId>,
        message: impl Into<SharedString>,
        retry: Button,
    ) -> Self {
        Self {
            id: id.into(),
            message: message.into(),
            state: State::Failed {
                retry: Box::new(retry),
            },
        }
    }
}

impl RenderOnce for RefreshStatus {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let line = h_flex()
            .id(self.id.clone())
            .test_support()
            .role(Role::Status)
            .aria_label(self.message.clone())
            .child(super::status::announce(self.id, self.message.clone()))
            .items_center()
            .text_sm()
            .text_color(muted);
        match self.state {
            State::Updating => line
                .gap_1p5()
                .child(Spinner::new().small().color(muted))
                .child(format!("{}…", self.message)),
            // The retry's label has the message's size and colour, so the line reads as one quiet
            // sentence; the underline (and the ghost hover fill) marks it as the action.
            State::Failed { retry } => line.gap_1().child(self.message).child(
                (*retry)
                    .ghost()
                    .small()
                    .text_color(muted)
                    .text_decoration_1(),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Harness {
        failed: bool,
    }

    impl gpui::Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            if self.failed {
                RefreshStatus::failed(
                    "refresh",
                    "Couldn’t refresh",
                    Button::new("retry").label("Try again"),
                )
            } else {
                RefreshStatus::updating("refresh", "Updating")
            }
        }
    }

    #[gpui::test]
    fn refresh_status_is_one_status_named_by_its_message(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        for (failed, label) in [(false, "Updating"), (true, "Couldn’t refresh")] {
            let (_, cx) = cx.add_window_view(|_, _| Harness { failed });
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let node = crate::rendered_node(window, "refresh");
                assert_eq!(node.role(), Some(Role::Status));
                assert_eq!(node.label(), Some(label));
                if failed {
                    let retry = crate::rendered_node(window, "retry");
                    assert_eq!(retry.role(), Some(Role::Button));
                    assert_eq!(retry.label(), Some("Try again"));
                }
            });
        }
    }
}
