//! Read-model projection and authority-row decoding for the `SQLite` backend.

use engine::{
    ids::LibraryId,
    read_models::{
        CapabilityAvailability, HarnessCapabilityEvidenceSummary, HarnessCapabilitySummary,
        HarnessObservationSummary, HarnessRuntimeEvidenceSummary, HarnessVersionSummary,
        LibraryStatusReadModel,
    },
};
use harnesses::{
    adapter::{CapabilitySupport, observe},
    configuration::HarnessConfiguration,
    inventory::{HarnessEnvironment, discover_targets, supported_harnesses},
    runtime::HarnessRuntimeEvidence,
};
use storage::library_store::LibraryReadModel;

/// `projects` with the committed files in each available Project's agent folders that differ
/// from git, read-only, one `git status` per Project.
fn with_changes_to_commit(
    mut projects: Vec<engine::read_models::ProjectSummary>,
) -> Vec<engine::read_models::ProjectSummary> {
    for project in &mut projects {
        if !project.folder.is_present() {
            continue;
        }
        let catalog = [domain::library::Project {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            resource_ids: Vec::new(),
        }];
        let folders = harnesses::discovery::project_discovery_watch_roots_for_harnesses(
            &catalog,
            supported_harnesses(),
        );
        project.changes_to_commit = harnesses::project_ownership::changes_to_commit(
            std::path::Path::new(&project.path),
            &folders,
        );
    }
    projects
}

pub(crate) fn compact_read_model(
    library: &LibraryId,
    generation: engine::ids::Generation,
    indexed_model: LibraryReadModel,
    harness_environment: &HarnessEnvironment,
    harness_configuration: &HarnessConfiguration,
    runtime_evidence: &[(domain::harness::HarnessId, HarnessRuntimeEvidence)],
) -> LibraryStatusReadModel {
    let targets = available_targets(&indexed_model.projects, harness_environment);
    LibraryStatusReadModel {
        library_id: library.clone(),
        generation,
        resource_count: indexed_model.resource_count,
        attention_count: indexed_model.attention_count,
        attention_names: indexed_model.attention_names,
        attention_resource_count: indexed_model.attention_resource_count,
        awaiting_delivery_count: indexed_model.awaiting_delivery_count,
        installed_target_count: indexed_model.installed_target_count,
        projects: with_changes_to_commit(indexed_model.projects),
        global_instructions: indexed_model.global_instructions,
        harnesses: supported_harnesses()
            .into_iter()
            .map(|harness| {
                let observation = observe(harness, harness_environment);
                let active =
                    harness_configuration.is_active(observation.harness, harness_environment);
                let runtime = runtime_evidence_summary(
                    active
                        .then(|| {
                            runtime_evidence
                                .iter()
                                .find(|(harness, _)| *harness == observation.harness)
                                .map(|(_, evidence)| evidence)
                        })
                        .flatten(),
                );
                HarnessObservationSummary {
                    harness: observation.harness,
                    detected: observation.available,
                    runtime_version: runtime.version.clone(),
                    runtime_evidence: runtime,
                    capabilities: HarnessCapabilitySummary {
                        read_only_discovery: capability_availability(
                            observation.capabilities.read_only_discovery,
                        ),
                        user_scope: capability_availability(observation.capabilities.user_scope),
                        project_scope: capability_availability(
                            observation.capabilities.project_scope,
                        ),
                        transactional_delivery: capability_availability(
                            observation.capabilities.transactional_delivery,
                        ),
                        preserves_unknown_files: capability_availability(
                            observation.capabilities.preserves_unknown_files,
                        ),
                    },
                }
            })
            .collect(),
        active_operation_count: 0,
        recovery_operations: indexed_model.recovery_operations,
        targets,
        running_operations: indexed_model.running_operations,
        tags: indexed_model.tags,
        untagged_count: indexed_model.untagged_count,
        auto_sync_notice_count: indexed_model.auto_sync_notice_count,
    }
}

/// The Targets an install can write to now: the available user and Project Targets.
fn available_targets(
    projects: &[engine::read_models::ProjectSummary],
    harness_environment: &HarnessEnvironment,
) -> Vec<domain::installation::HarnessTarget> {
    let projects = projects
        .iter()
        .filter(|project| project.folder.is_present())
        .map(|project| domain::library::Project {
            id: project.id.clone(),
            name: project.name.clone(),
            path: project.path.clone(),
            resource_ids: Vec::new(),
        })
        .collect::<Vec<_>>();
    discover_targets(&projects, harness_environment)
        .into_iter()
        .filter(|target| target.available)
        .collect()
}

fn runtime_evidence_summary(
    evidence: Option<&HarnessRuntimeEvidence>,
) -> HarnessRuntimeEvidenceSummary {
    let Some(HarnessRuntimeEvidence::Probed(report)) = evidence else {
        return HarnessRuntimeEvidenceSummary {
            version: HarnessVersionSummary::NotProbed,
            capabilities: HarnessCapabilityEvidenceSummary::NotProbed,
            files_inspected: 0,
            bytes_inspected: 0,
            truncated: false,
        };
    };
    let version = match &report.version {
        harnesses::runtime::RuntimeVersionEvidence::Observed { version, .. } => {
            HarnessVersionSummary::Observed(version.clone())
        }
        harnesses::runtime::RuntimeVersionEvidence::Unknown { reason } => {
            HarnessVersionSummary::Unknown(reason.code().to_owned())
        }
        harnesses::runtime::RuntimeVersionEvidence::Unavailable { reason } => {
            HarnessVersionSummary::Unavailable(reason.code().to_owned())
        }
    };
    let capabilities = match &report.capabilities {
        harnesses::runtime::RuntimeCapabilitiesEvidence::Observed(entries) => {
            HarnessCapabilityEvidenceSummary::Observed(
                entries.iter().map(|entry| entry.name.clone()).collect(),
            )
        }
        harnesses::runtime::RuntimeCapabilitiesEvidence::Unknown { reason } => {
            HarnessCapabilityEvidenceSummary::Unknown(reason.code().to_owned())
        }
        harnesses::runtime::RuntimeCapabilitiesEvidence::Unavailable { reason } => {
            HarnessCapabilityEvidenceSummary::Unavailable(reason.code().to_owned())
        }
    };
    HarnessRuntimeEvidenceSummary {
        version,
        capabilities,
        files_inspected: report.files_inspected,
        bytes_inspected: report.bytes_inspected,
        truncated: report.truncated,
    }
}

const fn capability_availability(capability: CapabilitySupport) -> CapabilityAvailability {
    match capability {
        CapabilitySupport::Unsupported => CapabilityAvailability::Unsupported,
        CapabilitySupport::Supported => CapabilityAvailability::Supported,
    }
}
