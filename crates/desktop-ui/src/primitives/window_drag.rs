use std::{cell::Cell, rc::Rc};

use gpui::{InteractiveElement, MouseButton, WindowControlArea};
use gpui_component::GlobalState;

#[derive(Clone, Default)]
pub struct WindowDrag(Rc<Cell<bool>>);

impl WindowDrag {
    pub fn apply<E: InteractiveElement>(&self, element: E) -> E {
        let pressed = self.0.clone();
        let moved = self.0.clone();
        let released = self.0.clone();
        let released_out = self.0.clone();
        let pressed_out = self.0.clone();
        element
            .window_control_area(WindowControlArea::Drag)
            .on_mouse_down_out(move |_, _, _| pressed_out.set(false))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                if GlobalState::is_text_selection_suppressed(cx) || window.default_prevented() {
                    return;
                }
                // Dragging the chrome must never start a window-level text selection.
                GlobalState::suppress_text_selection(cx);
                if event.click_count == 2 {
                    window.titlebar_double_click();
                    return;
                }
                pressed.set(true);
            })
            .on_mouse_move(move |event, window, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    moved.set(false);
                    return;
                }
                if moved.get() {
                    moved.set(false);
                    gpui_base::TextSelection::end(window, cx);
                    cx.stop_active_drag(window);
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, move |_, _, _| released.set(false))
            .on_mouse_up_out(MouseButton::Left, move |_, _, _| released_out.set(false))
    }
}
