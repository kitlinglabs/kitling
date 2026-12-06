//! The button row at the foot of a sheet or dialog.

use gpui::{Div, Styled as _};
use gpui_component::h_flex;

/// A sheet's or dialog's footer row, its buttons at the end 8 px apart.
///
/// Anything before the buttons (a note taking the width they leave, or a spacer) is centred
/// with them. The buttons are Tab stops in the order they are added, Cancel before the
/// primary action.
#[must_use]
pub fn sheet_footer() -> Div {
    h_flex().w_full().items_center().justify_end().gap_2()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendered_node;
    use gpui::{Context, IntoElement, ParentElement as _, Render, Role, TestAppContext, Window};
    use gpui::{InteractiveElement as _, div};
    use gpui_component::button::Button;

    struct Harness;

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().tab_group().w(gpui::px(400.)).child(
                sheet_footer()
                    .child(Button::new("cancel").label("Cancel"))
                    .child(Button::new("save").label("Save")),
            )
        }
    }

    /// The buttons sit at the row's end in reading order, and Tab reaches Cancel before Save.
    #[gpui::test]
    fn footer_buttons_end_the_row_in_tab_order(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        let snapshot = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                (
                    rendered_node(window, "cancel"),
                    rendered_node(window, "save"),
                )
            })
        };
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
        });
        let (cancel, save) = snapshot(cx);
        assert_eq!(cancel.role(), Some(Role::Button));
        assert_eq!(cancel.label(), Some("Cancel"));
        assert_eq!(cancel.focused(), Some(true));
        assert!(cancel.bounds().right() <= save.bounds().left());
        assert!(save.bounds().right() > gpui::px(380.));
        cx.update(gpui::Window::focus_next);
        let (_, save) = snapshot(cx);
        assert_eq!(save.focused(), Some(true));
    }
}
