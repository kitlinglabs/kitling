use gpui::{
    AnyElement, App, Axis, ElementId, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, Role, SharedString, StatefulInteractiveElement as _, StyleRefinement, Styled,
    Window, div, prelude::FluentBuilder as _,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    ActiveTheme as _, AxisExt as _, StyledExt as _, h_flex, label::Label, v_flex,
};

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
    title_hidden: bool,
    disabled: bool,
    leading: Option<AnyElement>,
    accessibility_label: Option<SharedString>,
    field: Option<AnyElement>,
}

impl SettingRow {
    pub fn new(id: impl Into<ElementId>, title: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            style: StyleRefinement::default(),
            title: title.into(),
            description: None,
            accessibility_description: None,
            layout: Axis::Horizontal,
            wide_description: false,
            title_hidden: false,
            disabled: false,
            leading: None,
            accessibility_label: None,
            field: None,
        }
    }

    #[must_use]
    pub fn description(mut self, description: impl IntoElement) -> Self {
        self.description = Some(description.into_any_element());
        self
    }

    #[must_use]
    pub fn accessibility_description(mut self, description: impl Into<SharedString>) -> Self {
        self.accessibility_description = Some(description.into());
        self
    }

    /// A plain-text description, which is also the row's accessible description.
    #[must_use]
    pub fn described(self, description: impl Into<SharedString>) -> Self {
        let description = description.into();
        self.description(description.clone())
            .accessibility_description(description)
    }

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

    /// Leave the title to the row's accessible name only, default is `false`: for the one row
    /// of a section whose heading already shows the same word.
    #[must_use]
    pub const fn title_hidden(mut self, hidden: bool) -> Self {
        self.title_hidden = hidden;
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

    /// A picture before the title (a harness mark, an icon), vertically centred on the text.
    #[must_use]
    pub fn leading(mut self, leading: impl IntoElement) -> Self {
        self.leading = Some(leading.into_any_element());
        self
    }

    /// The row's accessible name when the title alone would mislead, as a title with a status
    /// mark does; default is the title.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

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
        let title_hidden = self.title_hidden;

        div()
            .id(self.id)
            .test_support()
            .role(Role::Group)
            .aria_label(
                self.accessibility_label
                    .unwrap_or_else(|| self.title.clone()),
            )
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
            .child({
                // With a picture leading the row, the text takes the width the field leaves.
                let capped = !wide_description && self.leading.is_none();
                let text = v_flex()
                    .map(|this| {
                        if layout.is_horizontal() {
                            // `min_w_0` lets the description shrink and wrap instead of
                            // pushing the field past the row's right edge.
                            this.flex_1()
                                .min_w_0()
                                .when(capped, gpui::Styled::max_w_3_5)
                        } else {
                            this.w_full()
                        }
                    })
                    .when(!title_hidden, |this| {
                        this.child(Label::new(self.title).text_sm())
                    })
                    .when_some(self.description, |this, description| {
                        this.child(
                            div()
                                .size_full()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(description),
                        )
                    });
                match self.leading {
                    Some(leading) => h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .child(div().flex_none().child(leading))
                        .child(text)
                        .into_any_element(),
                    None => text.into_any_element(),
                }
            })
            .when_some(self.field, |this, field| {
                this.child(div().id("field").flex_shrink_0().child(field))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{press, rendered_node};
    use gpui::{Context, Render, TestAppContext};
    use gpui_component::{IconName, button::Button};
    use std::{cell::Cell, rc::Rc};

    struct Harness {
        clicks: Rc<Cell<usize>>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let clicks = self.clicks.clone();
            div().tab_group().child(
                SettingRow::new("source-row", "✓ anthropics/skills")
                    .leading(gpui_component::Icon::new(IconName::Globe))
                    .accessibility_label("anthropics/skills, up to date")
                    .described("Checked 5m ago")
                    .field(
                        Button::new("source-check")
                            .label("Check")
                            .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
                    ),
            )
        }
    }

    #[gpui::test]
    fn a_led_row_is_a_named_group_whose_field_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let clicks = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view({
            let clicks = clicks.clone();
            move |_, _| Harness { clicks }
        });
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.focus_next(cx);
            window.draw(cx).clear(cx);
        });
        let (row, field) = cx.update(|window, _| {
            (
                rendered_node(window, "source-row"),
                rendered_node(window, "source-check"),
            )
        });
        assert_eq!(row.role(), Some(Role::Group));
        assert_eq!(row.label(), Some("anthropics/skills, up to date"));
        assert_eq!(row.description(), Some("Checked 5m ago"));
        assert_eq!(field.role(), Some(Role::Button));
        assert_eq!(field.focused(), Some(true));
        press(cx, "enter");
        assert_eq!(clicks.get(), 1);
    }
}
