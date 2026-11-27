//! Read-only native Harness observation.

use domain::{harness::HarnessId, resource::ResourceKind};

use crate::inventory::HarnessEnvironment;
use crate::runtime::{HarnessRuntimeEvidence, RuntimeProbeLimits, probe_runtime_evidence};
use crate::spec::spec;

/// Whether a native harness supports a capability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapabilitySupport {
    /// The harness does not support the capability.
    Unsupported,
    /// The harness supports the capability.
    Supported,
}

/// Bounded, read-only environment and capability observations for one harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessObservation {
    /// Harness identity represented by the observation.
    pub harness: HarnessId,
    /// Whether a supported configuration/discovery root is present.
    pub available: bool,
    /// Static capabilities of the harness.
    pub capabilities: HarnessCapabilities,
}

/// Capabilities exposed by one native harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HarnessCapabilities {
    /// Whether the harness can inspect native sources without writing them.
    pub read_only_discovery: CapabilitySupport,
    /// Whether the harness supports user-scoped targets.
    pub user_scope: CapabilitySupport,
    /// Whether the harness supports project-scoped targets.
    pub project_scope: CapabilitySupport,
    /// Whether apply/remove use the staged, receipt-constrained transaction workflow.
    pub transactional_delivery: CapabilitySupport,
    /// Whether unknown native files are preserved during a tracked replacement.
    pub preserves_unknown_files: CapabilitySupport,
}

/// Returns whether a harness can represent a resource kind natively.
#[must_use]
pub fn supports_resource_kind(harness: HarnessId, kind: ResourceKind) -> bool {
    spec(harness).supports_kind(kind)
}

/// Returns a bounded read-only observation without executing a harness binary.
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
