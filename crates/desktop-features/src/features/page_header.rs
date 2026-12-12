//! Shared page header for Tag and Project pages: an icon and level-1 heading beside a More
//! actions control, with route-specific lines or banners underneath.

use desktop_ui::primitives::heading::heading;
use desktop_ui::tokens::PAGE_GUTTER;
use gpui::{
    AnyElement, App, ElementId, IntoElement, ParentElement, RenderOnce, Role, SharedString, Window,
    prelude::*, px,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, Icon, StyledExt as _, h_flex, v_flex};

#[derive(IntoElement)]
pub(crate) struct PageHeader {
    id: ElementId,
    aria_label: SharedString,
    title_id: ElementId,
    title: SharedString,
    icon: Icon,
    count: Option<SharedString>,
    action: Option<AnyElement>,
    children: Vec<AnyElement>,
}

impl PageHeader {
    pub(crate) fn new(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        title_id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        icon: Icon,
    ) -> Self {
        Self {
            id: id.into(),
            aria_label: aria_label.into(),
            title_id: title_id.into(),
            title: title.into(),
            icon,
            count: None,
            action: None,
            children: Vec::new(),
        }
    }

    /// How much the page lists, quietly after its name.
    pub(crate) fn count(mut self, count: impl Into<SharedString>) -> Self {
        self.count = Some(count.into());
        self
    }

    pub(crate) fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl ParentElement for PageHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let title = h_flex()
            .gap_2()
            .min_w_0()
            .child(
                self.icon
                    .flex_shrink_0()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                heading(self.title_id, self.title, 1)
                    .min_w_0()
                    .truncate()
                    .text_lg()
                    .font_semibold(),
            )
            .when_some(self.count, |this, count| {
                this.child(
                    gpui::div()
                        .id("page-header-count")
                        .test_support()
                        .role(Role::Label)
                        .aria_label(count.clone())
                        .flex_none()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(count),
                )
            });
        v_flex()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(self.aria_label)
            .w_full()
            .gap_1()
            .px(px(PAGE_GUTTER))
            .pt_3()
            .pb_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(title)
                    .children(self.action),
            )
            .children(self.children)
    }
}
