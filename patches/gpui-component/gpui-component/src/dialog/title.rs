use gpui::{
    AnyElement, App, IntoElement, ParentElement, RenderOnce, StyleRefinement, Styled, Window,
    relative,
};
use gpui_base::DialogTitle as BaseDialogTitle;

use crate::StyledExt as _;

/// Title element for a dialog header.
#[derive(IntoElement)]
pub struct DialogTitle {
    base: BaseDialogTitle,
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl DialogTitle {
    pub fn new() -> Self {
        Self {
            base: BaseDialogTitle::new(),
            style: StyleRefinement::default(),
            children: vec![],
        }
    }

    /// Exposes the title to assistive technology as the dialog's level 2
    /// heading named `label`; see [`BaseDialogTitle::accessibility_label`].
    pub fn accessibility_label(mut self, label: impl Into<gpui::SharedString>) -> Self {
        self.base = self.base.accessibility_label(label);
        self
    }
}

impl ParentElement for DialogTitle {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Styled for DialogTitle {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for DialogTitle {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        self.base
            .text_base()
            .font_semibold()
            .line_height(relative(1.25))
            .refine_style(&self.style)
            .children(self.children)
    }
}
