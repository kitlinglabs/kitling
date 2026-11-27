use crate::{ActiveTheme, Collapsible, h_flex, sidebar::SidebarItem, v_flex};
use gpui::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use gpui_base::TestSupportExt as _;

/// A group of items in the [`super::Sidebar`].
#[derive(Clone)]
pub struct SidebarGroup<E: SidebarItem + 'static> {
    label: SharedString,
    show_label: bool,
    collapsed: bool,
    children: Vec<E>,
}

impl<E: SidebarItem> SidebarGroup<E> {
    /// Create a new [`SidebarGroup`] with the given label.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            show_label: true,
            collapsed: false,
            children: Vec::new(),
        }
    }

    /// Set whether the label is shown as a heading above the items, default is `true`.
    ///
    /// A hidden label still names the group for accessibility clients.
    pub fn show_label(mut self, show_label: bool) -> Self {
        self.show_label = show_label;
        self
    }

    /// Add a child to the sidebar group, the child should implement [`SidebarItem`].
    pub fn child(mut self, child: E) -> Self {
        self.children.push(child);
        self
    }

    /// Add multiple children to the sidebar group.
    ///
    /// See also [`SidebarGroup::child`].
    pub fn children(mut self, children: impl IntoIterator<Item = E>) -> Self {
        self.children.extend(children);
        self
    }
}

impl<E: SidebarItem> Collapsible for SidebarGroup<E> {
    fn is_collapsed(&self) -> bool {
        self.collapsed
    }

    fn collapsed(mut self, collapsed: bool) -> Self {
        self.collapsed = collapsed;
        self
    }
}

impl<E: SidebarItem> SidebarItem for SidebarGroup<E> {
    fn render(
        self,
        id: impl Into<ElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> impl IntoElement {
        let id = id.into();

        v_flex()
            .id(id.clone())
            .test_support()
            .role(Role::Group)
            .aria_label(self.label.clone())
            .relative()
            .when(self.show_label && !self.collapsed, |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .px_2()
                        .rounded(cx.theme().radius)
                        .text_xs()
                        .text_color(cx.theme().sidebar_foreground.opacity(0.7))
                        .h_8()
                        .child(self.label),
                )
            })
            .child(
                div()
                    .gap_2()
                    .flex_col()
                    .children(self.children.into_iter().enumerate().map(|(ix, child)| {
                        child
                            .collapsed(self.collapsed)
                            .render(format!("{}-{}", id, ix), window, cx)
                            .into_any_element()
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sidebar::SidebarMenuItem;
    use gpui::{Context, Element as _, Render, TestAppContext, accesskit};
    use std::{cell::RefCell, rc::Rc};

    struct Probe(Rc<RefCell<Option<(Option<Role>, Option<String>)>>>);

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let element = SidebarGroup::new("Navigation")
                .show_label(false)
                .child(SidebarMenuItem::new("Prompts"))
                .render("group-0", window, cx)
                .into_element();
            let mut node = accesskit::Node::new(Role::Unknown);
            element.write_a11y_info(&mut node);
            *self.0.borrow_mut() = Some((element.a11y_role(), node.label().map(Into::into)));
            element
        }
    }

    #[gpui::test]
    fn a_group_is_named_by_its_label_even_when_hidden(cx: &mut TestAppContext) {
        cx.update(crate::init);
        let facts = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view({
            let facts = facts.clone();
            move |_, _| Probe(facts)
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(
            facts.borrow_mut().take(),
            Some((Some(Role::Group), Some("Navigation".to_owned())))
        );
    }
}
