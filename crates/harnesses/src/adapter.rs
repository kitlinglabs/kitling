//! What a Harness supports and which version of it is installed.

use domain::{harness::HarnessId, resource::ResourceKind};

use crate::inventory::HarnessEnvironment;
use crate::runtime::{HarnessRuntimeEvidence, RuntimeProbeLimits, probe_runtime_evidence};
use crate::spec::spec;

#[must_use]
pub fn supports_resource_kind(harness: HarnessId, kind: ResourceKind) -> bool {
    spec(harness).supports_kind(kind)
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
