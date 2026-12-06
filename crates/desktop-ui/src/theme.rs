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
}
