use anyhow::{Context as _, Result};
use gpui::{Anchor, App};
use gpui_component::{Theme, ThemeRegistry};

const KITLING_THEME_SET: &str = include_str!("theme.json");
const LIGHT_THEME_NAME: &str = "Kitling Light";
const DARK_THEME_NAME: &str = "Kitling Dark";

const fn configure_notification_placement(theme: &mut Theme) {
    theme.notification.placement = Anchor::BottomRight;
}

pub fn install(cx: &mut App) -> Result<()> {
    ThemeRegistry::global_mut(cx)
        .load_themes_from_str(KITLING_THEME_SET)
        .context("failed to register the bundled Kitling themes")?;

    let (light_theme, dark_theme) = {
        let themes = ThemeRegistry::global(cx).themes();
        let light_theme = themes
            .get(LIGHT_THEME_NAME)
            .cloned()
            .context("the bundled Kitling light theme is missing")?;
        let dark_theme = themes
            .get(DARK_THEME_NAME)
            .cloned()
            .context("the bundled Kitling dark theme is missing")?;
        (light_theme, dark_theme)
    };

    let mode = Theme::global(cx).mode;
    // Through `Theme::update`, which keeps the theme's colors, tokens and Base projection in
    // step; `change` then applies the new theme for the current mode.
    Theme::update(cx, |theme| {
        theme.light_theme = light_theme;
        theme.dark_theme = dark_theme;
        configure_notification_placement(theme);
    });
    Theme::change(mode, None, cx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::{ThemeMode, ThemeSet};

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

    fn theme_colors() -> Result<Vec<(String, serde_json::Value)>> {
        let mut theme_set: serde_json::Value = serde_json::from_str(KITLING_THEME_SET)?;
        let themes = theme_set["themes"].as_array_mut().context("themes")?;
        Ok(themes
            .iter_mut()
            .map(|theme| (theme["name"].to_string(), theme["colors"].take()))
            .collect())
    }

    #[test]
    fn the_bundled_themes_are_a_light_and_dark_pair_with_every_role() -> Result<()> {
        let theme_set: ThemeSet = serde_json::from_str(KITLING_THEME_SET)?;
        let themes = theme_set
            .themes
            .iter()
            .map(|theme| (theme.name.as_ref(), theme.mode))
            .collect::<Vec<_>>();
        assert_eq!(
            themes,
            [
                (LIGHT_THEME_NAME, ThemeMode::Light),
                (DARK_THEME_NAME, ThemeMode::Dark)
            ]
        );
        for (name, colors) in theme_colors()? {
            for role in REQUIRED_THEME_ROLES {
                assert!(colors.get(role).is_some(), "{name} is missing {role}");
            }
        }
        Ok(())
    }

    fn luminance(rgb: [f32; 3]) -> f32 {
        let channel = |value: f32| {
            let value = value / 255.;
            if value <= 0.039_28 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.0722f32.mul_add(
            channel(rgb[2]),
            0.7152f32.mul_add(channel(rgb[1]), 0.2126 * channel(rgb[0])),
        )
    }

    fn rgb(hex: &str) -> [f32; 3] {
        let channel = |at: usize| {
            f32::from(
                u8::from_str_radix(&hex[at..at + 2], 16)
                    .unwrap_or_else(|error| panic!("{hex} is not a hex color: {error}")),
            )
        };
        [channel(1), channel(3), channel(5)]
    }

    #[test]
    fn destructive_button_label_meets_aa_contrast() -> Result<()> {
        for (name, colors) in theme_colors()? {
            let color = |key: &str| colors[key].as_str().map(rgb).context(key.to_owned());
            let danger = color("danger.background")?;
            let panel = color("group_box.background")?;
            let tint: Vec<f32> = danger
                .iter()
                .zip(panel)
                .map(|(danger, panel)| danger.mul_add(0.1, panel * 0.9))
                .collect();
            let (label, fill) = (luminance(danger), luminance([tint[0], tint[1], tint[2]]));
            let ratio = (label.max(fill) + 0.05) / (label.min(fill) + 0.05);
            assert!(
                ratio >= 4.5,
                "{name}: destructive label contrast {ratio:.2}:1"
            );
        }
        Ok(())
    }

    fn rgba(hex: &str) -> [f32; 4] {
        let rgb = rgb(hex);
        let alpha = if hex.len() >= 9 {
            f32::from(
                u8::from_str_radix(&hex[7..9], 16)
                    .unwrap_or_else(|error| panic!("{hex} alpha is not hex: {error}")),
            ) / 255.
        } else {
            1.
        };
        [rgb[0], rgb[1], rgb[2], alpha]
    }

    fn blend(fg: [f32; 4], bg: [f32; 3]) -> [f32; 3] {
        let a = fg[3];
        [
            fg[0].mul_add(a, bg[0] * (1. - a)),
            fg[1].mul_add(a, bg[1] * (1. - a)),
            fg[2].mul_add(a, bg[2] * (1. - a)),
        ]
    }

    #[test]
    fn ui_component_boundaries_meet_3_to_1_contrast() -> Result<()> {
        for (name, colors) in theme_colors()? {
            for boundary in ["input.border", "switch.background"] {
                let fg = colors[boundary]
                    .as_str()
                    .map(rgba)
                    .context(boundary.to_owned())?;
                for surface in [
                    "background",
                    "list.background",
                    "popover.background",
                    "group_box.background",
                ] {
                    let bg = colors[surface]
                        .as_str()
                        .map(rgb)
                        .context(surface.to_owned())?;
                    let over = luminance(blend(fg, bg));
                    let under = luminance(bg);
                    let ratio = (over.max(under) + 0.05) / (over.min(under) + 0.05);
                    assert!(
                        ratio >= 3.0,
                        "{name}: {boundary} on {surface} contrast {ratio:.2}:1 (< 3.0:1)"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn modal_controls_and_segmented_tabs_meet_contrast_and_elevation() -> Result<()> {
        for (name, colors) in theme_colors()? {
            let color = |key: &str| colors[key].as_str().map(rgb).context(key.to_owned());
            for (fg_key, bg_key) in [
                ("button.secondary.foreground", "button.secondary.background"),
                ("button.danger.foreground", "button.danger.background"),
                ("button.danger.foreground", "button.danger.hover.background"),
                (
                    "button.danger.foreground",
                    "button.danger.active.background",
                ),
                ("danger.foreground", "danger.background"),
                ("danger.foreground", "danger.hover.background"),
                ("danger.foreground", "danger.active.background"),
                ("tab.foreground", "tab_bar.segmented.background"),
                ("tab.active.foreground", "tab.active.background"),
            ] {
                let (fg, bg) = (luminance(color(fg_key)?), luminance(color(bg_key)?));
                let ratio = (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05);
                assert!(
                    ratio >= 4.5,
                    "{name}: {fg_key} on {bg_key} contrast {ratio:.2}:1 (< 4.5:1)"
                );
            }
            let track = luminance(color("tab_bar.segmented.background")?);
            let active = luminance(color("tab.active.background")?);
            assert!(
                active > track,
                "{name}: tab.active.background ({active:.4}) must lift above tab_bar.segmented.background ({track:.4})"
            );
        }
        Ok(())
    }

    #[test]
    fn sidebar_foreground_and_muted_ink_meet_aa_contrast_across_backdrops() -> Result<()> {
        // Simulated macOS `NSVisualEffectMaterial::Sidebar` backdrops: solid fallback,
        // bare wallpaper / neutral glass, and worst-case opposing window behind the sidebar.
        let backdrops = |is_dark: bool| -> [([f32; 3], bool); 3] {
            if is_dark {
                [
                    ([29., 28., 27.], true),
                    ([90., 69., 37.], false),
                    ([102., 102., 102.], false),
                ]
            } else {
                [
                    ([245., 244., 242.], true),
                    ([205., 202., 198.], false),
                    ([185., 185., 185.], false),
                ]
            }
        };
        for (name, colors) in theme_colors()? {
            let is_dark = name.contains("Dark");
            let sidebar = colors["sidebar.background"]
                .as_str()
                .map(rgb)
                .context("sidebar.background")?;
            let fg = colors["sidebar.foreground"]
                .as_str()
                .map(rgb)
                .context("sidebar.foreground")?;
            let pill_fill = colors["sidebar.accent.background"]
                .as_str()
                .map(rgba)
                .context("sidebar.accent.background")?;
            let pill_label = colors["sidebar.accent.foreground"]
                .as_str()
                .map(rgb)
                .context("sidebar.accent.foreground")?;
            let scrim_alpha = if is_dark {
                crate::tokens::DARK_NATIVE_SCRIM_ALPHA
            } else {
                crate::tokens::LIGHT_NATIVE_SCRIM_ALPHA
            };
            let muted_ink = [fg[0], fg[1], fg[2], 0.72];

            for (backdrop, is_solid) in backdrops(is_dark) {
                let surface = if is_solid {
                    sidebar
                } else {
                    blend([sidebar[0], sidebar[1], sidebar[2], scrim_alpha], backdrop)
                };
                let surface_lum = luminance(surface);
                let primary_lum = luminance(fg);
                let primary_ratio =
                    (primary_lum.max(surface_lum) + 0.05) / (primary_lum.min(surface_lum) + 0.05);
                assert!(
                    primary_ratio >= 4.5,
                    "{name}: sidebar primary contrast {primary_ratio:.2}:1 (< 4.5:1)"
                );

                let muted_lum = luminance(blend(muted_ink, surface));
                let muted_ratio =
                    (muted_lum.max(surface_lum) + 0.05) / (muted_lum.min(surface_lum) + 0.05);
                assert!(
                    muted_ratio >= 4.5,
                    "{name}: sidebar muted ink contrast {muted_ratio:.2}:1 (< 4.5:1)"
                );

                let pill = blend(pill_fill, surface);
                let pill_lum = luminance(pill);
                let accent_lum = luminance(pill_label);
                let accent_ratio =
                    (accent_lum.max(pill_lum) + 0.05) / (accent_lum.min(pill_lum) + 0.05);
                assert!(
                    accent_ratio >= 4.5,
                    "{name}: sidebar active pill contrast {accent_ratio:.2}:1 (< 4.5:1)"
                );
            }
        }
        Ok(())
    }
}
