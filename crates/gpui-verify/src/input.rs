//! Input as a person gives it, dispatched straight to a window.
//!
//! The pointer, the scroll wheel, and keys. The verify runner's acts and `bombadil-gpui`'s
//! actions both send input through these, so a scenario and a fuzzing session press the same
//! way.

use gpui::{
    App, KeyUpEvent, Keystroke, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase,
    Window,
};

/// Moves the pointer to `position` without pressing a button.
pub fn hover(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button: None,
            modifiers: Modifiers::default(),
        }),
        cx,
    );
}

/// Moves the pointer to `position`, then presses and releases `button` `clicks` times, each
/// press counting up as a double or triple click does.
pub fn click(
    position: Point<Pixels>,
    button: MouseButton,
    clicks: usize,
    window: &mut Window,
    cx: &mut App,
) {
    let modifiers = Modifiers::default();
    hover(position, window, cx);
    for click_count in 1..=clicks {
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button,
                position,
                modifiers,
                click_count,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button,
                position,
                modifiers,
                click_count,
            }),
            cx,
        );
    }
}

/// Turns the scroll wheel at `position` by `delta` logical pixels.
pub fn scroll(position: Point<Pixels>, delta: Point<Pixels>, window: &mut Window, cx: &mut App) {
    window.dispatch_event(
        PlatformInput::Scroll(ScrollEvent {
            position,
            delta: ScrollDelta::Pixels(delta),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: ScrollSource::Pointer,
        }),
        cx,
    );
}

/// Presses `keystroke` and releases it, as a person does: a focused button clicks on the
/// release of Return or Space, so a press alone never activates it.
pub fn press_and_release(keystroke: Keystroke, window: &mut Window, cx: &mut App) {
    window.dispatch_keystroke(keystroke.clone(), cx);
    window.dispatch_event(PlatformInput::KeyUp(KeyUpEvent { keystroke }), cx);
}
