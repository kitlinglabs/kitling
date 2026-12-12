//! The in-window confirmation Kitling shows for `window.prompt`, in place of a native alert.
//!
//! The app and the verify sandbox install the same builder, so a shot shows what a person sees
//! and an unattended run is never blocked by a native alert.
//!
//! It is drawn from the app's dialog parts (gpui-component's dialog title, description, and
//! footer, and Kitling's button roles) so a shot shows what a person would read, and every part
//! is in the accessibility snapshot: the dialog is an alert dialog named by its message, the
//! body is one node named by its text and wraps inside the dialog, and each choice is a button
//! named by its label, so a scenario act can answer it. It opens with focus on its safe choice:
//! Cancel for a warning or critical prompt, OK otherwise. Enter clicks the focused choice (the
//! OK choice when the dialog itself holds focus) and Escape picks the cancel choice.

use desktop_ui::primitives::button::{ButtonRole, ClaimActivationKeys as _, button};
use desktop_ui::primitives::dialog::MODAL_PADDING;
use gpui::{
    App, Context, ElementId, EventEmitter, FocusHandle, Focusable, KeyDownEvent, PromptButton,
    PromptHandle, PromptLevel, PromptResponse, RenderablePromptHandle, Role, SharedString, Window,
    div, prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, FocusTrapElement as _, WindowExt as _,
    dialog::{DialogDescription, DialogFooter, DialogTitle},
    h_flex, v_flex,
};
const PROMPT_WIDTH: f32 = 400.;

/// Builds the confirmation for [`gpui::App::set_prompt_builder`].
pub fn render_prompt(
    level: PromptLevel,
    message: &str,
    detail: Option<&str>,
    actions: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    let initial_focus_index = initial_focus_index(level, actions);
    let prompt = cx.new(|cx| ConfirmationPrompt {
        level,
        message: SharedString::from(message.to_owned()),
        detail: detail.map(|detail| SharedString::from(detail.to_owned())),
        actions: actions.to_vec(),
        focus: cx.focus_handle(),
        initial_focus: cx.focus_handle(),
        initial_focus_index,
    });
    handle.with_view(prompt, window, cx)
}

/// The safe button that takes initial focus when a confirmation opens: Cancel for destructive or
/// warning alerts (so Return never destroys data by surprise), OK for informational confirmations.
fn initial_focus_index(level: PromptLevel, actions: &[PromptButton]) -> Option<usize> {
    match level {
        PromptLevel::Critical | PromptLevel::Warning => actions
            .iter()
            .position(PromptButton::is_cancel)
            .or_else(|| {
                actions
                    .iter()
                    .position(|action| matches!(action, PromptButton::Ok(_)))
            }),
        PromptLevel::Info => actions
            .iter()
            .position(|action| matches!(action, PromptButton::Ok(_)))
            .or_else(|| actions.iter().position(PromptButton::is_cancel)),
    }
}

struct ConfirmationPrompt {
    level: PromptLevel,
    message: SharedString,
    detail: Option<SharedString>,
    actions: Vec<PromptButton>,
    focus: FocusHandle,
    initial_focus: FocusHandle,
    initial_focus_index: Option<usize>,
}
impl ConfirmationPrompt {
    /// The index of the action Enter (`Ok`) or Escape (`Cancel`) picks, if the prompt has one.
    fn index_of(&self, wanted: fn(&PromptButton) -> bool) -> Option<usize> {
        self.actions.iter().position(wanted)
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let chosen = match event.keystroke.key.as_str() {
            // Only treat Enter as the default OK choice when the dialog itself holds focus;
            // when a specific button (such as Cancel) is focused, let its own keyboard click run.
            "enter" if self.focus.is_focused(window) => {
                self.index_of(|action| matches!(action, PromptButton::Ok(_)))
            }
            "escape" => self.index_of(PromptButton::is_cancel),
            _ => None,
        };
        if let Some(index) = chosen {
            cx.emit(PromptResponse(index));
            cx.stop_propagation();
        }
    }

    const fn role_of(&self, action: &PromptButton) -> ButtonRole {
        match (action, self.level) {
            (PromptButton::Ok(_), PromptLevel::Critical) => ButtonRole::DestructivePrimary,
            (PromptButton::Ok(_), _) => ButtonRole::Primary,
            _ => ButtonRole::Neutral,
        }
    }
}

impl EventEmitter<PromptResponse> for ConfirmationPrompt {}

impl Focusable for ConfirmationPrompt {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        if self.initial_focus_index.is_some() {
            self.initial_focus.clone()
        } else {
            self.focus.clone()
        }
    }
}

