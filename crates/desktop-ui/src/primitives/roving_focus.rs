//! Single-Tab-stop arrow-key focus for composite controls Kitling builds itself (the version
//! history list). It uses only public GPUI API.

use gpui::{App, Axis, ElementId, FocusHandle, Keystroke, Window};

/// Keyboard focus for a composite control with a single Tab stop, such as a
/// radio group, a toolbar of toggles, or a tab list.
///
/// Only one item is in the Tab order: the selected item, or the first enabled
/// item when nothing is selected. The arrow keys of the group's axis, Home, and
/// End move focus between the enabled items, wrapping at either end.
pub struct RovingFocus {
    handles: Vec<FocusHandle>,
    disabled: Vec<bool>,
    axis: Option<Axis>,
}

impl RovingFocus {
    /// Returns focus handles for one item per entry of `disabled`, kept across
    /// frames under `id`.
    ///
    /// `axis` selects the arrow keys that move focus; `None` accepts all four,
    /// as a radio group does.
    pub fn new(
        id: impl Into<ElementId>,
        axis: Option<Axis>,
        disabled: Vec<bool>,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let len = disabled.len();
        let state = window.use_keyed_state(id, cx, |_, _| Vec::<FocusHandle>::new());
        let handles = state.update(cx, |handles, cx| {
            while handles.len() < len {
                handles.push(cx.focus_handle());
            }
            handles.truncate(len);
            handles.clone()
        });

        Self {
            handles,
            disabled,
            axis,
        }
    }

    /// The focus handle of the item at `ix`.
    #[must_use]
    pub fn focus_handle(&self, ix: usize) -> &FocusHandle {
        &self.handles[ix]
    }

    /// Returns the index of the item that is in the Tab order.
    #[must_use]
    pub fn tab_stop(&self, selected: Option<usize>) -> Option<usize> {
        selected
            .filter(|ix| self.disabled.get(*ix) == Some(&false))
            .or_else(|| self.disabled.iter().position(|disabled| !disabled))
    }

    /// Returns the item a key press moves focus to, if an item of this group
    /// has focus and the key is one of its navigation keys.
    #[must_use]
    pub fn target(&self, keystroke: &Keystroke, window: &Window) -> Option<usize> {
        if keystroke.modifiers.modified() {
            return None;
        }
        let current = self
            .handles
            .iter()
            .position(|handle| handle.is_focused(window))?;
        next_index(keystroke.key.as_str(), self.axis, current, &self.disabled)
    }
}

/// The enabled item that `key` moves to from `current`.
fn next_index(key: &str, axis: Option<Axis>, current: usize, disabled: &[bool]) -> Option<usize> {
    let horizontal = axis != Some(Axis::Vertical);
    let vertical = axis != Some(Axis::Horizontal);
    let forward = match key {
        "right" if horizontal => true,
        "down" if vertical => true,
        "left" if horizontal => false,
        "up" if vertical => false,
        "home" => return disabled.iter().position(|disabled| !disabled),
        "end" => return disabled.iter().rposition(|disabled| !disabled),
        _ => return None,
    };

    let len = disabled.len();
    (1..=len)
        .map(|step| {
            if forward {
                (current + step) % len
            } else {
                (current + len - step % len) % len
            }
        })
        .find(|ix| !disabled[*ix])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_wrap_and_skip_disabled_items() {
        let disabled = [false, true, false, false];
        assert_eq!(next_index("right", None, 0, &disabled), Some(2));
        assert_eq!(next_index("down", None, 3, &disabled), Some(0));
        assert_eq!(next_index("left", None, 0, &disabled), Some(3));
        assert_eq!(next_index("up", None, 2, &disabled), Some(0));
        assert_eq!(next_index("home", None, 3, &disabled), Some(0));
        assert_eq!(next_index("end", None, 0, &disabled), Some(3));
        assert_eq!(next_index("enter", None, 0, &disabled), None);
    }

    #[test]
    fn the_axis_limits_the_arrow_keys() {
        let disabled = [false, false];
        assert_eq!(
            next_index("down", Some(Axis::Horizontal), 0, &disabled),
            None
        );
        assert_eq!(
            next_index("right", Some(Axis::Horizontal), 0, &disabled),
            Some(1)
        );
        assert_eq!(
            next_index("right", Some(Axis::Vertical), 0, &disabled),
            None
        );
        assert_eq!(
            next_index("down", Some(Axis::Vertical), 0, &disabled),
            Some(1)
        );
    }

    #[test]
    fn a_single_enabled_item_stays_put() {
        assert_eq!(next_index("right", None, 1, &[true, false]), Some(1));
        assert_eq!(next_index("right", None, 0, &[true]), None);
    }
}
