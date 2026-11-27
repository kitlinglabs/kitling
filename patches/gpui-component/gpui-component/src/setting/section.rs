use gpui::{
    AnyElement, App, Axis, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled,
    Window, div, prelude::FluentBuilder as _,
};

use gpui_base::TestSupportExt as _;

use crate::{
    ActiveTheme as _, AxisExt as _, StyledExt as _,
    group_box::{GroupBox, GroupBoxVariant, GroupBoxVariants},
    label::Label,
    v_flex,
};

/// A titled group of setting rows, drawn the way [`super::Settings`] draws a
/// [`super::SettingGroup`].
///
/// Use it to lay out settings outside a [`super::Settings`] page, with rows
/// whose controls the application renders and owns. It is exposed to
/// accessibility clients as a group named by its title, with the title as a
/// level 2 heading.
#[derive(IntoElement)]
pub struct SettingSection {
    id: ElementId,
    style: StyleRefinement,
    variant: GroupBoxVariant,
    title: Option<SharedString>,
    description: Option<SharedString>,
    children: Vec<AnyElement>,
}

impl SettingSection {
    /// Create a new setting section.
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            variant: GroupBoxVariant::default(),
            title: None,
            description: None,
            children: Vec::new(),
        }
    }

    /// Set the title of the section, default is None.
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Set the description shown below the title, default is None.
    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }
}

impl GroupBoxVariants for SettingSection {
    fn with_variant(mut self, variant: GroupBoxVariant) -> Self {
        self.variant = variant;
        self
    }
}

impl ParentElement for SettingSection {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl Styled for SettingSection {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl SettingSection {
    fn group_box(self, cx: &App) -> GroupBox {
        GroupBox::new()
            .id(self.id)
            .with_variant(self.variant)
            .when_some(self.title.clone(), |this, title| {
                this.accessibility_label(title.clone()).title(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .id("title")
                                .role(Role::Heading)
                                .aria_level(2)
                                .aria_label(title.clone())
                                .child(title),
                        )
                        .when_some(self.description, |this, description| {
                            this.child(
                                Label::new(description)
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground),
                            )
                        }),
                )
            })
            .gap_4()
            .children(self.children)
            .refine_style(&self.style)
    }
}

impl RenderOnce for SettingSection {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        self.group_box(cx)
    }
}

/// A setting row: a title and optional description beside (or above) a
/// control, drawn the way [`super::Settings`] draws a [`super::SettingItem`].
///
/// It is exposed to accessibility clients as a group named by its title.
#[derive(IntoElement)]
pub struct SettingRow {
    id: ElementId,
    style: StyleRefinement,
    title: SharedString,
    description: Option<AnyElement>,
    accessibility_description: Option<SharedString>,
    layout: Axis,
    disabled: bool,
    field: Option<AnyElement>,
}

impl SettingRow {
    /// Create a new setting row with a title.
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            title: title.into(),
            description: None,
            accessibility_description: None,
            layout: Axis::Horizontal,
            disabled: false,
            field: None,
        }
    }

    /// Set the description shown below the title, default is None.
    pub fn description(mut self, description: impl IntoElement) -> Self {
        self.description = Some(description.into_any_element());
        self
    }

    /// Set the description a screen reader announces after the title, default is None.
    pub fn accessibility_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessibility_description = Some(description.into());
        self
    }

    /// Set the layout of the row, default is [`Axis::Horizontal`].
    pub fn layout(mut self, layout: Axis) -> Self {
        self.layout = layout;
        self
    }

    /// Set whether the row is drawn as disabled, default is `false`.
    ///
    /// The control is responsible for ignoring input.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Set the control of the row, default is None.
    pub fn field(mut self, field: impl IntoElement) -> Self {
        self.field = Some(field.into_any_element());
        self
    }
}

impl Styled for SettingRow {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl RenderOnce for SettingRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let layout = self.layout;

        div()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(self.title.clone())
            .when_some(self.accessibility_description, |this, description| {
                this.aria_description(description)
            })
            .w_full()
            .when(self.disabled, |this| this.opacity(0.5))
            .map(|this| {
                if layout.is_horizontal() {
                    this.h_flex().justify_between().items_center()
                } else {
                    this.v_flex()
                }
            })
            .gap_3()
            .refine_style(&self.style)
            .child(
                v_flex()
                    .map(|this| {
                        if layout.is_horizontal() {
                            // `min_w_0` lets the description shrink and wrap instead of
                            // pushing the field past the row's right edge.
                            this.flex_1().min_w_0().max_w_3_5()
                        } else {
                            this.w_full()
                        }
                    })
                    .child(Label::new(self.title).text_sm())
                    .when_some(self.description, |this, description| {
                        this.child(
                            div()
                                .size_full()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(description),
                        )
                    }),
            )
            .when_some(self.field, |this, field| {
                this.child(div().id("field").flex_shrink_0().child(field))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Element as _, TestAppContext, accesskit};

    #[gpui::test]
    fn sections_and_rows_are_named_groups(cx: &mut TestAppContext) {
        let window = cx.add_empty_window();
        window.update(|window, cx| {
            crate::init(cx);
            let section = SettingSection::new("theme")
                .title("Theme")
                .description("Follow macOS or keep a fixed appearance.")
                .group_box(cx)
                .render(window, cx)
                .into_element();
            let mut node = accesskit::Node::new(Role::Unknown);
            section.write_a11y_info(&mut node);
            assert_eq!(section.a11y_role(), Some(Role::Group));
            assert_eq!(node.label(), Some("Theme"));

            let row = SettingRow::new("theme-row", "Application theme")
                .description("Light")
                .accessibility_description("Light")
                .field(div())
                .render(window, cx)
                .into_element();
            let mut node = accesskit::Node::new(Role::Unknown);
            row.write_a11y_info(&mut node);
            assert_eq!(row.a11y_role(), Some(Role::Group));
            assert_eq!(node.label(), Some("Application theme"));
            assert_eq!(node.description(), Some("Light"));
        });
    }
}
