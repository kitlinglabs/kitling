//! Create-time Harness delivery, run inside the serialized write that created the Resource.

use super::LaneRuntime;
use super::harness_reconciliation::{
    ReadAnswer, automatic_reconciliation_targets, reconciliation_resource_detail,
};
use super::writes::execute_library_mutation;
use crate::outcomes::{CreatedResourceDelivery, DeliveryOutcome, LibraryMutationUpdate};
use crate::reconciliation_request::HarnessReconciliationRequest;
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, installation::HarnessTarget};
use engine::target_application::LinkedDeliveryPair;
use engine::{
    commands::{CommandResult, LibraryCommand},
    coordinator::LibraryCoordinator,
    mutations::LibraryMutation,
    read_models::{LibraryStatusReadModel, ResourceDetail},
};
use library_backend::SqliteLibraryBackend;

enum LinkedDelivery {
    Installed(std::sync::Arc<LibraryStatusReadModel>),
    Failed,
    Unavailable,
}

/// Delivers a newly created Resource to every eligible active Harness, updating `read_model`
/// with each install's committed state.
pub(crate) fn deliver_created_resource(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &ResourceId,
    read_model: &mut LibraryStatusReadModel,
    runtime: &LaneRuntime,
) -> CreatedResourceDelivery {
    let active_harnesses = runtime
        .harness_configuration
        .active_harnesses(&runtime.harness_environment);
    let detail = match reconciliation_resource_detail(coordinator, resource_id.clone()) {
        Ok(ReadAnswer::Current(Some(detail))) => detail,
        Ok(ReadAnswer::Current(None) | ReadAnswer::Stale | ReadAnswer::Cancelled) => {
            return CreatedResourceDelivery::Unverified;
        }
        Err(error) => {
            tracing::warn!(error = %error, "created Resource could not be read back for delivery");
            return CreatedResourceDelivery::Unverified;
        }
    };
    let request = HarnessReconciliationRequest::resource(resource_id.clone());
    let order = engine::target_application::automatic_delivery_order(
        &detail.resource,
        automatic_reconciliation_targets(&detail, &request, &active_harnesses),
    );
    let mut targets = order.targets;
    if targets.is_empty() && !active_harnesses.is_empty() {
        return undelivered(&detail, &request, &active_harnesses);
    }
    let mut outcome = DeliveryOutcome::default();
    if let Some(pair) = order.linked_pair {
        let linked = deliver_linked_pair(coordinator, resource_id, &detail, &pair);
        if !matches!(linked, LinkedDelivery::Unavailable) {
            targets.retain(|target| {
                let paired = target.id == pair.owner_target_id || target.id == pair.alias_target_id;
                if paired {
                    match linked {
                        LinkedDelivery::Failed => outcome.failed.push(target.harness),
                        LinkedDelivery::Installed(_) => outcome.delivered.push(target.harness),
                        LinkedDelivery::Unavailable => {}
                    }
                }
                !paired
            });
        }
        if let LinkedDelivery::Installed(installed_model) = linked {
            *read_model = std::sync::Arc::unwrap_or_clone(installed_model);
        }
    }
    for target in targets {
        deliver_created_target(
            coordinator,
            resource_id,
            &target,
            &active_harnesses,
            read_model,
            &mut outcome,
        );
    }
    CreatedResourceDelivery::Attempted(outcome)
}

/// Why a created Resource reached no Target. Plugins decide it only when they account for
/// every active Target: each loads it from a plugin (`ProvidedByPlugin`), or each is provided
/// or waits for the first plugin check (`AwaitingPluginCheck`). A Target the user excluded, or a
/// Resource a Project withholds, keeps the outcome it had without plugins.
pub(super) fn undelivered(
    detail: &ResourceDetail,
    request: &HarnessReconciliationRequest,
    active_harnesses: &[HarnessId],
) -> CreatedResourceDelivery {
    let mut unplugged = detail.clone();
    unplugged.plugin_provided.clear();
    unplugged.plugin_deferred.clear();
    unplugged.excluded_target_ids.clear();
    unplugged.withheld_by_project = false;
    let active = automatic_reconciliation_targets(&unplugged, request, active_harnesses);
    let provided = |target: &HarnessTarget| detail.plugin_providing(target.id.as_str()).is_some();
    let deferred = |target: &HarnessTarget| {
        detail
            .plugin_deferred
            .iter()
            .any(|deferred| deferred.as_str() == target.id.as_str())
    };
    if active.is_empty() || detail.withheld_by_project {
        return CreatedResourceDelivery::NoCompatibleHarness;
    }
    if active.iter().all(provided) {
        CreatedResourceDelivery::ProvidedByPlugin
    } else if active
        .iter()
        .all(|target| provided(target) || deferred(target))
    {
        CreatedResourceDelivery::AwaitingPluginCheck
    } else {
        CreatedResourceDelivery::NoCompatibleHarness
    }
}

