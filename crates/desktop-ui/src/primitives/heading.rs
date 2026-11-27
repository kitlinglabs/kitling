//! A visible heading that assistive technology can name.

use gpui::{Div, ElementId, Role, SharedString, Stateful, div, prelude::*};
use gpui_base::{ObservedElement, TestSupportExt as _};

/// A level `level` heading that shows `label` and is named by it.
///
/// `AccessKit` never names a heading from what it contains, so a heading that only draws its text
/// is read as an empty heading. This one sets the name and draws the same text. Style it as the
/// page needs; add no other children.
#[must_use]
pub fn heading(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    level: usize,
) -> ObservedElement<Stateful<Div>> {
    let label = label.into();
    div()
        .id(id)
        .test_support()
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(label.clone())
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, Window};

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
                .child(heading("page-title", "Sources", 1).text_xl())
                .child(heading("section-title", "Your sources", 2))
        }
    }

    /// Each heading has its role and its shown text as its name, in the test observation and in
    /// the accessibility tree a screen reader receives, at its level.
    #[gpui::test]
    fn a_heading_is_named_by_its_text_at_its_level(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Page);
        cx.update(|window, cx| {
            window.force_a11y_active_for_tests(true);
            window.draw(cx).clear(cx);
        });
        let (page, section) = cx.update(|window, _| {
            (
                crate::rendered_node(window, "page-title"),
                crate::rendered_node(window, "section-title"),
            )
        });
        assert_eq!(page.role(), Some(Role::Heading));
        assert_eq!(page.label(), Some("Sources"));
        assert_eq!(section.role(), Some(Role::Heading));
        assert_eq!(section.label(), Some("Your sources"));
        let mut headings = cx.update(|window, _| {
            let tree = window
                .last_a11y_tree()
                .unwrap_or_else(|| panic!("no accessibility tree was built"));
            tree.nodes
                .iter()
                .filter(|(_, node)| node.role() == Role::Heading)
                .map(|(_, node)| (node.label().map(str::to_owned), node.level()))
                .collect::<Vec<_>>()
        });
        headings.sort();
        assert_eq!(
            headings,
            [
                (Some("Sources".to_owned()), Some(1)),
                (Some("Your sources".to_owned()), Some(2)),
            ]
        );
    }
}
