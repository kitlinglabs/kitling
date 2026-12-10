//! The Harness catalog read model, filled from the live Harness registry, custom specs
//! included. Callers outside the core read Harness names and capabilities here, never from the
//! `harnesses` adapter.

use domain::harness::HarnessId;
use domain::resource::ResourceKind;
use engine::harness_catalog::{HarnessCatalog, HarnessCatalogEntry, RejectedHarnessSpec};
use harnesses::spec::{SpecError, registry::HarnessRegistry};

#[must_use]
pub fn current() -> HarnessCatalog {
    let registry = HarnessRegistry::current();
    HarnessCatalog {
        harnesses: registry
            .harnesses()
            .zip(registry.specs())
            .map(|(harness, spec)| HarnessCatalogEntry {
                harness,
                display_name: display_name(harness),
                install_url: install_url(harness),
                kinds: spec.kinds.clone(),
                shared_skill_folder: harnesses::inventory::shared_skill_folder(harness),
            })
            .collect(),
        rejected: registry.rejected().iter().map(rejected).collect(),
    }
}

#[must_use]
pub fn display_name(harness: HarnessId) -> &'static str {
    harnesses::spec::display_name(harness)
}

#[must_use]
pub fn install_url(harness: HarnessId) -> Option<&'static str> {
    harnesses::spec::install_url(harness)
}

/// What a person types in `harness` to run the delivered Skill `slug` by hand, `plugin` being
/// Kitling's plugin name; `None` when its model alone chooses Skills.
#[must_use]
pub fn skill_command(harness: HarnessId, slug: &str, plugin: &str) -> Option<String> {
    harnesses::spec::skill_command(harness, slug, plugin)
}

#[must_use]
pub fn harnesses() -> Vec<HarnessId> {
    harnesses::inventory::supported_harnesses()
}

#[must_use]
pub fn supports_kind(harness: HarnessId, kind: ResourceKind) -> bool {
    harnesses::adapter::supports_resource_kind(harness, kind)
}

#[must_use]
pub fn supports_usage(harness: HarnessId) -> bool {
    !harnesses::spec::spec(harness).usage.is_empty()
}

fn rejected(error: &SpecError) -> RejectedHarnessSpec {
    match error {
        SpecError::Io { path, .. } => RejectedHarnessSpec::Unreadable { path: path.clone() },
        SpecError::Parse { origin, message } => RejectedHarnessSpec::Parse {
            origin: origin.clone(),
            message: message.clone(),
        },
        SpecError::Invalid { id, message } => RejectedHarnessSpec::Invalid {
            id: id.clone(),
            message: message.clone(),
        },
        SpecError::DuplicateId(id) => RejectedHarnessSpec::DuplicateId(id.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_lists_every_built_in_harness_with_its_name_and_kinds() {
        let catalog = current();
        assert_eq!(
            catalog
                .ids()
                .take(HarnessId::BUILT_IN.len())
                .collect::<Vec<_>>(),
            HarnessId::BUILT_IN
        );
        for entry in &catalog.harnesses {
            assert_eq!(entry.display_name, display_name(entry.harness));
            for kind in &entry.kinds {
                assert!(supports_kind(entry.harness, *kind));
            }
        }
    }
}
