//! Automatic Harness delivery: one reconciliation step per job, with its continuation, bounded
//! read retries, and the queued install mutations it produces.

use super::writes::execute_library_mutation;
use super::{ExecutionOutcome, LaneRuntime, log_rejected_admission};
use crate::outcomes::{LibraryMutationError, LibraryMutationUpdate};
use crate::reconciliation_request::{HarnessReconciliationRequest, HarnessReconciliationScope};
use crate::scheduling::{
    AutomaticHarnessMutation, LibraryExecutionClass, LibraryScheduler, ReconciledTarget,
};
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, installation::HarnessTarget};
use engine::{
    commands::{CommandResult, LibraryCommand},
    coordinator::LibraryCoordinator,
    errors::{CoordinatorError, RequestError},
    mutations::MutationOutcome,
    read_models::ResourceDetail,
};
use library_backend::SqliteLibraryBackend;
use std::time::Duration;

pub(crate) const MAX_RECONCILIATION_READ_RETRIES: u8 = 3;

pub enum ReconciliationOutcome {
    /// One Resource was reconciled; `next` continues the pass.
    Step {
        next: Option<HarnessReconciliationRequest>,
    },
    /// A transient read failure or a stale read; the same position is retried after `delay`.
    Retry {
        request: HarnessReconciliationRequest,
        delay: Duration,
    },
    /// A queued automatic install ran; the pass resumes after `target_id`.
    AutomaticMutation {
        /// Boxed: a mutation update is far larger than the other variants.
        update: Box<LibraryMutationUpdate>,
        resume: HarnessReconciliationRequest,
        target_id: String,
    },
}

impl ReconciliationOutcome {
    /// The lane that ran the work this settles: a step, or its retry, on the maintenance lane;
    /// an automatic install on the write lane.
    #[must_use]
    pub const fn lane(&self) -> LibraryExecutionClass {
        match self {
            Self::Step { .. } | Self::Retry { .. } => LibraryExecutionClass::Maintenance,
            Self::AutomaticMutation { .. } => LibraryExecutionClass::SerializedWrite,
        }
    }
}

const fn step(next: Option<HarnessReconciliationRequest>) -> ExecutionOutcome {
    ExecutionOutcome::Reconciliation(ReconciliationOutcome::Step { next })
}

fn reconciliation_retry_delay(attempt: u8) -> Duration {
    Duration::from_millis(250_u64 << attempt.min(4))
}

/// How long a stale read waits before reading again: only long enough for the write that
/// overlapped it to settle.
const STALE_READ_DELAY: Duration = Duration::from_millis(50);

/// What one read of a reconciliation step answered.
#[derive(Debug)]
pub(crate) enum ReadAnswer<T> {
    /// No write began or settled during the read.
    Current(T),
    /// A write began or settled during the read. The same position reads again (see
    /// [`reconciliation_read_stale`]): skipping it would leave its change unreconciled.
    Stale,
    /// The Library is closing, so the pass ends.
    Cancelled,
}

impl<T> ReadAnswer<T> {
    fn from_command(
        result: CommandResult,
        current: impl FnOnce(CommandResult) -> Result<T, RequestError>,
    ) -> Result<Self, RequestError> {
        match result {
            CommandResult::Stale => Ok(Self::Stale),
            CommandResult::Cancelled => Ok(Self::Cancelled),
            result => current(result).map(Self::Current),
        }
    }
}

/// Stale reads in a row at one position that read again after [`STALE_READ_DELAY`]. Past them,
/// a Library written without pause falls back to the transient budget's backoff, then skips.
const MAX_STALE_READS: u8 = 8;

