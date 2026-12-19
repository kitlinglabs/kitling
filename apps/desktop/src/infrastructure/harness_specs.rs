//! Loads user-defined Harness specs into the process Harness registry at startup.
//!
//! An invalid file is logged and otherwise ignored, so a bad spec never keeps Kitling from
//! starting. The folder is read once, so a later change takes effect when Kitling restarts.

use std::path::Path;

use harnesses::spec::registry::HarnessRegistry;

pub(crate) fn install_harness_registry() -> &'static HarnessRegistry {
    let registry = runtime::custom_harness::spec_directory()
        .map_or_else(HarnessRegistry::built_in_only, |directory| {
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
