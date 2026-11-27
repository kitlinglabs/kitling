//! Loads user-defined Harness specs into the process Harness registry at startup.
//!
//! A user adds a Harness by dropping a spec file into the Kitling support folder
//! (`~/Library/Application Support/Kitling/harnesses/<name>.toml` on macOS) whose `id` uses the
//! `custom:` namespace, for example `id = "custom:my-harness"`. Every valid file becomes a
//! Harness next to the built-ins; an invalid file is logged, shown as a warning in
//! Settings > Harnesses, and otherwise ignored, so a bad spec never keeps Kitling from starting.

use std::path::{Path, PathBuf};

use harnesses::spec::registry::HarnessRegistry;

/// Folder, below the Kitling support directory, that holds user Harness specs.
const HARNESS_SPEC_DIRECTORY: &str = "harnesses";

/// Builds the registry from the built-ins plus the user spec folder and installs it.
///
/// Call once, before any Harness environment is resolved.
pub(crate) fn install_harness_registry() -> &'static HarnessRegistry {
    let registry = user_spec_directory().map_or_else(HarnessRegistry::built_in_only, |directory| {
        load_logged(&directory)
    });
    registry.install()
}

fn load_logged(directory: &Path) -> HarnessRegistry {
    let registry = HarnessRegistry::load(directory);
    for rejected in registry.rejected() {
        tracing::warn!(error = %rejected, "custom Harness spec was skipped");
    }
    let custom = registry
        .harnesses()
        .filter(|harness| !harness.is_built_in())
        .count();
    tracing::info!(custom, "Harness registry loaded");
    registry
}

fn user_spec_directory() -> Option<PathBuf> {
    runtime::preferences::support_directory()
        .map(|directory| directory.join(HARNESS_SPEC_DIRECTORY))
}

#[cfg(test)]
mod tests {
    use super::load_logged;

    #[test]
    fn an_invalid_user_spec_is_reported_without_failing_the_load() {
        let directory = tempfile::tempdir().unwrap_or_else(|error| panic!("temp dir: {error}"));
        std::fs::write(directory.path().join("broken.toml"), "id = [")
            .unwrap_or_else(|error| panic!("write spec: {error}"));

        let registry = load_logged(directory.path());

        assert_eq!(registry.rejected().len(), 1);
        assert!(
            registry
                .harnesses()
                .all(domain::harness::HarnessId::is_built_in)
        );
    }
}