impl Render for ConfirmationPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // When a dialog or sheet is already open underneath, dim softly instead of stacking a
        // second full-strength scrim over the already dimmed window.
        let over_overlay = window.root::<gpui_base::Root>().flatten().is_some()
            && (window.has_active_dialog(cx) || window.has_active_sheet(cx));
        let theme = cx.theme();
        let scrim = if over_overlay {
            theme.overlay.opacity(0.35)
        } else {
            theme.overlay
        };
        // Two choices sit side by side. Three or more, whose words don't fit across the
        // dialog, stack full width as a macOS alert's do: the OK choice on top, the cancel
        // choice at the bottom, the rest between in their order.
        let stacked = self.actions.len() > 2;
        let mut order = (0..self.actions.len()).collect::<Vec<_>>();
        if stacked {
            order.sort_by_key(|&index| match &self.actions[index] {
                PromptButton::Ok(_) => 0,
                action if action.is_cancel() => 2,
                _ => 1,
            });
        } else {
            // Two choices follow macOS HIG: Cancel on the left, the confirming action on the right.
            order.sort_by_key(|&index| match &self.actions[index] {
                action if action.is_cancel() => 0,
                PromptButton::Ok(_) => 2,
                _ => 1,
            });
        }
        let initial_focus_index = self.initial_focus_index;
        let initial_focus = self.initial_focus.clone();
        let buttons = order.into_iter().map(|index| {
            let action = &self.actions[index];
            button(
                ElementId::from(("prompt-action", index)),
                self.role_of(action),
            )
            .label(action.label().clone())
            .claim_activation_keys()
            .when(Some(index) == initial_focus_index, |this| {
                this.track_focus(&initial_focus)
            })
            .when(stacked, Styled::w_full)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(PromptResponse(index));
                cx.stop_propagation();
            }))
        });
        let footer = if stacked {
            v_flex()
                .w_full()
                .gap_2()
                .children(buttons)
                .into_any_element()
        } else {
            DialogFooter::new()
                .child(h_flex().gap_2().children(buttons))
                .into_any_element()
        };
        // The dialog is named by its message, so a screen reader announces it as focus enters on
        // the safe choice (or on the dialog itself when it has no OK or cancel choice); the
        // layer around it still takes the keys, which reach it from whichever holds focus.
        let dialog = v_flex()
            .id("prompt")
            .test_support()
            .debug_selector(|| "prompt".to_owned())
            .role(Role::AlertDialog)
            .aria_label(self.message.clone())
            .track_focus(&self.focus)
            .w(px(PROMPT_WIDTH))
            .max_w_full()
            .p(MODAL_PADDING)
            .gap_4()
            .bg(theme.popover)
            .text_color(theme.foreground)
            .border_1()
            .border_color(theme.window_border)
            .rounded(theme.radius_lg)
            .shadow_xl()
            .child(
                v_flex()
                    .gap_2()
                    .child(DialogTitle::new().child(self.message.clone()))
                    .children(self.detail.clone().map(|detail| {
                        div()
                            .id("prompt-detail")
                            .test_support()
                            .role(Role::Label)
                            .aria_label(detail.clone())
                            .w_full()
                            .child(DialogDescription::new().child(detail))
                    })),
            )
            .child(footer)
            .focus_trap("prompt", &self.focus);
        div()
            .id("prompt-layer")
            .on_key_down(cx.listener(Self::on_key_down))
            .absolute()
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .px_4()
            .bg(scrim)
            .occlude()
            .child(dialog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::accesskit;
    use gpui::{TestAppContext, px, size};

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// Opening a confirmation moves keyboard focus onto it, a named alert dialog, so it is
    /// announced by its message instead of the window; Escape still answers it.
    #[gpui::test]
    fn an_open_confirmation_holds_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_prompt_builder(render_prompt);
        });
        let (_, cx) = cx.add_window_view(|_, _| Page);
        let mut answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Critical,
                "Clear usage history?",
                None,
                &[
                    PromptButton::cancel("Cancel"),
                    PromptButton::ok("Clear history"),
                ],
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let prompt = cx.update(|window, _| desktop_ui::rendered_node(window, "prompt"));
        assert_eq!(
            (prompt.role(), prompt.label()),
            (
                Some(accesskit::Role::AlertDialog),
                Some("Clear usage history?"),
            )
        );
        let cancel = cx.update(|window, _| {
            desktop_ui::rendered_node(window, ElementId::from(("prompt-action", 0usize)))
        });
        assert_eq!(cancel.focused(), Some(true));
        cx.simulate_keystrokes("escape");
        assert_eq!(answer.try_recv().ok().flatten(), Some(0));
    }

    #[gpui::test]
    fn enter_on_focused_cancel_button_cancels_instead_of_confirming(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_prompt_builder(render_prompt);
        });
        let (_, cx) = cx.add_window_view(|_, _| Page);
        let mut answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Critical,
                "Delete skill?",
                None,
                &[PromptButton::cancel("Cancel"), PromptButton::ok("Delete")],
                cx,
            )
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert!(
            cx.update(|window, cx| gpui_base::active_focus_trap(window, cx).is_some()),
            "an open confirmation must register a focus trap"
        );

        cx.simulate_keystrokes("cmd-enter");
        assert_eq!(answer.try_recv().ok().flatten(), None);

        let cancel = cx.update(|window, _| {
            desktop_ui::rendered_node(window, ElementId::from(("prompt-action", 0usize)))
        });
        assert_eq!(cancel.focused(), Some(true));

        desktop_ui::press(cx, "enter");
        assert_eq!(answer.try_recv().ok().flatten(), Some(0));
    }

    #[gpui::test]
    fn the_confirmation_is_centred_in_the_window(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, cx| ConfirmationPrompt {
            level: PromptLevel::Critical,
            message: "Delete Code Review everywhere?".into(),
            detail: Some("This can't be undone.".into()),
            actions: vec![PromptButton::ok("Delete"), PromptButton::cancel("Cancel")],
            focus: cx.focus_handle(),
            initial_focus: cx.focus_handle(),
            initial_focus_index: Some(1),
        });
        for window in [size(px(1280.), px(800.)), size(px(720.), px(800.))] {
            cx.simulate_resize(window);
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let dialog = cx
                .debug_bounds("prompt")
                .unwrap_or_else(|| panic!("the confirmation is drawn"));
            assert!(
                ((dialog.top() + dialog.bottom()) / 2. - window.height / 2.).abs() < px(1.),
                "at {window:?} the confirmation {dialog:?} is not vertically centred"
            );
            assert!(
                ((dialog.left() + dialog.right()) / 2. - window.width / 2.).abs() < px(1.),
                "at {window:?} the confirmation {dialog:?} is not horizontally centred"
            );
        }
    }
}