/// Reads the same position again after a stale read, at most [`MAX_STALE_READS`] times in a row
/// before it counts as a transient failure.
pub(crate) fn reconciliation_read_stale(
    request: &HarnessReconciliationRequest,
    skip_to: Option<HarnessReconciliationRequest>,
) -> ExecutionOutcome {
    let Some(retry) = request.after_stale_read(MAX_STALE_READS) else {
        return reconciliation_read_failed(
            request,
            skip_to,
            &RequestError::Stale {
                reason: "the Library kept changing during the read".to_owned(),
            },
        );
    };
    tracing::debug!("automatic Harness reconciliation read was stale; reading again");
    ExecutionOutcome::Reconciliation(ReconciliationOutcome::Retry {
        request: retry,
        delay: STALE_READ_DELAY,
    })
}

/// The Harness reconciliation a committed mutation implies, if any.
pub(crate) fn reconciliation_for_mutation(
    outcome: &MutationOutcome,
) -> Option<HarnessReconciliationRequest> {
    match outcome {
        // Turn on: automatic delivery puts the copies Turn off removed back.
        MutationOutcome::Resource { resource_id }
        | MutationOutcome::ResourceCommitted { resource_id, .. }
        | MutationOutcome::TurnedOn { resource_id } => {
            Some(HarnessReconciliationRequest::resource(resource_id.clone()))
        }
        MutationOutcome::Adoption { resource_ids, .. }
        | MutationOutcome::ProjectTrusted { resource_ids, .. }
        | MutationOutcome::UpstreamCommitted { resource_ids, .. } => {
            HarnessReconciliationRequest::resources(resource_ids.to_vec())
        }
        MutationOutcome::Project { .. } | MutationOutcome::PackageImported { .. } => {
            Some(HarnessReconciliationRequest::all_active())
        }
        _ => None,
    }
}

/// Ends a reconciliation step after a read failure. A transient one retries the same position
/// with a bounded backoff so one `SQLite` hiccup does not silently end a whole pass. An unusable
/// lane fails every read alike, and a cancelled read means the coordinator closed (only `close`
/// cancels, and a closed one refuses admission as cancelled), so both end the pass at once.
pub(crate) fn reconciliation_read_failed(
    request: &HarnessReconciliationRequest,
    skip_to: Option<HarnessReconciliationRequest>,
    error: &RequestError,
) -> ExecutionOutcome {
    match error {
        RequestError::Unusable => {
            tracing::warn!(error = %error, "automatic Harness reconciliation ended: the lane is unusable");
            return step(None);
        }
        RequestError::Cancelled => {
            tracing::debug!("automatic Harness reconciliation ended: the Library closed");
            return step(None);
        }
        _ => {}
    }
    if let Some(retry) = request.after_transient_failure(MAX_RECONCILIATION_READ_RETRIES) {
        tracing::warn!(
            error = %error,
            attempt = retry.transient_failures,
            "automatic Harness reconciliation read failed; retrying"
        );
        return ExecutionOutcome::Reconciliation(ReconciliationOutcome::Retry {
            delay: reconciliation_retry_delay(retry.transient_failures),
            request: retry,
        });
    }
    tracing::warn!(
        error = %error,
        "automatic Harness reconciliation read kept failing; skipping this position"
    );
    step(skip_to)
}

