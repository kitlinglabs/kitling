//! Window dragging for a toolbar that sits at the window's top edge in place of the titlebar.

use std::{cell::Cell, rc::Rc};

use gpui::{InteractiveElement, MouseButton};
use gpui_component::GlobalState;

/// Lets a toolbar's bare background drag the window and zoom it on double-click, as the titlebar
/// does.
///
/// A press that a control inside claimed is left to the control: buttons and text fields
/// mark their mouse-down by suppressing the window's text selection, and they handle it first.
///
/// Keep one per view, so a press and the move that follows it share the state across renders.
#[derive(Clone, Default)]
pub struct WindowDrag(Rc<Cell<bool>>);

impl WindowDrag {
    pub fn apply<E: InteractiveElement>(&self, element: E) -> E {
        let pressed = self.0.clone();
        let moved = self.0.clone();
        let released = self.0.clone();
        let released_out = self.0.clone();
        element
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if GlobalState::is_text_selection_suppressed(cx) || window.default_prevented() {
                    return;
                }
                if event.click_count == 2 {
                    window.titlebar_double_click();
                    return;
                }
                pressed.set(true);
            })
            .on_mouse_move(move |event, window, _| {
                if moved.get() && event.pressed_button == Some(MouseButton::Left) {
                    moved.set(false);
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| released.set(false))
            .on_mouse_up_out(MouseButton::Left, move |_, _, _| released_out.set(false))
    }
}
