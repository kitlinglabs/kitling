//! GPUI input event dispatch for [`crate::action::Action`].

use crate::action::{ClickKind, TargetQuery};
use crate::app::ActionOutcome;
use crate::observe::{ElementNode, read_elements};
use gpui::{App, Keystroke, Modifiers, MouseButton, Pixels, Point, Window, point, px};
use gpui_verify::input;

/// Resolves an element by its exact GPUI `path` on `window`.
pub(crate) fn find_by_path(window: &Window, path: &[String]) -> Result<ElementNode, String> {
    if path.is_empty() {
        return Err("element path must not be empty".to_owned());
    }
    let elements = read_elements(window);
    elements
        .into_iter()
        .find(|node| node.visible && node.path == path)
        .ok_or_else(|| format!("no visible element at path {}", path.join("/")))
}

/// Resolves a unique visible element matching `target` on `window`.
pub(crate) fn find_by_target(window: &Window, target: &TargetQuery) -> Result<ElementNode, String> {
    if target.is_empty() {
        return Err("target query must specify at least one of id, role, or label".to_owned());
    }
    let matches: Vec<ElementNode> = read_elements(window)
        .into_iter()
        .filter(|node| node.matches(target))
        .collect();
    match matches.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err(format!("no visible element matching {target:?}")),
        many => Err(format!(
            "ambiguous target {target:?}: matched {} elements ({})",
            many.len(),
            many.iter()
                .take(4)
                .map(|node| node.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Checks that `(x, y)` is finite and lies within `window`'s logical viewport.
pub(crate) fn checked_point(window: &Window, x: f32, y: f32) -> Result<Point<Pixels>, String> {
    let viewport = window.viewport_size();
    let max_x = f32::from(viewport.width);
    let max_y = f32::from(viewport.height);
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= max_x || y >= max_y {
        return Err(format!(
            "point ({x}, {y}) is outside viewport ({max_x}x{max_y})"
        ));
    }
    Ok(point(px(x), px(y)))
}

/// Moves the pointer to `position` without pressing any button.
pub(crate) fn hover_at(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    input::hover(position, window, cx);
}

/// Moves the pointer to `position` and dispatches press + release according to `kind`.
pub(crate) fn click_at(
    position: Point<Pixels>,
    kind: ClickKind,
    window: &mut Window,
    cx: &mut App,
) {
    let (button, clicks) = match kind {
        ClickKind::Single => (MouseButton::Left, 1usize),
        ClickKind::Double => (MouseButton::Left, 2usize),
        ClickKind::Right => (MouseButton::Right, 1usize),
    };
    input::click(position, button, clicks, window, cx);
}

/// Dispatches each character of `text` as real keystrokes to the focused control.
pub(crate) fn type_text(text: &str, window: &mut Window, cx: &mut App) {
    for character in text.chars() {
        match character {
            '\n' => press_named(window, cx, "enter"),
            '\t' => press_named(window, cx, "tab"),
            _ => {
                let key = character.to_string();
                let keystroke = Keystroke {
                    modifiers: Modifiers::default(),
                    key: key.clone(),
                    key_char: Some(key),
                };
                input::press_and_release(keystroke, window, cx);
            }
        }
    }
}

/// Parses and dispatches one or more space-separated GPUI keystrokes.
pub(crate) fn press_chord(chord: &str, window: &mut Window, cx: &mut App) -> ActionOutcome {
    let parts: Vec<&str> = chord.split_whitespace().collect();
    if parts.is_empty() {
        return ActionOutcome::NotApplied("key chord must not be empty".to_owned());
    }
    let os = cx.platform_info().os;
    let mut parsed = Vec::with_capacity(parts.len());
    for part in parts {
        match Keystroke::parse_with_os(part, os) {
            Ok(keystroke) => parsed.push(keystroke),
            Err(error) => {
                return ActionOutcome::NotApplied(format!("invalid keystroke {part:?}: {error}"));
            }
        }
    }
    for keystroke in parsed {
        input::press_and_release(keystroke, window, cx);
    }
    ActionOutcome::Applied
}

/// Dispatches a scroll wheel event at `(x, y)` with logical pixel deltas `(dx, dy)`.
pub(crate) fn scroll_at(
    x: f32,
    y: f32,
    dx: f32,
    dy: f32,
    window: &mut Window,
    cx: &mut App,
) -> ActionOutcome {
    if !dx.is_finite() || !dy.is_finite() {
        return ActionOutcome::NotApplied("scroll deltas must be finite".to_owned());
    }
    let position = match checked_point(window, x, y) {
        Ok(pos) => pos,
        Err(reason) => return ActionOutcome::NotApplied(reason),
    };
    input::scroll(position, point(px(dx), px(dy)), window, cx);
    ActionOutcome::Applied
}

fn press_named(window: &mut Window, cx: &mut App, name: &str) {
    if let Ok(keystroke) = Keystroke::parse_with_os(name, cx.platform_info().os) {
        input::press_and_release(keystroke, window, cx);
    }
}
