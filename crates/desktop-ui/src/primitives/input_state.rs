//! Value and placeholder setters for any Kit input state.

use gpui::{App, SharedString, Window};
use gpui_component::input::AnyInputState;

/// Sets the value and placeholder of whichever Kit input an [`AnyInputState`] holds.
pub trait AnyInputStateExt {
    /// Replaces the value of the input.
    ///
    /// Does nothing when the input already holds `value`, so syncing an input from a model keeps
    /// the caret, selection, and undo history of an input whose text did not change.
    fn set_value(&self, value: &str, window: &mut Window, cx: &mut App);

    /// Sets the placeholder shown while the input is empty. A one-time-code input has none.
    fn set_placeholder(
        &self,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    );
}

impl AnyInputStateExt for AnyInputState {
    fn set_value(&self, value: &str, window: &mut Window, cx: &mut App) {
        if self.value(cx).as_ref() == value {
            return;
        }
        let value = SharedString::new(value);
        match self {
            Self::Input(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
            Self::Textarea(state) => {
                state.update(cx, |state, cx| state.set_value(value, window, cx));
            }
            Self::Editor(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
            Self::Otp(state) => state.update(cx, |state, cx| state.set_value(value, window, cx)),
        }
    }

    fn set_placeholder(
        &self,
        placeholder: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let placeholder = placeholder.into();
        match self {
            Self::Input(state) => state.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            }),
            Self::Textarea(state) => state.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            }),
            Self::Editor(state) => state.update(cx, |state, cx| {
                state.set_placeholder(placeholder, window, cx);
            }),
            Self::Otp(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{AppContext as _, Context, IntoElement, Render, div};
    use gpui_base::OtpState;
    use gpui_component::input::{EditorState, InputState, TextareaState};

    use super::*;

    struct Probe;

    impl Render for Probe {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    fn sets_the_value_and_placeholder_of_any_input(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Probe);
        cx.update(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let textarea = cx.new(|cx| TextareaState::new(window, cx));
            let editor = cx.new(|cx| EditorState::new(window, cx));
            let otp = cx.new(|cx| OtpState::new(4, window, cx));

            for state in [
                AnyInputState::from(input.clone()),
                textarea.clone().into(),
                editor.clone().into(),
            ] {
                state.set_value("hello", window, cx);
                state.set_placeholder("Name", window, cx);
                assert_eq!(state.value(cx).as_ref(), "hello");
            }
            assert_eq!(input.read(cx).presentation().placeholder().as_ref(), "Name");
            assert_eq!(
                textarea.read(cx).presentation().placeholder().as_ref(),
                "Name"
            );
            assert_eq!(
                editor.read(cx).presentation().placeholder().as_ref(),
                "Name"
            );

            let otp = AnyInputState::from(otp);
            otp.set_value("1234", window, cx);
            otp.set_placeholder("Code", window, cx);
            assert_eq!(otp.value(cx).as_ref(), "1234");
        });
    }

    #[gpui::test]
    fn setting_the_current_value_leaves_the_input_untouched(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Probe);
        let notified = Rc::new(Cell::new(0));
        let (state, _subscription) = cx.update(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let state = AnyInputState::from(input.clone());
            state.set_value("hello", window, cx);
            let notified = notified.clone();
            let subscription = cx.observe(&input, move |_, _| notified.set(notified.get() + 1));
            (state, subscription)
        });

        cx.update(|window, cx| state.set_value("hello", window, cx));
        assert_eq!(notified.get(), 0);

        cx.update(|window, cx| state.set_value("changed", window, cx));
        assert!(notified.get() > 0);
    }
}
