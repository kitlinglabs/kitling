//! Tab and Shift-Tab that leave a multi-line field instead of indenting it.

use gpui::InteractiveElement;
use gpui_component::input::{IndentInline, OutdentInline};

/// Makes Tab and Shift-Tab inside `element` move focus to the next or previous stop rather than
/// indent the text field they are typed in, so the keyboard is never trapped in an editor.
pub fn tab_moves_focus<E: InteractiveElement>(element: E) -> E {
    element
        .capture_action(|_: &IndentInline, window, cx| {
            cx.stop_propagation();
            window.focus_next(cx);
        })
        .capture_action(|_: &OutdentInline, window, cx| {
            cx.stop_propagation();
            window.focus_prev(cx);
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{press, rendered_node};
    use gpui::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Role,
        TestAppContext, Window, div, prelude::*,
    };
    use gpui_component::{
        button::Button,
        input::{Textarea, TextareaState},
    };

    struct Harness {
        notes: Entity<TextareaState>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .tab_group()
                .child(Button::new("before").label("Before"))
                .child(
                    div()
                        .map(tab_moves_focus)
                        .child(Textarea::new(&self.notes).aria_label("Notes")),
                )
                .child(Button::new("after").label("After"))
        }
    }

    /// Tab from the field reaches the next button and Shift-Tab the previous one, and neither
    /// types into the field.
    #[gpui::test]
    fn tab_and_shift_tab_leave_a_multi_line_field(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (view, cx) = cx.add_window_view(|window, cx| Harness {
            notes: cx.new(|cx| TextareaState::new(window, cx)),
        });
        let focus_notes = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                let notes = view.read(cx).notes.clone();
                notes.update(cx, |notes, cx| notes.focus(window, cx));
                window.draw(cx).clear(cx);
            });
        };
        let focused = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                rendered_node(window, id).focused()
            })
        };

        focus_notes(cx);
        press(cx, "tab");
        assert_eq!(focused(cx, "after"), Some(true));
        focus_notes(cx);
        press(cx, "shift-tab");
        assert_eq!(focused(cx, "before"), Some(true));
        cx.update(|window, _| {
            assert_eq!(rendered_node(window, "before").role(), Some(Role::Button));
        });
        let text = cx.update(|_, cx| view.read(cx).notes.read(cx).value().to_string());
        assert_eq!(text, "");
    }
}