pub(crate) fn execute_harness_reconciliation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: &HarnessReconciliationRequest,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    // Detection stats every Harness root; resolve the active set once per job. A harness whose
    // folder changed since the last launch is held until the person chooses the folder.
    let active_harnesses = runtime
        .harness_configuration
        .delivery_harnesses(&runtime.harness_environment);
    if active_harnesses.is_empty() {
        return step(None);
    }
    if let HarnessReconciliationScope::Harness(harness) = &request.scope
        && !active_harnesses.contains(harness)
    {
        return step(None);
    }

    let mut request = request.clone();
    let (resource_id, next) = match reconciliation_resource(coordinator, &mut request) {
        Ok(ReadAnswer::Current(Some(step))) => step,
        Ok(ReadAnswer::Current(None) | ReadAnswer::Cancelled) => return step(None),
        // The scan wrote nothing into the request, so it reads the same batch again.
        Ok(ReadAnswer::Stale) => return reconciliation_read_stale(&request, None),
        Err(error) => return reconciliation_read_failed(&request, None, &error),
    };
    let detail = match reconciliation_resource_detail(coordinator, resource_id) {
        Ok(ReadAnswer::Current(Some(detail))) => detail,
        Ok(ReadAnswer::Current(None)) => return step(next),
        // The batch just read stays in the request with this Resource at its front.
        Ok(ReadAnswer::Stale) => return reconciliation_read_stale(&request, next),
        Ok(ReadAnswer::Cancelled) => return step(None),
        Err(error) => return reconciliation_read_failed(&request, next, &error),
    };
    // Every plan of this step reuses the Targets the detail read discovered.
    let discovered: std::sync::Arc<[HarnessTarget]> = detail.targets.as_slice().into();
    let targets = engine::target_application::automatic_delivery_order(
        &detail.resource,
        automatic_reconciliation_targets(&detail, &request, &active_harnesses),
    )
    .targets;
    for target in targets {
        match reconcile_target(
            coordinator,
            &detail,
            &target,
            &discovered,
            &request,
            scheduler,
            &active_harnesses,
        ) {
            ReconcileTargetOutcome::Continue => {}
            ReconcileTargetOutcome::Stop => break,
            // Targets already queued are in `processed_target_ids`, so only the rest plan again.
            ReconcileTargetOutcome::Stale => return reconciliation_read_stale(&request, next),
            // The queued install resumes this pass once it completes.
            ReconcileTargetOutcome::Queued => return step(None),
        }
    }
    // Kitling's own copies a reader's folder now serves leave once the delivery above is queued
    // or done, so the harness never goes without the Skill in between.
    for target in redundant_reader_copies(&detail, &request, &active_harnesses) {
        match remove_redundant_copy(coordinator, &detail, &target, &request, scheduler) {
            ReconcileTargetOutcome::Continue => {}
            ReconcileTargetOutcome::Stop => break,
            ReconcileTargetOutcome::Stale => return reconciliation_read_stale(&request, next),
            ReconcileTargetOutcome::Queued => return step(None),
        }
    }
    step(next)
}

enum ReconcileTargetOutcome {
    Continue,
    Stop,
    /// A write overlapped the plan; the Resource plans again.
    Stale,
    Queued,
}

