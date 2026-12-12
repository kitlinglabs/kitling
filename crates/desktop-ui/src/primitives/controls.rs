//! The Kitling treatment of a selectable option.

use gpui::{
    App, Axis, ElementId, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_base::{Radio, RadioGroup};
use gpui_component::ActiveTheme as _;

use super::selectable_surface::{SelectableSurface as _, SurfaceFill};
use crate::tokens::{RADIO_INDICATOR_DOT_SIZE, RADIO_INDICATOR_SIZE};

/// A selectable option tile: an unstyled `gpui_base::Radio` in Kitling's tile treatment.
///
/// Put options in a `gpui_base::RadioGroup` with `children(...)`: the group gives them one Tab
/// stop and wrapping arrow, Home, and End navigation that moves the selection. The radio
/// itself owns the role, name, checked state, and Enter or Space activation; a disabled
/// option is skipped and never calls `on_change`. Callers add content and layout. An unchecked
/// option stays transparent so it rests flush on whichever surface hosts it (page canvas,
/// modal, or panel); the checked option takes the warm selection wash (`list_active`) with a
/// neutral boundary so persimmon stays reserved for keyboard focus (`ring`).
#[must_use]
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
        .selectable_surface(SurfaceFill::Transparent, checked, disabled, cx)
        .text_color(cx.theme().foreground)
        .when(checked, |this| {
            this.border_color(cx.theme().window_border)
                .font_weight(gpui::FontWeight::MEDIUM)
        })
}

/// A [`choice`] that leads with a radio mark, filled while checked.
///
/// For a stack of plain text options, where the selection wash alone would carry the choice by
/// color. Callers add the option's text after the mark.
#[must_use]
pub fn indicated_choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    cx: &App,
) -> Radio {
    let theme = cx.theme();
    let mark = div()
        .size(px(RADIO_INDICATOR_SIZE))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(if checked { theme.primary } else { theme.input })
        .when(checked, |mark| {
            mark.child(
                div()
                    .size(px(RADIO_INDICATOR_DOT_SIZE))
                    .rounded_full()
                    .bg(theme.primary),
            )
        });
    choice(id, label, checked, disabled, cx)
        .flex()
        .items_center()
        .gap_2()
        .child(mark)
}

/// A muted segmented container for a horizontal row of [`segmented_choice`] options.
#[must_use]
pub fn segmented_radio_group(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    cx: &App,
) -> RadioGroup {
    RadioGroup::new(id)
        .aria_label(aria_label)
        .axis(Axis::Horizontal)
        .w_auto()
        .self_start()
        .flex()
        .gap_1()
        .p_1()
        .rounded(cx.theme().radius)
        .bg(cx.theme().tab_bar_segmented)
}

/// One option inside a [`segmented_radio_group`]: borderless and recessed while unselected,
/// raised on `tab_active` with medium text when checked.
#[must_use]
pub fn segmented_choice(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    checked: bool,
    disabled: bool,
    cx: &App,
) -> Radio {
    let theme = cx.theme();
    Radio::new(id)
        .accessibility_label(label)
        .checked(checked)
        .disabled(disabled)
        .selectable_surface(SurfaceFill::Transparent, checked, disabled, cx)
        .when(!checked, |this| {
            this.border_color(theme.transparent)
                .text_color(theme.muted_foreground)
        })
        .when(checked, |this| {
            this.bg(theme.tab_active)
                .border_color(theme.border)
                .shadow_xs()
                .text_color(theme.foreground)
                .font_weight(gpui::FontWeight::MEDIUM)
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
                    .aria_label("Content format")
                    .axis(Axis::Horizontal)
                    .flex()
                    .children(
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

    struct SegmentedHarness {
        selected: Rc<Cell<usize>>,
    }

    impl Render for SegmentedHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let selected = self.selected.get();
            div().tab_group().child(
                segmented_radio_group("kind-group", "Resource type", cx).children(
                    ["Skill", "Agent", "Command"]
                        .into_iter()
                        .enumerate()
                        .map(|(index, label)| {
                            let chosen = self.selected.clone();
                            segmented_choice(("kind", index), label, selected == index, false, cx)
                                .h_8()
                                .px_3()
                                .on_change(move |_, _, _, _| chosen.set(index))
                                .child(label)
                        }),
                ),
            )
        }
    }

    #[gpui::test]
    fn segmented_choices_render_and_move_selection_with_arrows(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let selected = Rc::new(Cell::new(0));
        let (view, cx) = cx.add_window_view({
            let selected = selected.clone();
            move |_, _| SegmentedHarness { selected }
        });
        let redraw = |cx: &mut gpui::VisualTestContext| {
            view.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        redraw(cx);
        cx.update(|window, _| {
            let skill = rendered_node(window, ("kind", 0usize));
            assert_eq!(skill.role(), Some(Role::RadioButton));
            assert_eq!(skill.selected(), Some(true));
            let agent = rendered_node(window, ("kind", 1usize));
            assert_eq!(agent.selected(), Some(false));
        });
        cx.update(Window::focus_next);
        redraw(cx);
        cx.simulate_keystrokes("right");
        redraw(cx);
        assert_eq!(selected.get(), 1);
    }
}
