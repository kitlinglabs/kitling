//! A settings row: a title and optional description beside (or above) a control, drawn the way
//! Kit's `Settings` page draws a `SettingItem`, for settings outside a `Settings` page.

use gpui::{
    AnyElement, App, Axis, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{ActiveTheme as _, AxisExt as _, StyledExt as _, label::Label, v_flex};

/// A setting row: a title and optional description beside (or above) a
/// control, drawn the way Kit's `Settings` draws a `SettingItem`.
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
    wide_description: bool,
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
            wide_description: false,
            disabled: false,
            field: None,
        }
    }

    /// Set the description shown below the title, default is None.
    #[must_use]
    pub fn description(mut self, description: impl IntoElement) -> Self {
        self.description = Some(description.into_any_element());
        self
    }

    /// Set the description a screen reader announces after the title, default is None.
    #[must_use]
    pub fn accessibility_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessibility_description = Some(description.into());
        self
    }

    /// Set the layout of the row, default is [`Axis::Horizontal`].
    #[must_use]
    pub const fn layout(mut self, layout: Axis) -> Self {
        self.layout = layout;
        self
    }

    /// Let the title and description take every width the field leaves, rather than at most
    /// three fifths of the row, default is `false`. For a description that is one long value,
    /// such as a path, which would otherwise truncate well before the field.
    #[must_use]
    pub const fn wide_description(mut self, wide: bool) -> Self {
        self.wide_description = wide;
        self
    }

    /// Set whether the row is drawn as disabled, default is `false`.
    ///
    /// The control is responsible for ignoring input.
    #[must_use]
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Set the control of the row, default is None.
    #[must_use]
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
        let wide_description = self.wide_description;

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
                            this.flex_1()
                                .min_w_0()
                                .when(!wide_description, gpui::Styled::max_w_3_5)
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
