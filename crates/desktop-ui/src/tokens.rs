//! Semantic layout and interaction tokens for the Kitling component layer.
//!
//! Colors remain owned by the active `theme.json` theme. This module only
//! names stable geometry and provides small recipes that accept semantic theme
//! colors from the caller.

use gpui::{Pixels, StyleRefinement, Styled as _, px};
use gpui_component::Theme;

/// Two-line rows of the list view: the name and one muted description line.
pub const RESOURCE_ROW_HEIGHT: f32 = 52.;
/// One-line rows of the compact list view.
pub const RESOURCE_COMPACT_ROW_HEIGHT: f32 = 36.;
pub const RESOURCE_GRID_COLUMNS_U16: u16 = 3;
pub const RESOURCE_GRID_COLUMNS: usize = RESOURCE_GRID_COLUMNS_U16 as usize;
pub const RESOURCE_GRID_ROW_HEIGHT: f32 = 132.;
pub const RESOURCE_GRID_CARD_HEIGHT: f32 = 116.;
/// The window's top row: the titlebar strips and the toolbars that take their place.
pub const WINDOW_TOOLBAR_HEIGHT: f32 = 44.;
/// A pane header meets the window's top edge, so it is as tall as the titlebar.
pub const RESOURCE_PANEL_HEADER_HEIGHT: f32 = WINDOW_TOOLBAR_HEIGHT;
pub const RESOURCE_LIST_MIN_WIDTH: f32 = 180.;
pub const RESOURCE_LIST_MAX_WIDTH: f32 = 520.;

/// Canonical presentation measurements for the desktop sidebar and titlebar.
///
/// Keep these values beside the semantic spacing and control tokens so every
/// component reads geometry from one source of truth.
pub const SIDEBAR_EXPANDED_WIDTH: f32 = 272.;
/// Width below which the Library enters its automatic compact layout.
pub const LIBRARY_COMPACT_WIDTH: f32 = 760.;
pub const SIDEBAR_ROW_HEIGHT: f32 = 36.;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SidebarMeasurements {
    pub expanded_width: f32,
    pub offcanvas_width: f32,
    /// Gap between controls of one titlebar group, such as Back and Forward.
    pub titlebar_control_gap: f32,
    /// Gap between titlebar groups, such as the sidebar toggle and the history controls.
    pub titlebar_group_gap: f32,
}

pub const SIDEBAR_MEASUREMENTS: SidebarMeasurements = SidebarMeasurements {
    expanded_width: SIDEBAR_EXPANDED_WIDTH,
    offcanvas_width: 0.,
    titlebar_control_gap: 6.,
    titlebar_group_gap: 12.,
};

impl SidebarMeasurements {
    #[must_use]
    pub const fn width(self, collapsed: bool) -> Pixels {
        px(if collapsed {
            self.offcanvas_width
        } else {
            self.expanded_width
        })
    }

    #[must_use]
    pub const fn titlebar_control_gap_pixels(self) -> Pixels {
        px(self.titlebar_control_gap)
    }

    #[must_use]
    pub const fn titlebar_group_gap_pixels(self) -> Pixels {
        px(self.titlebar_group_gap)
    }
}

/// Kitling panel geometry for a `gpui_component::group_box::GroupBox` content area.
#[must_use]
pub fn panel_content_style(theme: &Theme) -> StyleRefinement {
    StyleRefinement::default()
        .gap_3()
        .p(px(20.))
        .rounded(theme.radius_lg)
}

#[cfg(test)]
const REQUIRED_THEME_ROLES: &[&str] = &[
    "background",
    "foreground",
    "border",
    "muted.background",
    "muted.foreground",
    "ring",
    "selection.background",
    "sidebar.background",
    "sidebar.accent.background",
    "sidebar.accent.foreground",
    "primary.background",
    "danger.background",
    "info.background",
    "success.background",
    "warning.background",
    "chart.1",
    "chart.2",
    "chart.3",
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::error::Error;

    const THEME_SET: &str = include_str!("theme.json");

    #[test]
    fn bundled_light_and_dark_themes_expose_component_roles() -> Result<(), Box<dyn Error>> {
        let root: Value = serde_json::from_str(THEME_SET)?;
        let themes = root["themes"].as_array().ok_or("theme array")?;
        assert_eq!(themes.len(), 2);

        for mode in ["light", "dark"] {
            let colors = themes
                .iter()
                .find(|theme| theme["mode"] == mode)
                .and_then(|theme| theme["colors"].as_object())
                .ok_or("theme colors")?;
            for role in REQUIRED_THEME_ROLES {
                assert!(colors.contains_key(*role), "{mode} theme is missing {role}");
            }
        }
        Ok(())
    }
}