#[allow(clippy::too_many_lines)]
fn reconcile_target(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    detail: &ResourceDetail,
    target: &HarnessTarget,
    discovered: &std::sync::Arc<[HarnessTarget]>,
    request: &HarnessReconciliationRequest,
    scheduler: &LibraryScheduler,
    active_harnesses: &[HarnessId],
) -> ReconcileTargetOutcome {
    let _span = tracing::info_span!(
        "harness.reconcile_target",
        resource_id = %detail.resource.id,
        target_id = %target.id,
    )
    .entered();
    if !active_harnesses.contains(&target.harness) {
        return ReconcileTargetOutcome::Continue;
    }
    if detail.permissions_unreadable {
        tracing::debug!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            "automatic Harness delivery left this Target alone until unreadable permissions are allowed"
        );
        scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
        return ReconcileTargetOutcome::Continue;
    }
    let generation = match coordinator.current_generation() {
        Ok(generation) => generation,
        Err(error) => {
            tracing::warn!(error = %error, "automatic Harness planning could not read the generation");
            return ReconcileTargetOutcome::Stop;
        }
    };
    let plan = coordinator.execute_maintenance(LibraryCommand::PrepareInstallPlan {
        generation,
        resource_id: detail.resource.id.clone(),
        target_id: target.id.to_string(),
        expected_target_root: target
            .install_root(detail.resource.kind)
            .to_string_lossy()
            .into_owned(),
        precondition: detail.precondition(),
        targets: Some(std::sync::Arc::clone(discovered)),
    });
    let plan = match plan {
        Ok(CommandResult::TargetInstallPlan { plan, .. }) => plan,
        Ok(CommandResult::Stale) => return ReconcileTargetOutcome::Stale,
        Ok(CommandResult::Cancelled) => return ReconcileTargetOutcome::Stop,
        Ok(_) => {
            tracing::warn!(
                resource_id = %detail.resource.id,
                target_id = %target.id,
                "automatic Harness planning returned an unexpected result"
            );
            return ReconcileTargetOutcome::Continue;
        }
        Err(error) => {
            // A tracked copy that changed since adoption (`SourceChanged`) is backed up into
            // Version history and synced automatically; unreadable unapproved permissions are an
            // expected user-gated state left alone; every other backend planning failure
            // (symlinks, special files, git-committed files, permission/I/O errors) is left alone
            // and surfaces as a residual error on the Resource detail.
            if is_source_changed_error(&error) {
                return enqueue_sync_copy(detail, target, request, scheduler);
            }
            if is_permissions_unreadable_error(&error) {
                tracing::debug!(
                    resource_id = %detail.resource.id,
                    target_id = %target.id,
                    error = %error,
                    "automatic Harness planning left this Target alone until unreadable permissions are allowed"
                );
                scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
                return ReconcileTargetOutcome::Continue;
            }
            if matches!(error, CoordinatorError::Backend { .. }) {
                tracing::debug!(
                    resource_id = %detail.resource.id,
                    target_id = %target.id,
                    error = %error,
                    "automatic Harness planning left this Target alone"
                );
                scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
            } else {
                tracing::warn!(error = %error, "automatic Harness planning failed");
                scheduler.tally_reconciled_target(ReconciledTarget::Failed);
            }
            return ReconcileTargetOutcome::Continue;
        }
    };
    if plan.sync_blocked_by_guard {
        tracing::debug!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            "automatic Harness delivery left this Target alone because the fight guard tripped"
        );
        scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
        return ReconcileTargetOutcome::Continue;
    }
    if detail.resource.kind != domain::resource::ResourceKind::Instruction
        && detail
            .own_copy_targets
            .iter()
            .any(|own| own.as_str() == target.id.as_str())
    {
        if plan.held_by_other_resource {
            tracing::debug!(
                resource_id = %detail.resource.id,
                target_id = %target.id,
                "automatic Harness delivery left a beside-plugin copy alone because another Resource holds the plugin path"
            );
            scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
            return ReconcileTargetOutcome::Continue;
        }
        return enqueue_sync_copy(detail, target, request, scheduler);
    }
    if let Some(path) = plan.instruction_file_taken(&detail.resource) {
        if plan.held_by_other_resource {
            log_instruction_file_taken(path, &detail.resource.id, &target.id);
            scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
            return ReconcileTargetOutcome::Continue;
        }
        return enqueue_sync_copy(detail, target, request, scheduler);
    }
    if plan.replaces_unverified_files() {
        if plan.held_by_other_resource {
            tracing::debug!(
                resource_id = %detail.resource.id,
                target_id = %target.id,
                "automatic Harness delivery left a path held by another Resource alone"
            );
            scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
            return ReconcileTargetOutcome::Continue;
        }
        return enqueue_sync_copy(detail, target, request, scheduler);
    }
    if !plan.needs_automatic_delivery(&detail.resource)
        || !active_harnesses.contains(&plan.plan.harness)
    {
        return ReconcileTargetOutcome::Continue;
    }
    if scheduler.enqueue_automatic_harness_mutation(
        engine::mutations::LibraryMutation::Install {
            plan: Box::new(plan.into_plan()),
        },
        request.clone(),
        target.id.to_string(),
    ) {
        ReconcileTargetOutcome::Queued
    } else {
        tracing::warn!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            "automatic Harness delivery queue is full"
        );
        ReconcileTargetOutcome::Stop
    }
}

