//! Harness brand assets and appearance-aware icon rendering.

use domain::harness::HarnessId;
use gpui::{AnyElement, Pixels, img, prelude::*, px};
use gpui_component::Icon;

/// Monochrome fallback shown for any Harness without a shipped brand asset.
pub const CUSTOM_ICON_PATH: &str = "harnesses/custom.svg";

#[must_use]
pub const fn icon_path(harness: HarnessId) -> &'static str {
    match harness {
        HarnessId::ClaudeCode => "harnesses/claude-code.svg",
        HarnessId::Codex => "harnesses/codex.svg",
        HarnessId::Cursor => "harnesses/cursor.svg",
        HarnessId::OpenCode => "harnesses/opencode.svg",
        HarnessId::DeepSeek => "harnesses/deepseek.svg",
        HarnessId::Pi => "harnesses/pi.svg",
        HarnessId::Gemini => "harnesses/gemini.svg",
        HarnessId::Copilot => "harnesses/copilot.svg",
        HarnessId::Cline => "harnesses/cline.svg",
        HarnessId::Kiro => "harnesses/kiro.svg",
        HarnessId::Amp => "harnesses/amp.svg",
        HarnessId::Custom(_) => CUSTOM_ICON_PATH,
    }
}

const fn icon_path_for_appearance(harness: HarnessId, is_dark: bool) -> &'static str {
    if is_dark {
        match harness {
            HarnessId::Codex => "harnesses/codex-dark.svg",
            HarnessId::Cursor => "harnesses/cursor-dark.svg",
            _ => icon_path(harness),
        }
    } else {
        icon_path(harness)
    }
}

const fn uses_foreground_color(harness: HarnessId, is_dark: bool) -> bool {
    match harness {
        HarnessId::OpenCode
        | HarnessId::Pi
        | HarnessId::Copilot
        | HarnessId::Cline
        | HarnessId::Kiro
        | HarnessId::Amp
        | HarnessId::Custom(_) => true,
        HarnessId::Codex | HarnessId::Cursor => is_dark,
        HarnessId::ClaudeCode | HarnessId::DeepSeek | HarnessId::Gemini => false,
    }
}

/// Kept: gpui-component ships no third-party brand marks.
#[must_use]
pub fn icon(harness: HarnessId, is_dark: bool) -> AnyElement {
    icon_with_size(harness, is_dark, px(16.))
}

/// [`icon`] at a larger size, for brand moments such as setup.
#[must_use]
pub fn icon_with_size(harness: HarnessId, is_dark: bool, size: Pixels) -> AnyElement {
    let path = icon_path_for_appearance(harness, is_dark);
    if uses_foreground_color(harness, is_dark) {
        return Icon::new(Icon::default().path(path))
            .size(size)
            .into_any_element();
    }

    img(path).size(size).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_harnesses_use_the_monochrome_fallback_icon() {
        let custom = HarnessId::user_defined("custom:icon-test")
            .unwrap_or_else(|error| panic!("custom harness id: {error}"));
        assert_eq!(icon_path(custom), CUSTOM_ICON_PATH);
        assert_eq!(icon_path_for_appearance(custom, true), CUSTOM_ICON_PATH);
        assert!(uses_foreground_color(custom, false));
    }

    #[test]
    fn codex_and_cursor_use_foreground_colored_assets_in_dark_mode() {
        assert_eq!(
            icon_path_for_appearance(HarnessId::Codex, true),
            "harnesses/codex-dark.svg"
        );
        assert_eq!(
            icon_path_for_appearance(HarnessId::Cursor, true),
            "harnesses/cursor-dark.svg"
        );
        assert_eq!(
            icon_path_for_appearance(HarnessId::Codex, false),
            "harnesses/codex.svg"
        );
        assert_eq!(
            icon_path_for_appearance(HarnessId::Cursor, false),
            "harnesses/cursor.svg"
        );

        let codex = include_str!("../../../../apps/desktop/assets/harnesses/codex-dark.svg");
        let cursor = include_str!("../../../../apps/desktop/assets/harnesses/cursor-dark.svg");
        assert!(codex.contains("<title>OpenAI</title>"));
        assert!(cursor.contains("<title>Cursor</title>"));
        assert!(codex.contains("fill=\"currentColor\""));
        assert!(cursor.contains("fill=\"currentColor\""));
    }

    #[test]
    fn other_harness_brand_assets_are_stable_across_appearances() {
        for harness in [
            HarnessId::ClaudeCode,
            HarnessId::OpenCode,
            HarnessId::DeepSeek,
            HarnessId::Pi,
        ] {
            assert_eq!(
                icon_path_for_appearance(harness, true),
                icon_path_for_appearance(harness, false)
            );
        }
    }
}
