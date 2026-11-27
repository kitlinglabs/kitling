//! Library fixtures shared by desktop tests.

use serde_json::json;
use std::path::Path;

/// Writes an empty current-schema Library into `root`.
///
/// # Panics
///
/// Panics when the fixture Library cannot be written.
pub fn write_current_schema_library(root: &Path) {
    std::fs::write(
        root.join("state.json"),
        serde_json::to_vec(&json!({
            "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION,
            "resources": [],
            "projects": [],
            "targets": [],
            "installations": [],
            "history": [],
            "harnesses": []
        }))
        .unwrap_or_else(|error| panic!("serialize current-schema fixture: {error}")),
    )
    .unwrap_or_else(|error| panic!("current-schema fixture: {error}"));
}