/// Whether `error` is a planning rejection because a tracked copy changed since adoption
/// (`HarnessError::SourceChanged`), which automatic sync backs up and overwrites.
fn is_source_changed_error(
    error: &CoordinatorError<library_backend::SqliteLibraryBackendError>,
) -> bool {
    let CoordinatorError::Backend {
        source:
            library_backend::SqliteLibraryBackendError::Target(
                engine::target_application::TargetApplicationError::HarnessAdapter(adapter),
            ),
        ..
    } = error
    else {
        return false;
    };
    matches!(
        adapter.downcast_ref::<harnesses::error::HarnessError>(),
        Some(harnesses::error::HarnessError::SourceChanged(_))
    )
}

/// Whether `error` is [`harnesses::error::HarnessError::PermissionsUnreadable`], an expected
/// user-gated state where the Resource is held back until the user approves its permissions.
fn is_permissions_unreadable_error(
    error: &CoordinatorError<library_backend::SqliteLibraryBackendError>,
) -> bool {
    matches!(
        error,
        CoordinatorError::Backend { source, .. } if source.is_permissions_unreadable()
    )
}

/// Enqueues an automatic backup-and-sync (`SyncCopies`) for `target`, saving the differing
/// copy into Version history before writing Kitling's version over it.
fn enqueue_sync_copy(
    detail: &ResourceDetail,
    target: &HarnessTarget,
    request: &HarnessReconciliationRequest,
    scheduler: &LibraryScheduler,
) -> ReconcileTargetOutcome {
    if scheduler.enqueue_automatic_harness_mutation(
        engine::mutations::LibraryMutation::SyncCopies {
            resource_id: detail.resource.id.clone(),
            target_ids: vec![target.id.to_string()],
        },
        request.clone(),
        target.id.to_string(),
    ) {
        ReconcileTargetOutcome::Queued
    } else {
        tracing::warn!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            "automatic Harness delivery queue is full"
        );
        ReconcileTargetOutcome::Stop
    }
}

/// Names why automatic delivery left an instruction file alone: it holds content Kitling did
/// not write for this Instruction, and the Resource detail offers Replace and Keep.
pub(super) fn log_instruction_file_taken(
    path: &str,
    resource_id: &ResourceId,
    target_id: &domain::identifiers::TargetId,
) {
    // One per Target; a pass's summary line counts it among those left alone.
    tracing::debug!(
        error = %harnesses::error::HarnessError::InstructionFileTaken { path: path.into() },
        resource_id = %resource_id,
        target_id = %target_id,
        "automatic Harness delivery left an instruction file alone"
    );
}

type ReconciliationStep = (ResourceId, Option<HarnessReconciliationRequest>);

/// Returns the Resource at the request's position, reading the next id batch when the cursor's
/// pending batch is empty, together with the continuation past it.
pub(crate) fn reconciliation_resource(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: &mut HarnessReconciliationRequest,
) -> Result<ReadAnswer<Option<ReconciliationStep>>, RequestError> {
    const SCAN_BATCH_SIZE: usize = 128;

    if let HarnessReconciliationScope::Resource(resource_id) = &request.scope {
        return Ok(ReadAnswer::Current(Some((resource_id.clone(), None))));
    }
    if request.pending_resource_ids.is_empty() {
        if request.scan_exhausted {
            return Ok(ReadAnswer::Current(None));
        }
        let resource_ids =
            if let HarnessReconciliationScope::SelectedResources(selected) = &request.scope {
                let start = request
                    .after_resource_id
                    .as_ref()
                    .map_or(0, |after| selected.partition_point(|id| id <= after));
                selected[start..]
                    .iter()
                    .take(SCAN_BATCH_SIZE)
                    .cloned()
                    .collect::<Vec<_>>()
            } else {
                let generation = coordinator.current_generation()?;
                let result = coordinator
                    .execute_maintenance(LibraryCommand::ReadResourceIds {
                        generation,
                        after: request.after_resource_id.clone(),
                        limit: SCAN_BATCH_SIZE,
                    })
                    .map_err(|error| RequestError::from_coordinator(&error))?;
                match ReadAnswer::from_command(result, |result| match result {
                    CommandResult::ResourceIds { resource_ids, .. } => Ok(resource_ids),
                    _ => Err(RequestError::Unexpected {
                        detail: "resource id scan returned an unexpected result".to_owned(),
                    }),
                })? {
                    ReadAnswer::Current(resource_ids) => resource_ids,
                    ReadAnswer::Stale => return Ok(ReadAnswer::Stale),
                    ReadAnswer::Cancelled => return Ok(ReadAnswer::Cancelled),
                }
            };
        request.scan_exhausted = resource_ids.len() < SCAN_BATCH_SIZE;
        request.pending_resource_ids = resource_ids.into();
    }
    let Some(resource_id) = request.pending_resource_ids.front().cloned() else {
        return Ok(ReadAnswer::Current(None));
    };
    let next = request.next_resource(resource_id.clone());
    Ok(ReadAnswer::Current(Some((resource_id, next))))
}

