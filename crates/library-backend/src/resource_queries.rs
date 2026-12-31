//! Read-model projection and authority-row decoding for the `SQLite` backend.

use engine::{
    ids::LibraryId,
    read_models::{HarnessObservationSummary, HarnessVersionSummary, LibraryStatusReadModel},
};
use harnesses::{
    configuration::HarnessConfiguration,
    inventory::{HarnessEnvironment, discover_targets, supported_harnesses},
    runtime::HarnessRuntimeEvidence,
};
use storage::library_store::LibraryReadModel;

use crate::project_changes::ProjectChanges;

pub(crate) fn compact_read_model(
    library: &LibraryId,
    generation: engine::ids::Generation,
    indexed_model: LibraryReadModel,
    harness_environment: &HarnessEnvironment,
    harness_configuration: &HarnessConfiguration,
    runtime_evidence: &[(domain::harness::HarnessId, HarnessRuntimeEvidence)],
    project_changes: &ProjectChanges,
) -> LibraryStatusReadModel {
    let mut projects = indexed_model.projects;
    for project in &mut projects {
        project.changes_to_commit = project_changes.of(project);
    }
    let targets = available_targets(&projects, harness_environment);
    LibraryStatusReadModel {
        library_id: library.clone(),
        generation,
        resource_count: indexed_model.resource_count,
        attention_count: indexed_model.attention_count,
        attention_names: indexed_model.attention_names,
        attention_resource_count: indexed_model.attention_resource_count,
        attention_resource: indexed_model.attention_resource,
        awaiting_delivery_count: indexed_model.awaiting_delivery_count,
        installed_target_count: indexed_model.installed_target_count,
        projects,
        global_instructions: indexed_model.global_instructions,
        harnesses: supported_harnesses()
            .into_iter()
            .map(|harness| {
                let active = harness_configuration.is_active(harness, harness_environment);
                HarnessObservationSummary {
                    harness,
                    detected: harness_environment.is_installed(harness),
                    runtime_version: runtime_version(
                        active
                            .then(|| {
                                runtime_evidence
                                    .iter()
                                    .find(|(observed, _)| *observed == harness)
                                    .map(|(_, evidence)| evidence)
                            })
                            .flatten(),
                    ),
                }
            })
            .collect(),
        active_operation_count: 0,
        recovery_operations: indexed_model.recovery_operations,
        targets,
        running_operations: indexed_model.running_operations,
        tags: indexed_model.tags,
        untagged_count: indexed_model.untagged_count,
    }
}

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

fn runtime_version(evidence: Option<&HarnessRuntimeEvidence>) -> HarnessVersionSummary {
    let Some(HarnessRuntimeEvidence::Probed(report)) = evidence else {
        return HarnessVersionSummary::NotProbed;
    };
    match &report.version {
        harnesses::runtime::RuntimeVersionEvidence::Observed { version, .. } => {
            HarnessVersionSummary::Observed(version.clone())
        }
        harnesses::runtime::RuntimeVersionEvidence::Unknown { reason } => {
            HarnessVersionSummary::Unknown(reason.code().to_owned())
        }
        harnesses::runtime::RuntimeVersionEvidence::Unavailable { reason } => {
            HarnessVersionSummary::Unavailable(reason.code().to_owned())
        }
    }
}
