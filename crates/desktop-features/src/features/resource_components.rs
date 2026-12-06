//! Resource-specific visual compositions and resource/filter icon rendering.

use domain::resource::ResourceKind;
use gpui::{App, SharedString, div, prelude::*};
use gpui_component::{ActiveTheme as _, Icon, IconName, IconNamed};

const SKILL_ICON_PATH: &str = "ui/graduation-cap.svg";
const COMMAND_ICON_PATH: &str = "ui/command.svg";
const AGENT_ICON_PATH: &str = "ui/user-cog.svg";
pub(crate) const HARNESS_ICON_PATH: &str = "ui/app-window.svg";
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

pub fn kind_tile(kind: ResourceKind, selected: bool, cx: &App) -> impl gpui::IntoElement {
    div()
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
        .child(Icon::new(resource_kind_icon(kind)).size_4())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_kind_svgs_are_embedded_and_theme_aware() {
        assert!(crate::app_asset_exists(SKILL_ICON_PATH));
        assert!(crate::app_asset_exists(COMMAND_ICON_PATH));
        assert!(crate::app_asset_exists(POWER_ICON_PATH));

        let svg_result = std::str::from_utf8(include_bytes!(
            "../../../../apps/desktop/assets/ui/graduation-cap.svg"
        ));
        assert!(svg_result.is_ok(), "skill icon should be valid UTF-8 SVG");
        let svg = svg_result.unwrap_or_default();

        assert!(svg.contains("viewBox=\"0 0 24 24\""));
        assert!(svg.contains("stroke=\"currentColor\""));
        assert!(svg.contains("lucide-graduation-cap"));
    }
}
