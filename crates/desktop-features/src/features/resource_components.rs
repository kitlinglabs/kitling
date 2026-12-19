//! Resource-specific visual compositions and resource/filter icon rendering.

use domain::resource::ResourceKind;
use gpui::{App, SharedString, div, prelude::*};
use gpui_component::{ActiveTheme as _, Icon, IconName, IconNamed, tooltip::Tooltip};

const SKILL_ICON_PATH: &str = "ui/sparkles.svg";
const COMMAND_ICON_PATH: &str = "ui/command.svg";
const AGENT_ICON_PATH: &str = "ui/bot.svg";
pub(crate) const OFF_ICON_PATH: &str = "ui/toggle-left.svg";

pub(crate) fn off_icon() -> Icon {
    Icon::empty().path(OFF_ICON_PATH)
}

pub(crate) const POWER_ICON_PATH: &str = "ui/power.svg";

pub(crate) fn power_icon() -> Icon {
    Icon::empty().path(POWER_ICON_PATH)
}

pub(crate) const TAG_ICON_PATH: &str = "ui/tag.svg";

pub(crate) fn tag_icon() -> Icon {
    Icon::empty().path(TAG_ICON_PATH)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResourceKindIcon(ResourceKind);

#[must_use]
pub const fn resource_kind_icon(kind: ResourceKind) -> ResourceKindIcon {
    ResourceKindIcon(kind)
}

impl IconNamed for ResourceKindIcon {
    fn path(self) -> SharedString {
        match self.0 {
            ResourceKind::Skill => SKILL_ICON_PATH.into(),
            ResourceKind::Agent => AGENT_ICON_PATH.into(),
            ResourceKind::Command => COMMAND_ICON_PATH.into(),
            ResourceKind::Instruction => IconName::BookOpen.path(),
        }
    }
}

#[must_use]
pub const fn kind_label(kind: ResourceKind) -> &'static str {
    match kind {
        ResourceKind::Skill => "Skill",
        ResourceKind::Agent => "Agent",
        ResourceKind::Command => "Command",
        ResourceKind::Instruction => "Instruction",
    }
}

pub fn kind_tile(
    id: impl Into<gpui::ElementId>,
    kind: ResourceKind,
    selected: bool,
    cx: &App,
) -> impl gpui::IntoElement {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size_8()
        .flex_none()
        .rounded_lg()
        .bg(cx.theme().muted)
        .text_color(if selected {
            cx.theme().accent_foreground
        } else {
            cx.theme().muted_foreground
        })
        .tooltip(move |window, cx| Tooltip::new(kind_label(kind)).build(window, cx))
        .child(Icon::new(resource_kind_icon(kind)).size_4())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_kind_icons_are_app_assets_painted_in_the_text_color() {
        // Instructions use gpui-component's own book icon, not an app asset.
        for kind in [
            ResourceKind::Skill,
            ResourceKind::Agent,
            ResourceKind::Command,
        ] {
            crate::assert_theme_aware_icon(&resource_kind_icon(kind).path());
        }
        crate::assert_theme_aware_icon(OFF_ICON_PATH);
    }
}
