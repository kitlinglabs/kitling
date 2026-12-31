use gpui::{
    AnyElement, App, ElementId, IntoElement, RenderOnce, Role, SharedString, StyleRefinement,
    Styled, Window, div, prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, StyledExt as _, h_flex, v_flex};

/// A banner over a page's content: a title, an optional body line, and its actions at the end,
/// wrapping under the words when the row is too narrow.
///
/// It is a status (a polite live region) named "{title}. {body}", so the change it reports is
/// announced when it appears; its actions are buttons the caller supplies, each its own Tab
/// stop.
#[derive(IntoElement)]
pub struct Notice {
    id: ElementId,
    title: SharedString,
    body: Option<SharedString>,
    leading: Option<AnyElement>,
    actions: Vec<AnyElement>,
    slim: bool,
    style: StyleRefinement,
}

impl Notice {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            body: None,
            leading: None,
            actions: Vec::new(),
            slim: false,
            style: StyleRefinement::default(),
        }
    }

    /// The line under the title, in muted text.
    #[must_use]
    pub fn body(mut self, body: impl Into<SharedString>) -> Self {
        self.body = Some(body.into());
        self
    }

    /// One line for a page's header: the body follows the title in the same row, wrapping
    /// under it only when the page is narrow, on the muted surface without a border.
    #[must_use]
    pub const fn slim(mut self) -> Self {
        self.slim = true;
        self
    }

    /// A small mark before the words, such as a spinner while the work it reports runs.
    #[must_use]
    pub fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// An action at the notice's end, after any added before it.
    #[must_use]
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    /// Actions at the notice's end, after any added before them.
    #[must_use]
    pub fn actions(mut self, actions: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.actions
            .extend(actions.into_iter().map(IntoElement::into_any_element));
        self
    }
}

impl Styled for Notice {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for Notice {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let label: SharedString = self.body.as_ref().map_or_else(
            || self.title.clone(),
            |body| format!("{}. {body}", self.title).into(),
        );
        let slim = self.slim;
        let words = if slim {
            h_flex().flex_wrap().gap_x_2()
        } else {
            v_flex().gap_0p5()
        }
        .flex_1()
        .min_w_0()
        .child(div().text_sm().font_medium().child(self.title))
        .when_some(self.body, |this, body| {
            this.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(body),
            )
        });
        h_flex()
            .id(self.id)
            .test_support()
            .role(Role::Status)
            .aria_label(label)
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_3()
            .px_3()
            .map(|this| {
                if slim {
                    this.py_1()
                } else {
                    this.py_2().border_1().border_color(cx.theme().border)
                }
            })
            .rounded_lg()
            .bg(cx.theme().secondary)
            .refine_style(&self.style)
            .child(match self.leading {
                Some(leading) => h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .gap_2()
                    .child(div().pt_0p5().child(leading))
                    .child(words)
                    .into_any_element(),
                None => words.into_any_element(),
            })
            .when(!self.actions.is_empty(), |this| {
                this.child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .gap_2()
                        .children(self.actions),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{press, rendered_node};
    use gpui::{Context, Render, TestAppContext};
    use gpui_component::button::Button;
    use std::{cell::Cell, rc::Rc};

    struct Harness {
        resumed: Rc<Cell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let resumed = self.resumed.clone();
            div().tab_group().child(
                Notice::new("follow-banner", "Updates paused")
                    .body("You paused updates from this source.")
                    .action(
                        Button::new("follow-banner-resume")
                            .label("Resume updates")
                            .on_click(move |_, _, _| resumed.set(resumed.get() + 1)),
                    ),
            )
        }
    }

    #[gpui::test]
    fn a_notice_is_a_named_status_whose_action_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let resumed = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let resumed = resumed.clone();
            move |_, _| Harness { resumed }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        let (notice, action) = cx.update(|window, _| {
            (
                rendered_node(window, "follow-banner"),
                rendered_node(window, "follow-banner-resume"),
            )
        });
        assert_eq!(notice.role(), Some(Role::Status));
        assert_eq!(
            notice.label(),
            Some("Updates paused. You paused updates from this source.")
        );
        assert_eq!(action.role(), Some(Role::Button));
        assert_eq!(action.focused(), Some(true));
        press(cx, "enter");
        assert_eq!(resumed.get(), 1);
    }
}
