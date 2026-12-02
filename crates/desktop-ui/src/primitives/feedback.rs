use gpui::{
    App, Div, ElementId, ParentElement as _, Role, SharedString, Stateful, Styled as _, div,
    prelude::*,
};
use gpui_base::{ObservedElement, TestSupportExt as _};
use gpui_component::{
    ActiveTheme as _, Sizable as _,
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex,
    spinner::Spinner,
};

use crate::tokens;

/// The loading surface of a route: an outlined `GroupBox` inside one named status, with a
/// spinner and the message.
pub fn loading_panel(
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    cx: &App,
) -> ObservedElement<Stateful<Div>> {
    let message = message.into();
    // Full width, as the `GroupBox` is, so the wrapper sits where it did.
    div()
        .id(id)
        .test_support()
        .role(Role::Status)
        .aria_label(message.clone())
        .w_full()
        .child(loading_group(message, cx))
}

/// `spinner` inside an observed `Role::ProgressIndicator` named `label`, for work in flight
/// whose words are not shown beside it. The non-growing row is exactly the spinner's size.
pub fn busy_indicator(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    spinner: Spinner,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .role(Role::ProgressIndicator)
        .aria_label(label)
        .flex()
        .flex_none()
        .child(spinner)
}

fn loading_group(message: SharedString, cx: &App) -> GroupBox {
    GroupBox::new()
        .outline()
        .content_style(tokens::panel_content_style(cx.theme()))
        .child(
            h_flex()
                .justify_center()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(Spinner::new().small())
                .child(message),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, Window};

    #[gpui::test]
    fn loading_panel_is_a_named_status(cx: &mut gpui::TestAppContext) {
        struct Harness;
        impl Render for Harness {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                loading_panel("loading", "Loading prompts", cx)
            }
        }
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let node = crate::rendered_node(window, "loading");
            assert_eq!(node.role(), Some(Role::Status));
            assert_eq!(node.label(), Some("Loading prompts"));
        });
    }
}
