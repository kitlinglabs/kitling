//! Harness brand assets and appearance-aware icon rendering.

use domain::harness::HarnessId;
use gpui::{AnyElement, Pixels, img, prelude::*, px};
use gpui_component::Icon;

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
        HarnessId::Antigravity => "harnesses/antigravity.svg",
        HarnessId::Omp => "harnesses/omp.svg",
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
        | HarnessId::Omp
        | HarnessId::Copilot
        | HarnessId::Cline
        | HarnessId::Kiro
        | HarnessId::Amp
        | HarnessId::Custom(_) => true,
        HarnessId::Codex | HarnessId::Cursor => is_dark,
        HarnessId::ClaudeCode
        | HarnessId::DeepSeek
        | HarnessId::Gemini
        | HarnessId::Antigravity => false,
    }
}

/// Kept: gpui-component ships no third-party brand marks.
#[must_use]
pub fn icon(harness: HarnessId, is_dark: bool) -> AnyElement {
    icon_with_size(harness, is_dark, px(16.))
}

#[must_use]
pub fn icon_with_size(harness: HarnessId, is_dark: bool, size: Pixels) -> AnyElement {
    let path = icon_path_for_appearance(harness, is_dark);
    if uses_foreground_color(harness, is_dark) {
        return Icon::empty().path(path).size(size).into_any_element();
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
    fn every_built_in_harness_has_its_own_mark_in_both_appearances() {
        for harness in HarnessId::BUILT_IN {
            for is_dark in [false, true] {
                let path = icon_path_for_appearance(harness, is_dark);
                assert_ne!(path, CUSTOM_ICON_PATH, "{harness:?} has its own mark");
                assert!(
                    crate::app_asset_exists(path),
                    "{path} is in the app's assets"
                );
            }
            if !matches!(harness, HarnessId::Codex | HarnessId::Cursor) {
                assert_eq!(
                    icon_path_for_appearance(harness, true),
                    icon_path_for_appearance(harness, false),
                    "{harness:?}"
                );
            }
        }
    }

    /// `apps/desktop/brand/harnesses.json`: every built-in harness, its name, kinds and mark, for
    /// kitling.app (its `sync:kitling` copies the file and each mark). It is rebuilt here from
    /// the specs and the marks, so a harness added or changed fails this test until the file is
    /// regenerated: `KITLING_UPDATE_GOLDEN=1 cargo test -p desktop-features harness_manifest`.
    #[test]
    fn harness_manifest_matches_the_specs_and_marks() {
        let catalog = runtime::harness_catalog::current();
        let harnesses: Vec<_> = HarnessId::BUILT_IN
            .into_iter()
            .map(|harness| {
                let kinds: Vec<_> = catalog
                    .harnesses
                    .iter()
                    .find(|entry| entry.harness == harness)
                    .map_or_default(|entry| {
                        entry.kinds.iter().map(|kind| kind.wire_value()).collect()
                    });
                serde_json::json!({
                    "id": harness.wire_value(),
                    "name": runtime::harness_catalog::display_name(harness),
                    "installUrl": runtime::harness_catalog::install_url(harness),
                    "kinds": kinds,
                    "skillsOnly": harness.is_skills_only(),
                    // The site fills a monochrome mark with its text colour, as dark mode does.
                    "mark": {
                        "path": format!("apps/desktop/assets/{}", icon_path_for_appearance(harness, true)),
                        "monochrome": uses_foreground_color(harness, true),
                    },
                })
            })
            .collect();
        let expected = serde_json::json!({
            "regenerate": "KITLING_UPDATE_GOLDEN=1 cargo test -p desktop-features harness_manifest",
            "harnesses": harnesses,
        });
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../apps/desktop/brand/harnesses.json");
        if std::env::var_os("KITLING_UPDATE_GOLDEN").is_some() {
            let text = serde_json::to_string_pretty(&expected)
                .unwrap_or_else(|error| panic!("manifest: {error}"));
            std::fs::write(&path, text + "\n")
                .unwrap_or_else(|error| panic!("write {}: {error}", path.display()));
            return;
        }
        let written: serde_json::Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(|| panic!("{} is missing or not JSON", path.display()));
        assert_eq!(
            written,
            expected,
            "{} is stale: KITLING_UPDATE_GOLDEN=1 cargo test -p desktop-features harness_manifest",
            path.display()
        );
    }
}
