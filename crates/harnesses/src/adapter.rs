//! Read-only native Harness observation.

use domain::{harness::HarnessId, resource::ResourceKind};

use crate::inventory::HarnessEnvironment;
use crate::runtime::{HarnessRuntimeEvidence, RuntimeProbeLimits, probe_runtime_evidence};
use crate::spec::spec;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilitySupport {
    Unsupported,
    Supported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessObservation {
    pub harness: HarnessId,
    pub available: bool,
    pub capabilities: HarnessCapabilities,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessCapabilities {
    pub read_only_discovery: CapabilitySupport,
    pub user_scope: CapabilitySupport,
    pub project_scope: CapabilitySupport,
    pub transactional_delivery: CapabilitySupport,
    pub preserves_unknown_files: CapabilitySupport,
}

#[must_use]
pub fn supports_resource_kind(harness: HarnessId, kind: ResourceKind) -> bool {
    spec(harness).supports_kind(kind)
}

#[must_use]
pub fn observe(harness: HarnessId, environment: &HarnessEnvironment) -> HarnessObservation {
    let spec = spec(harness);
    let support = |supported: bool| {
        if supported {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::Unsupported
        }
    };
    HarnessObservation {
        harness,
        available: spec.user_configuration_exists(environment),
        capabilities: HarnessCapabilities {
            read_only_discovery: CapabilitySupport::Supported,
            user_scope: support(!spec.user.targets.is_empty()),
            project_scope: support(!spec.project.layouts.is_empty()),
            transactional_delivery: CapabilitySupport::Supported,
            preserves_unknown_files: CapabilitySupport::Supported,
        },
    }
}

/// Performs the spec-approved normal-refresh runtime observation.
///
/// Only the inert runtime metadata the Harness spec declares may turn a normal refresh into
/// a runtime metadata probe; a Harness without any is reported as not probed. No native
/// executable, configuration script, plugin, or hook is invoked.
#[must_use]
pub fn observe_runtime_catalog(
    harness: HarnessId,
    environment: &HarnessEnvironment,
    limits: RuntimeProbeLimits,
) -> HarnessRuntimeEvidence {
    let specs = crate::spec::runtime_probe_specs(harness);
    if specs.is_empty() {
        return HarnessRuntimeEvidence::NotProbed;
    }
    HarnessRuntimeEvidence::Probed(probe_runtime_evidence(
        harness,
        environment.configuration_root(harness),
        &specs,
        limits,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn observation_reports_configuration_availability() {
        let home = tempdir().unwrap_or_else(|error| panic!("temporary home: {error}"));
        let environment = HarnessEnvironment::for_home(home.path());
        assert!(!observe(HarnessId::Cursor, &environment).available);

        std::fs::create_dir_all(home.path().join(".cursor"))
            .unwrap_or_else(|error| panic!("cursor root: {error}"));
        let observation = observe(HarnessId::Cursor, &environment);

        assert_eq!(observation.harness, HarnessId::Cursor);
        assert!(observation.available);
    }
}
