//! Error-state presentation for a route whose first read failed.

use gpui::{
    AnyElement, App, ElementId, IntoElement, RenderOnce, Role, SharedString, StyleRefinement,
    Styled, Window, prelude::*,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, StyledExt as _,
    empty::{
        Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyMedia, EmptyMediaVariant,
        EmptyTitle,
    },
};

/// A read that failed with nothing to show, shaped and centred like an
/// [`EmptyState`](super::empty_state::EmptyState).
///
/// A muted warning icon sits over the title, one line of cause, and an optional retry. It is
/// announced as one alert naming the title and description.
///
/// It is deliberately calm, never danger-red: a failed read loses nothing. Destructive or
/// blocking failures keep their danger styling elsewhere.
#[derive(gpui::IntoElement)]
pub struct ErrorState {
    id: ElementId,
    title: SharedString,
    description: SharedString,
    action: Option<AnyElement>,
    style: StyleRefinement,
}

impl ErrorState {
    pub fn new(
        id: impl Into<ElementId>,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            action: None,
            style: StyleRefinement::default(),
        }
    }

    #[must_use]
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }

    fn label(&self) -> SharedString {
        if self.description.is_empty() {
            self.title.clone()
        } else {
            format!("{}. {}", self.title, self.description).into()
        }
    }
}

impl Styled for ErrorState {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for ErrorState {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = self.label();
        let title_id = SharedString::from(format!("{}-title", self.id));
        let muted = cx.theme().muted_foreground;
        let empty = Empty::new()
            .header(
                EmptyHeader::new()
                    .media(
                        EmptyMedia::new()
                            .with_variant(EmptyMediaVariant::Icon)
                            .text_color(muted)
                            .child(Icon::new(IconName::TriangleAlert)),
                    )
                    .title(
                        EmptyTitle::new()
                            .text_lg()
                            .font_semibold()
                            .child(super::heading::heading(title_id, self.title, 2)),
                    )
                    .when(!self.description.is_empty(), |header| {
                        header.description(EmptyDescription::new().child(self.description))
                    }),
            )
            .when_some(self.action, |this, action| {
                this.content(EmptyContent::new().child(action))
            });
        // Caller refinements intentionally come after all component defaults.
        super::empty_state::announced_empty(self.id, Role::Alert, label, &self.style, empty)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::div;

    struct Harness {
        description: &'static str,
    }

    impl gpui::Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            ErrorState::new("error", "Couldn’t load usage", self.description)
                .action(div().child("Try again"))
        }
    }

    #[gpui::test]
    fn error_state_announces_one_alert_with_title_and_description(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        for (description, label) in [
            (
                "Nothing in your Library changed.",
                "Couldn’t load usage. Nothing in your Library changed.",
            ),
            ("", "Couldn’t load usage"),
        ] {
            let (_, cx) = cx.add_window_view(|_, _| Harness { description });
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                let node = crate::rendered_node(window, "error");
                assert_eq!(node.role(), Some(Role::Alert));
                assert_eq!(node.label(), Some(label));
            });
        }
    }
}