pub(crate) fn reconciliation_resource_detail(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: ResourceId,
) -> Result<ReadAnswer<Option<ResourceDetail>>, RequestError> {
    let generation = coordinator.current_generation()?;
    let result = coordinator
        .execute_maintenance(LibraryCommand::ReadResource {
            generation,
            resource_id,
        })
        .map_err(|error| RequestError::from_coordinator(&error))?;
    ReadAnswer::from_command(result, |result| match result {
        CommandResult::Resource { detail, .. } => Ok(Some(*detail)),
        _ => Ok(None),
    })
}

/// Targets of `request` whose harness is active and can take `detail`'s kind.
fn requested_targets<'a>(
    detail: &'a ResourceDetail,
    request: &'a HarnessReconciliationRequest,
    active_harnesses: &'a [HarnessId],
) -> impl Iterator<Item = &'a HarnessTarget> {
    detail.targets.iter().filter(move |target| {
        harnesses::adapter::supports_resource_kind(target.harness, detail.resource.kind)
            && active_harnesses.contains(&target.harness)
            && request.target_is_pending(&target.id)
            && (matches!(
                &request.scope,
                HarnessReconciliationScope::AllActive
                    | HarnessReconciliationScope::SelectedResources(_)
                    | HarnessReconciliationScope::Resource(_)
            ) || matches!(&request.scope, HarnessReconciliationScope::Harness(harness) if *harness == target.harness))
    })
}

/// Whether another active Target already delivers `detail` into a folder `target`'s harness
/// reads, so `target` takes no copy of its own (decision 1 of docs/native-release-test-plan.md).
fn served_through_a_reader(
    detail: &ResourceDetail,
    target: &HarnessTarget,
    active_harnesses: &[HarnessId],
) -> bool {
    engine::target_application::served_through_a_reader(
        detail,
        target,
        active_harnesses,
        harnesses::inventory::skill_folder_readers,
    )
}

/// Targets that hold a copy Kitling delivered but now step aside for a reader's folder: the
/// copy is redundant and leaves through the deletion plan. A copy the user changed stays.
fn redundant_reader_copies(
    detail: &ResourceDetail,
    request: &HarnessReconciliationRequest,
    active_harnesses: &[HarnessId],
) -> Vec<HarnessTarget> {
    requested_targets(detail, request, active_harnesses)
        .filter(|target| served_through_a_reader(detail, target, active_harnesses))
        .filter(|target| {
            detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id == target.id
                    && receipt.status == domain::installation::InstallationStatus::InSync
            })
        })
        .cloned()
        .collect()
}

