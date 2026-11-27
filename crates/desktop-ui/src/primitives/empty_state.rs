//! Empty-state presentation for routes without collection content.

use gpui::{
    AnyElement, App, ElementId, IntoElement, RenderOnce, SharedString, StyleRefinement, Styled,
    Window, prelude::*,
};
use gpui_component::{
    StyledExt as _,
    empty::{Empty, EmptyContent, EmptyDescription, EmptyHeader, EmptyTitle},
};

/// An upstream `empty::Empty` with Kitling's route-level title scale, a description, and an
/// optional recovery or creation action. It is announced as one status naming the title
/// and description.
#[derive(gpui::IntoElement)]
pub struct EmptyState {
    id: ElementId,
    title: SharedString,
    description: SharedString,
    action: Option<AnyElement>,
    style: StyleRefinement,
}

impl EmptyState {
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
}

impl Styled for EmptyState {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        Empty::new()
            .id(self.id)
            .accessibility_label(format!("{}. {}", self.title, self.description))
            .header(
                EmptyHeader::new()
                    // Kitling's route-level empty title keeps the heading scale.
                    .title(
                        EmptyTitle::new()
                            .text_2xl()
                            .font_semibold()
                            .child(self.title),
                    )
                    .description(EmptyDescription::new().child(self.description)),
            )
            .when_some(self.action, |this, action| {
                this.content(EmptyContent::new().child(action))
            })
            // Caller refinements intentionally come after all component defaults.
            .refine_style(&self.style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Role, div};

    #[gpui::test]
    fn empty_state_announces_one_status_with_title_and_description(cx: &mut gpui::TestAppContext) {
        struct Harness;
        impl gpui::Render for Harness {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                EmptyState::new("empty", "No prompts yet", "Create one to reuse it.")
                    .action(div().child("Add"))
            }
        }
        cx.update(gpui_component::init);
        let (_, cx) = cx.add_window_view(|_, _| Harness);
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let node = crate::rendered_node(window, "empty");
            assert_eq!(node.role(), Some(Role::Status));
            assert_eq!(
                node.label(),
                Some("No prompts yet. Create one to reuse it.")
            );
        });
    }
}
