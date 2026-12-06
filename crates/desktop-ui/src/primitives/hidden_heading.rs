//! A heading that only assistive technology perceives.

use gpui::{ElementId, Role, SharedString, div, prelude::*, px};
use gpui_base::TestSupportExt as _;

/// A level 1 heading named `title`, for a page that draws no title of its own.
///
/// Screen readers find the page by it. Put it inside the page's main region.
pub fn hidden_page_heading(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
) -> impl IntoElement {
    hidden_heading(id, title, 1)
}

/// A level `level` heading named `title` that paints nothing, for a section whose visible title
/// is something else for a while (a field while it is edited).
///
/// It is an empty 1 px box out of the layout flow, at its parent's top-left corner: it paints
/// nothing and moves nothing.
pub fn hidden_heading(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    level: usize,
) -> impl IntoElement {
    div()
        .id(id)
        .test_support()
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(title.into())
        .absolute()
        .top_0()
        .left_0()
        .size(px(1.))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, Window};

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
                .id("page")
                .test_support()
                .size_full()
                .flex()
                .flex_col()
                .child(hidden_page_heading("page-heading", "Prompts"))
                .child(div().id("first").test_support().h(px(20.)).w_full())
        }
    }

    #[gpui::test]
    fn the_heading_is_named_and_takes_no_room(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Page);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let (heading, first) = cx.update(|window, _| {
            (
                crate::rendered_node(window, "page-heading"),
                crate::rendered_node(window, "first"),
            )
        });
        assert_eq!(heading.role(), Some(Role::Heading));
        assert_eq!(heading.label(), Some("Prompts"));
        assert!(heading.visible());
        assert_eq!(heading.bounds().size, gpui::size(px(1.), px(1.)));
        assert_eq!(
            first.bounds().origin,
            heading.bounds().origin,
            "out of the flow"
        );
    }
}
