//! The selection look every list row shares.

use gpui::{App, ElementId, Role, SharedString, Stateful, div, prelude::*, px};
use gpui_base::{ObservedElement, TestSupportExt as _};
use gpui_component::ActiveTheme as _;

use crate::tokens::LIST_SELECTION_EDGE_WIDTH;

/// A list box option named `label`, drawn selected or not.
///
/// When `selected` it has the active fill with a brand-coloured edge at its start; otherwise
/// hover and press fills. The list keeps keyboard focus and
/// moves the selection, so a row is not a Tab stop; callers add the click handler, the
/// layout, and the content.
pub fn list_row_selection(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    cx: &App,
) -> ObservedElement<Stateful<gpui::Div>> {
    let theme = cx.theme();
    div()
        .id(id)
        .test_support()
        .role(Role::ListBoxOption)
        .aria_label(label)
        .aria_selected(selected)
        .relative()
        .cursor_pointer()
        .when(selected, |this| {
            this.bg(theme.list_active).child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(LIST_SELECTION_EDGE_WIDTH))
                    .bg(theme.list_active_border),
            )
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme.list_hover))
                .active(|style| style.bg(theme.secondary_active))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rendered_node;
    use gpui::{Context, IntoElement, Render, TestAppContext, Window};
    use gpui_component::button::Button;

    struct Harness {
        selected: usize,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .tab_group()
                .children(
                    ["Alpha", "Beta"]
                        .into_iter()
                        .enumerate()
                        .map(|(index, name)| {
                            list_row_selection(("row", index), name, self.selected == index, cx)
                                .h(px(36.))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected = index;
                                    cx.notify();
                                }))
                                .child(name)
                        }),
                )
                .child(Button::new("after").label("After"))
        }
    }

    /// Rows are options named by their label with their selection exposed; a click selects one,
    /// and Tab passes over them to the next control.
    #[gpui::test]
    fn rows_are_named_options_that_tab_passes_over(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness { selected: 0 });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        let (alpha, beta, after) = cx.update(|window, _| {
            (
                rendered_node(window, ("row", 0usize)),
                rendered_node(window, ("row", 1usize)),
                rendered_node(window, "after"),
            )
        });
        assert_eq!(alpha.role(), Some(Role::ListBoxOption));
        assert_eq!(alpha.label(), Some("Alpha"));
        assert_eq!(alpha.selected(), Some(true));
        assert_eq!(beta.selected(), Some(false));
        assert_eq!(after.focused(), Some(true));

        cx.simulate_click(beta.bounds().center(), gpui::Modifiers::none());
        let beta = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            rendered_node(window, ("row", 1usize))
        });
        assert_eq!(beta.selected(), Some(true));
    }
}
