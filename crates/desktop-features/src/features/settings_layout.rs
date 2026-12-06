//! The settings layout Settings, Evals' setup and Setup share: the filled box of rows a group
//! draws in, its titled form, and the plain title-and-description row.

use desktop_ui::primitives::heading::heading;
use desktop_ui::primitives::setting_row::SettingRow;
use gpui::{
    AnyElement, App, IntoElement, ParentElement, RenderOnce, Role, SharedString, Window, div,
    prelude::*,
};
use gpui_base::TestSupportExt as _;
use gpui_component::{
    group_box::{GroupBox, GroupBoxVariants as _},
    h_flex, v_flex,
};

/// The filled box of rows every Settings group draws in. A page with only one group uses it
/// bare; otherwise [`settings_panel`] adds a heading.
pub(crate) fn settings_group(id: impl Into<SharedString>) -> SettingsGroup {
    SettingsGroup {
        id: id.into(),
        label: None,
        title: None,
        description: None,
        action: None,
        group: GroupBox::new().fill().gap_2().title_style(
            gpui::StyleRefinement::default()
                .px_1()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD),
        ),
    }
}

/// A titled settings group, `settings-section-{title}`: see [`SettingsGroup::titled`].
pub(crate) fn settings_panel(title: &'static str) -> SettingsGroup {
    SettingsGroup::titled(format!("settings-section-{title}"), title)
}

#[derive(IntoElement)]
pub(crate) struct SettingsGroup {
    id: SharedString,
    label: Option<SharedString>,
    title: Option<&'static str>,
    description: Option<AnyElement>,
    action: Option<AnyElement>,
    group: GroupBox,
}

impl SettingsGroup {
    /// A titled settings group: a small, secondary heading just above its box of rows, as native
    /// grouped forms draw it, so the heading never outranks the rows it labels. It is a group
    /// named by its title, with the title as a level 2 heading.
    pub(crate) fn titled(id: impl Into<SharedString>, title: &'static str) -> Self {
        let mut group = settings_group(id).accessibility_label(title);
        group.title = Some(title);
        group
    }

    pub(crate) fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// A line under a titled group's heading, in the body weight.
    pub(crate) fn description(mut self, description: impl IntoElement) -> Self {
        self.description = Some(description.into_any_element());
        self
    }

    /// A control at the end of a titled group's heading.
    pub(crate) fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl ParentElement for SettingsGroup {
    fn extend(&mut self, elements: impl IntoIterator<Item = gpui::AnyElement>) {
        self.group.extend(elements);
    }
}

impl gpui::Styled for SettingsGroup {
    fn style(&mut self) -> &mut gpui::StyleRefinement {
        self.group.style()
    }
}

impl RenderOnce for SettingsGroup {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let group = match self.title {
            Some(title) => {
                let text = v_flex()
                    .gap_0p5()
                    .child(heading("title", title, 2))
                    .when_some(self.description, |this, description| {
                        this.child(
                            div()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .child(description),
                        )
                    });
                self.group.title(match self.action {
                    Some(action) => h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(text)
                        .child(
                            div()
                                .flex_none()
                                .font_weight(gpui::FontWeight::NORMAL)
                                .child(action),
                        )
                        .into_any_element(),
                    None => text.into_any_element(),
                })
            }
            None => self.group,
        };
        div()
            .id(self.id)
            .test_support()
            .when_some(self.label, |this, label| {
                this.role(Role::Group).aria_label(label)
            })
            .w_full()
            .child(group)
    }
}

/// A row with a title and a description, which is also its accessible description.
pub(crate) fn settings_row(
    id: &'static str,
    title: &'static str,
    description: impl Into<SharedString>,
    trailing: impl IntoElement,
) -> SettingRow {
    SettingRow::new(id, title)
        .described(description)
        .field(trailing)
}