/// Queues the removal of Kitling's own copy at `target` when the deletion plan can remove it on
/// its own: Kitling's receipt alone accounts for it and it is still exactly what Kitling wrote.
fn remove_redundant_copy(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    detail: &ResourceDetail,
    target: &HarnessTarget,
    request: &HarnessReconciliationRequest,
    scheduler: &LibraryScheduler,
) -> ReconcileTargetOutcome {
    let Some(receipt) = detail
        .installation_receipts
        .iter()
        .find(|receipt| receipt.target_id == target.id)
    else {
        return ReconcileTargetOutcome::Continue;
    };
    let Ok(generation) = coordinator.current_generation() else {
        return ReconcileTargetOutcome::Stop;
    };
    let plan = match coordinator.execute_maintenance(LibraryCommand::PrepareResourceDeletion {
        generation,
        resource_id: detail.resource.id.clone(),
        precondition: detail.precondition(),
    }) {
        Ok(CommandResult::ResourceDeletionPlan { plan, .. }) => plan,
        Ok(CommandResult::Stale) => return ReconcileTargetOutcome::Stale,
        Ok(CommandResult::Cancelled) => return ReconcileTargetOutcome::Stop,
        Ok(_) | Err(_) => return ReconcileTargetOutcome::Continue,
    };
    let Some(removal) = plan
        .receipt_removal(receipt.id.as_str())
        .filter(engine::insights::deletion::AvailabilityRemovalPlan::is_executable)
    else {
        return ReconcileTargetOutcome::Continue;
    };
    if scheduler.enqueue_automatic_harness_mutation(
        engine::mutations::LibraryMutation::RemoveAvailability {
            plan: Box::new(removal),
        },
        request.clone(),
        target.id.to_string(),
    ) {
        ReconcileTargetOutcome::Queued
    } else {
        ReconcileTargetOutcome::Stop
    }
}

pub(crate) fn automatic_reconciliation_targets(
    detail: &ResourceDetail,
    request: &HarnessReconciliationRequest,
    active_harnesses: &[HarnessId],
) -> Vec<HarnessTarget> {
    requested_targets(detail, request, active_harnesses)
        .filter(|target| engine::target_application::automatic_target_is_eligible(detail, target))
        .filter(|target| !served_through_a_reader(detail, target, active_harnesses))
        // Delivered copies whose receipt is `Modified` are owned by the observation pass
        // (`adopt_edited_copies`), which enforces the settling quiet period, clean adoption,
        // automatic backup-and-sync, and residual `UntrustedProject`/`Unreadable`/fight-guard
        // holds. Skipping them here ensures a plain `Install` never bypasses backup or those holds.
        .filter(|target| {
            !detail.installation_receipts.iter().any(|receipt| {
                receipt.target_id == target.id
                    && receipt.status == domain::installation::InstallationStatus::Modified
            })
        })
        .cloned()
        .collect()
}

pub(crate) fn execute_automatic_harness_mutation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: AutomaticHarnessMutation,
    scheduler: &LibraryScheduler,
) -> ExecutionOutcome {
    let AutomaticHarnessMutation {
        mutation,
        resume,
        target_id,
    } = request;
    let update = execute_library_mutation(coordinator, mutation);
    scheduler.tally_reconciled_target(match update {
        LibraryMutationUpdate::Completed { .. } => ReconciledTarget::Delivered,
        LibraryMutationUpdate::Error(_) => ReconciledTarget::Failed,
    });
    ExecutionOutcome::Reconciliation(ReconciliationOutcome::AutomaticMutation {
        update: Box::new(update),
        resume,
        target_id,
    })
}

/// Where an automatic Harness pass resumes after its queued install failed.
#[must_use]
pub fn resume_after_automatic_failure(
    error: &LibraryMutationError,
    resume: &HarnessReconciliationRequest,
    target_id: String,
) -> HarnessReconciliationRequest {
    tracing::warn!(
        error = %error,
        operation_id = error.operation_id().unwrap_or("unknown"),
        "automatic Harness delivery failed"
    );
    // Every failure kind advances past the target. A recovery-required or unknown outcome may have
    // observed an external effect, so the mutation is never replayed; the durable operation ledger
    // and the next authoritative observation provide the recovery path.
    resume.after_automatic_target(target_id)
}

/// Queues the continuation of an automatic Harness pass.
pub fn continue_reconciliation(scheduler: &LibraryScheduler, next: HarnessReconciliationRequest) {
    log_rejected_admission(
        scheduler.enqueue_harness_reconciliation_request(next),
        "reconciliation_continuation",
    );
}
