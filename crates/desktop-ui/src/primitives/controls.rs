//! The Kitling treatment of a selectable option.

use gpui::{App, ElementId, SharedString, Styled as _, prelude::FluentBuilder as _};
use gpui_base::Radio;
use gpui_component::ActiveTheme as _;

use super::selectable_surface::{SelectableSurface as _, SurfaceFill};

/// A selectable option tile: an unstyled `gpui_base::Radio` in Kitling's tile treatment.
///
/// Put options in a `gpui_base::RadioGroup` with `radios(...)`: the group gives them one Tab
/// stop and wrapping arrow, Home, and End navigation that moves the selection. The radio
/// itself owns the role, name, checked state, and Enter or Space activation; a disabled
/// option is skipped and never calls `on_change`. Callers add content and layout. An unchecked
/// option rests flush with the page in the normal text color, as any enabled control does
/// (a grey fill and muted text would read as disabled); the checked option takes the selection
/// tint and a primary-colored border, so the selection reads at a glance.
pub fn choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    cx: &App,
) -> Radio {
    Radio::new(id)
        .accessibility_label(label)
        .checked(checked)
        .disabled(disabled)
        .selectable_surface(SurfaceFill::Flush, checked, disabled, cx)
        .text_color(cx.theme().foreground)
        .when(checked, |this| this.border_color(cx.theme().primary))
        // Said to assistive technology too, not only by its dimmed look.
        .when(disabled, |this| {
            use gpui::StatefulInteractiveElement as _;
            this.aria_disabled(true)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendered_node;
    use gpui::{Axis, Context, IntoElement, Render, Role, Window, div, prelude::*};
    use gpui_base::RadioGroup;
    use std::{cell::Cell, rc::Rc};

    struct Harness {
        selected: Rc<Cell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let selected = self.selected.get();
            div().tab_group().child(
                RadioGroup::new("format-group")
                    .accessibility_label("Content format")
                    .axis(Axis::Horizontal)
                    .flex()
                    .radios(
                        ["Text", "Markdown", "XML", "JSON"]
                            .into_iter()
                            .enumerate()
                            .map(|(index, label)| {
                                let chosen = self.selected.clone();
                                choice(("format", index), label, selected == index, index == 2, cx)
                                    .h_6()
                                    .px_3()
                                    .on_change(move |_, _, _, _| chosen.set(index))
                                    .child(label)
                            }),
                    ),
            )
        }
    }

    /// Kitling's `choice` wiring: each option is named and checked from its arguments, and a
    /// disabled option is skipped by keyboard navigation without ever being selected. The
    /// group's roving focus itself is `gpui_base::RadioGroup`'s.
    #[gpui::test]
    fn choices_are_named_and_keyboard_selection_skips_disabled_options(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(gpui_component::init);
        let selected = Rc::new(Cell::new(1));
        let (view, cx) = cx.add_window_view({
            let selected = selected.clone();
            move |_, _| Harness { selected }
        });
        let redraw = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        redraw(cx);
        cx.update(|window, _| {
            let option = rendered_node(window, ("format", 1usize));
            assert_eq!(option.role(), Some(Role::RadioButton));
            assert_eq!(option.label(), Some("Markdown"));
            assert_eq!(option.selected(), Some(true));
            let disabled = rendered_node(window, ("format", 2usize));
            assert_eq!(disabled.disabled(), Some(true), "said, not only dimmed");
        });

        cx.update(Window::focus_next);
        redraw(cx);
        // Right from Markdown passes the disabled XML option.
        cx.simulate_keystrokes("right");
        redraw(cx);
        assert_eq!(selected.get(), 3);
        cx.simulate_keystrokes("left");
        redraw(cx);
        assert_eq!(selected.get(), 1, "Left passes it again");
    }
}