fn deliver_linked_pair(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &ResourceId,
    detail: &ResourceDetail,
    pair: &LinkedDeliveryPair,
) -> LinkedDelivery {
    let Ok(generation) = coordinator.current_generation() else {
        return LinkedDelivery::Unavailable;
    };
    match coordinator.execute_maintenance(LibraryCommand::PrepareLinkedInstallPlan {
        generation,
        resource_id: resource_id.clone(),
        owner_target_id: pair.owner_target_id.to_string(),
        alias_target_id: pair.alias_target_id.to_string(),
        precondition: detail.precondition(),
    }) {
        Ok(CommandResult::LinkedInstallGroupPlan { plan, .. }) => {
            match execute_library_mutation(
                coordinator,
                LibraryMutation::InstallLinkedGroup {
                    plan: Box::new(plan),
                },
            ) {
                LibraryMutationUpdate::Completed { read_model, .. } => {
                    LinkedDelivery::Installed(read_model)
                }
                LibraryMutationUpdate::Error(error) => {
                    tracing::warn!(error = %error, "created Resource linked Harness delivery requires recovery");
                    LinkedDelivery::Failed
                }
            }
        }
        Ok(_) => {
            tracing::warn!("linked Harness planning did not complete; using individual delivery");
            LinkedDelivery::Unavailable
        }
        Err(error) => {
            tracing::info!(error = %error, "linked Harness planning unavailable; using individual delivery");
            LinkedDelivery::Unavailable
        }
    }
}

#[allow(clippy::too_many_lines)]
fn deliver_created_target(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: &ResourceId,
    target: &HarnessTarget,
    active_harnesses: &[HarnessId],
    read_model: &mut LibraryStatusReadModel,
    outcome: &mut DeliveryOutcome,
) {
    let current_detail = match reconciliation_resource_detail(coordinator, resource_id.clone()) {
        Ok(ReadAnswer::Current(Some(detail))) => detail,
        Ok(ReadAnswer::Current(None) | ReadAnswer::Stale | ReadAnswer::Cancelled) => {
            outcome.failed.push(target.harness);
            return;
        }
        Err(error) => {
            outcome.failed.push(target.harness);
            tracing::warn!(target_id = %target.id, error = %error, "created Resource could not be re-read");
            return;
        }
    };
    let generation = match coordinator.current_generation() {
        Ok(generation) => generation,
        Err(error) => {
            outcome.failed.push(target.harness);
            tracing::warn!(target_id = %target.id, error = %error, "created Resource generation is unavailable");
            return;
        }
    };
    let plan = coordinator.execute_maintenance(LibraryCommand::PrepareInstallPlan {
        generation,
        resource_id: resource_id.clone(),
        target_id: target.id.to_string(),
        expected_target_root: target
            .install_root(current_detail.resource.kind)
            .to_string_lossy()
            .into_owned(),
        precondition: current_detail.precondition(),
        targets: None,
    });
    let plan = match plan {
        Ok(CommandResult::TargetInstallPlan { plan, .. }) => plan,
        Ok(_) => {
            outcome.failed.push(target.harness);
            tracing::warn!(target_id = %target.id, "created Resource install planning did not complete");
            return;
        }
        Err(error) => {
            outcome.failed.push(target.harness);
            tracing::warn!(target_id = %target.id, error = %error, "created Resource install planning failed");
            return;
        }
    };
    if plan.replaces_unverified_files()
        || plan
            .instruction_file_taken(&current_detail.resource)
            .is_some()
    {
        if plan.held_by_other_resource || plan.sync_blocked_by_guard {
            if let Some(path) = plan.instruction_file_taken(&current_detail.resource) {
                super::harness_reconciliation::log_instruction_file_taken(
                    path,
                    resource_id,
                    &target.id,
                );
            }
            outcome.collisions.push(target.harness);
            return;
        }
        // Unmanaged files (or the user's own global instruction file) with no other Resource
        // holding them: back up into the new Resource's Version history, then install.
        match execute_library_mutation(
            coordinator,
            LibraryMutation::TakeOverCopies {
                resource_id: resource_id.clone(),
                target_ids: vec![target.id.to_string()],
            },
        ) {
            LibraryMutationUpdate::Completed {
                read_model: installed_model,
                ..
            } => {
                *read_model = std::sync::Arc::unwrap_or_clone(installed_model);
                outcome.delivered.push(target.harness);
            }
            LibraryMutationUpdate::Error(error) => {
                outcome.failed.push(target.harness);
                tracing::warn!(
                    target_id = %target.id,
                    error = %error,
                    "created Resource backup-and-sync failed"
                );
            }
        }
        return;
    }
    if !plan.needs_automatic_delivery(&current_detail.resource)
        || !active_harnesses.contains(&plan.plan.harness)
    {
        return;
    }
    match execute_library_mutation(
        coordinator,
        LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
    ) {
        LibraryMutationUpdate::Completed {
            read_model: installed_model,
            ..
        } => {
            *read_model = std::sync::Arc::unwrap_or_clone(installed_model);
            outcome.delivered.push(target.harness);
        }
        LibraryMutationUpdate::Error(error) => {
            outcome.failed.push(target.harness);
            tracing::warn!(target_id = %target.id, error = %error, "created Resource Harness delivery failed");
        }
    }
}
