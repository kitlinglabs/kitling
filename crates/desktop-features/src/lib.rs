//! The desktop's presentation: routes, the shell, feature components, the app keymap, and the
//! scenario registry `kitling-desktop verify` runs.
//!
//! It reads application state (`desktop_app`) and core read models, owns every user-facing
//! word, and never names an adapter: `storage`, `harnesses`, and the desktop's infrastructure
//! are the binary's.

#![allow(clippy::derive_partial_eq_without_eq)] // Generated GPUI actions cannot derive `Eq`.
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

/// Whether the app bundle embeds `path` (its assets folder, which the binary embeds).
#[cfg(test)]
fn app_asset_exists(path: &str) -> bool {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/assets")
        .join(path)
        .is_file()
}
