//! The desktop's presentation: routes, the shell, feature components, the app keymap, and the
//! scenario registry `kitling-desktop verify` runs.
//!
//! It reads application state (`desktop_app`) and core read models, owns every user-facing
//! word, and never names an adapter: `storage`, `harnesses`, and the desktop's infrastructure
//! are the binary's.

#![allow(clippy::redundant_pub_crate)] // `pub(crate)` documents sibling APIs inside the crate.

pub mod actions;
mod busy_backoff;
pub mod debounce;
pub mod features;
pub mod keymap;
pub mod presenters;
pub mod routes;
pub mod shell;
#[cfg(test)]
mod test_harness;
// Without the feature only the presentation tests and the module's own unit tests use it; the
// feature build (`cargo clippy --features verify`) checks the runner for dead code.
#[cfg(any(test, feature = "test-support", feature = "verify"))]
#[cfg_attr(not(feature = "verify"), allow(dead_code))]
pub mod verify;

#[cfg(test)]
fn app_asset_exists(path: &str) -> bool {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/assets")
        .join(path)
        .is_file()
}

/// Asserts the app asset at `path` is a 24-unit SVG icon painted only in `currentColor`, so it
/// takes the color of the text around it in either theme.
#[cfg(test)]
#[track_caller]
fn assert_theme_aware_icon(path: &str) {
    let full = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/assets")
        .join(path);
    let svg = std::fs::read_to_string(&full)
        .unwrap_or_else(|error| panic!("{path} is not an app asset: {error}"));
    assert!(
        svg.contains("viewBox=\"0 0 24 24\""),
        "{path} is not a 24-unit icon"
    );
    assert!(
        svg.contains("=\"currentColor\""),
        "{path} does not paint in currentColor"
    );
    for attribute in ["fill=\"", "stroke=\""] {
        for value in svg
            .split(attribute)
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
        {
            assert!(
                matches!(value, "none" | "currentColor"),
                "{path} paints in the fixed color {value}"
            );
        }
    }
}
