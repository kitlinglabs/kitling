//! Automatic Harness delivery: one reconciliation step per job, with its continuation, bounded
//! read retries, and the queued install mutations it produces.

use super::writes::execute_library_mutation;
use super::{
    ExecutionOutcome, LaneRuntime, PanicSettlement, execute_contained, log_rejected_admission,
};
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
    errors::{CoordinatorError, FailureClass, RequestError},
    mutations::MutationOutcome,
    read_models::ResourceDetail,
};
use library_backend::SqliteLibraryBackend;
use std::time::Duration;

pub(crate) const MAX_RECONCILIATION_READ_RETRIES: u8 = 3;

pub enum ReconciliationOutcome {
    Step {
        next: Option<HarnessReconciliationRequest>,
    },
    Retry {
        request: HarnessReconciliationRequest,
        delay: Duration,
    },
    AutomaticMutation {
        update: Box<LibraryMutationUpdate>,
        resume: HarnessReconciliationRequest,
        target_id: String,
    },
}

impl ReconciliationOutcome {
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

const STALE_READ_DELAY: Duration = Duration::from_millis(50);

#[derive(Debug)]
pub(crate) enum ReadAnswer<T> {
    Current(T),
    Stale,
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

const MAX_STALE_READS: u8 = 8;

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

pub(crate) fn reconciliation_for_mutation(
    outcome: &MutationOutcome,
) -> Option<HarnessReconciliationRequest> {
    use engine::mutation_effects::Reconcile;
    match outcome.effects().reconcile? {
        Reconcile::Resource(resource_id) => {
            Some(HarnessReconciliationRequest::resource(resource_id))
        }
        Reconcile::Resources(resource_ids) => HarnessReconciliationRequest::resources(resource_ids),
        Reconcile::AllActive => Some(HarnessReconciliationRequest::all_active()),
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
    // A pass for one harness follows a change to it, so it detects afresh.
    let active_harnesses = runtime.delivery_harnesses(matches!(
        request.scope,
        HarnessReconciliationScope::Harness(_)
    ));
    if active_harnesses.is_empty() {
        return step(None);
    }
    if let HarnessReconciliationScope::Harness(harness) = &request.scope
        && !active_harnesses.contains(harness)
    {
        return step(None);
    }

    let mut request = request.clone();
    let reads_batch = !matches!(request.scope, HarnessReconciliationScope::Resource(_))
        && request.pending_resource_ids.is_empty();
    let (resource_id, next) = match reconciliation_resource(coordinator, &mut request) {
        Ok(ReadAnswer::Current(Some(step))) => step,
        Ok(ReadAnswer::Current(None) | ReadAnswer::Cancelled) => return step(None),
        // The scan wrote nothing into the request, so it reads the same batch again.
        Ok(ReadAnswer::Stale) => return reconciliation_read_stale(&request, None),
        Err(error) => return reconciliation_read_failed(&request, None, &error),
    };
    // The job was taken without the batch just read, so its own settlement would end the pass
    // for every Resource in it: a panic on the first skips only that one here.
    let on_panic = reads_batch.then(|| PanicSettlement::ReconciliationStep { next: next.clone() });
    let reconcile = || {
        reconcile_resource(
            coordinator,
            &request,
            resource_id,
            next,
            &active_harnesses,
            scheduler,
            runtime,
        )
    };
    match on_panic {
        Some(on_panic) => execute_contained(on_panic, reconcile),
        None => reconcile(),
    }
}

fn reconcile_resource(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: &HarnessReconciliationRequest,
    resource_id: ResourceId,
    mut next: Option<HarnessReconciliationRequest>,
    active_harnesses: &[HarnessId],
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    #[cfg(test)]
    assert!(
        !super::PANICKING_RESOURCE.with(std::cell::Cell::take),
        "injected Resource panic"
    );
    let detail = match reconciliation_resource_detail(
        coordinator,
        resource_id,
        request.discovered_targets.clone(),
    ) {
        Ok(ReadAnswer::Current(Some(detail))) => detail,
        Ok(ReadAnswer::Current(None)) => return step(next),
        // The batch just read stays in the request with this Resource at its front.
        Ok(ReadAnswer::Stale) => return reconciliation_read_stale(request, next),
        Ok(ReadAnswer::Cancelled) => return step(None),
        Err(error) => return reconciliation_read_failed(request, next, &error),
    };
    scheduler.taken_names().forget_excluded(&detail);
    // Every plan of this step, and every later step of the pass, reuses the Targets the pass's
    // first read discovered.
    let discovered: std::sync::Arc<[HarnessTarget]> = request
        .discovered_targets
        .clone()
        .unwrap_or_else(|| detail.targets.as_slice().into());
    if let Some(next) = &mut next {
        next.discovered_targets
            .get_or_insert_with(|| std::sync::Arc::clone(&discovered));
    }
    let targets = engine::target_application::automatic_delivery_order(
        &detail.resource,
        automatic_reconciliation_targets(&detail, request, active_harnesses),
    )
    .targets;
    let plan_inputs = super::in_sync_memo::PlanInputs::new(
        &detail,
        &(
            active_harnesses,
            &runtime.harness_configuration,
            &runtime.harness_environment,
        ),
        runtime.in_sync_racy_window,
    );
    let memo = InSyncTargets::read(runtime, &detail);
    for target in targets {
        // Another request's mutation of this Target is still queued or running: a plan made
        // now would observe the folder before that write, so the Target is left to it.
        if scheduler.leave_to_automatic_mutation(&detail.resource.id, target.id.as_str()) {
            continue;
        }
        let inputs = plan_inputs.digest(&target);
        let in_sync_and_unchanged_since = memo.holds(&target, inputs.as_deref());
        if in_sync_and_unchanged_since {
            continue;
        }
        match reconcile_target(
            coordinator,
            &detail,
            &target,
            &discovered,
            request,
            scheduler,
            active_harnesses,
            inputs.as_deref().map(|inputs| (&memo, inputs)),
        ) {
            ReconcileTargetOutcome::Continue => {}
            ReconcileTargetOutcome::Stop => break,
            // Targets already queued are in `processed_target_ids`, so only the rest plan again.
            ReconcileTargetOutcome::Stale => return reconciliation_read_stale(request, next),
            // The queued install resumes this pass once it completes.
            ReconcileTargetOutcome::Queued => return step(None),
        }
    }
    record_edited_copies_beside_plugins(runtime, &detail, request, active_harnesses);
    // Kitling's own copies a reader's folder now serves leave once the delivery above is queued
    // or done, so the harness never goes without the Skill in between; so do copies at a Target
    // that no longer takes the Resource's kind.
    for target in kitling_copies_to_remove(&detail, request, active_harnesses) {
        if scheduler.leave_to_automatic_mutation(&detail.resource.id, target.id.as_str()) {
            continue;
        }
        match remove_redundant_copy(coordinator, &detail, &target, request, scheduler) {
            ReconcileTargetOutcome::Continue => {}
            ReconcileTargetOutcome::Stop => break,
            ReconcileTargetOutcome::Stale => return reconciliation_read_stale(request, next),
            ReconcileTargetOutcome::Queued => return step(None),
        }
    }
    step(next)
}

enum ReconcileTargetOutcome {
    Continue,
    Stop,
    Stale,
    Queued,
}

/// The step's Resource's Targets found in sync on an earlier pass (`delivery_in_sync`).
struct InSyncTargets<'a> {
    runtime: &'a LaneRuntime,
    resource_id: &'a str,
    in_sync: std::collections::HashMap<String, String>,
}

impl<'a> InSyncTargets<'a> {
    fn read(runtime: &'a LaneRuntime, detail: &'a ResourceDetail) -> Self {
        let resource_id = detail.resource.id.as_str();
        // An unreadable memo plans every Target.
        let in_sync = runtime
            .content_backend
            .lock()
            .ok()
            .and_then(|backend| backend.delivery_in_sync(resource_id).ok())
            .unwrap_or_default();
        Self {
            runtime,
            resource_id,
            in_sync,
        }
    }

    /// Whether `target` was found in sync with exactly `inputs`. A record for other inputs is
    /// forgotten: the Target is planned again.
    fn holds(&self, target: &HarnessTarget, inputs: Option<&str>) -> bool {
        let Some(remembered) = self.in_sync.get(target.id.as_str()) else {
            return false;
        };
        if inputs == Some(remembered.as_str()) {
            return true;
        }
        self.with_backend(|backend| {
            backend.forget_delivery_in_sync(self.resource_id, target.id.as_str())
        });
        false
    }

    fn remember(&self, target: &HarnessTarget, inputs: &str) {
        self.with_backend(|backend| {
            backend.record_delivery_in_sync(self.resource_id, target.id.as_str(), inputs)
        });
    }

    fn with_backend(
        &self,
        operation: impl FnOnce(
            &SqliteLibraryBackend,
        ) -> Result<(), library_backend::SqliteLibraryBackendError>,
    ) {
        if let Ok(backend) = self.runtime.content_backend.lock()
            && let Err(error) = operation(&backend)
        {
            tracing::debug!(%error, "the delivery in-sync memo was not updated");
        }
    }
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn reconcile_target(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    detail: &ResourceDetail,
    target: &HarnessTarget,
    discovered: &std::sync::Arc<[HarnessTarget]>,
    request: &HarnessReconciliationRequest,
    scheduler: &LibraryScheduler,
    active_harnesses: &[HarnessId],
    in_sync: Option<(&InSyncTargets<'_>, &str)>,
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
    // Before planning, whose refusal of a changed copy syncs it: the person's own folder serves
    // this harness, so Kitling adds no second copy and never moves theirs on its own.
    if detail.resource.kind != domain::resource::ResourceKind::Instruction
        && detail
            .own_copy_targets
            .iter()
            .any(|own| own.as_str() == target.id.as_str())
    {
        tracing::debug!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            "automatic Harness delivery left the person's own copy to serve this harness"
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
    if let Some(hold) = plan.hold {
        // The person renames the item, replaces what is there, or keeps it: never automatic.
        // An unsaved edit waits for observation, whose own pass delivers after saving it.
        tracing::debug!(
            resource_id = %detail.resource.id,
            target_id = %target.id,
            ?hold,
            "automatic Harness delivery left this Target alone: it would write over other content"
        );
        scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
        return ReconcileTargetOutcome::Continue;
    }
    if plan.replaces_unverified_files() {
        return enqueue_sync_copy(detail, target, request, scheduler);
    }
    if !plan.needs_automatic_delivery(&detail.resource)
        || !active_harnesses.contains(&plan.plan.harness)
    {
        if let Some((memo, inputs)) = in_sync
            && plan.plan.changes.is_empty()
            && plan.plan.shared_source.is_none()
            && plan.plan.linked_alias.is_none()
            && active_harnesses.contains(&plan.plan.harness)
        {
            memo.remember(target, inputs);
        }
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
    matches!(
        planning_refusal(error),
        Some(harnesses::error::HarnessError::SourceChanged(_))
    )
}

/// The person's own folder or file a plan was refused for: it has the item's name.
pub(crate) fn name_taken_at(
    error: &CoordinatorError<library_backend::SqliteLibraryBackendError>,
) -> Option<&std::path::Path> {
    match planning_refusal(error)? {
        harnesses::error::HarnessError::NameTaken(path) => Some(path),
        _ => None,
    }
}

fn planning_refusal(
    error: &CoordinatorError<library_backend::SqliteLibraryBackendError>,
) -> Option<&harnesses::error::HarnessError> {
    let CoordinatorError::Backend {
        source:
            library_backend::SqliteLibraryBackendError::Target(
                engine::target_application::TargetApplicationError::HarnessAdapter(adapter),
            ),
        ..
    } = error
    else {
        return None;
    };
    adapter.downcast_ref()
}

fn is_permissions_unreadable_error(
    error: &CoordinatorError<library_backend::SqliteLibraryBackendError>,
) -> bool {
    matches!(
        error,
        CoordinatorError::Backend { source, .. } if source.is_permissions_unreadable()
    )
}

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

type ReconciliationStep = (ResourceId, Option<HarnessReconciliationRequest>);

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
    discovered_targets: Option<std::sync::Arc<[HarnessTarget]>>,
) -> Result<ReadAnswer<Option<ResourceDetail>>, RequestError> {
    let generation = coordinator.current_generation()?;
    let command = match discovered_targets {
        Some(targets) => LibraryCommand::ReadResourceForDelivery {
            generation,
            resource_id,
            targets,
        },
        None => LibraryCommand::ReadResource {
            generation,
            resource_id,
        },
    };
    let result = match coordinator.execute_maintenance(command) {
        Ok(result) => result,
        // It left the Library since the pass began: there is nothing to deliver, or to try again.
        Err(error) if FailureClass::from_coordinator(&error) == FailureClass::NotFound => {
            return Ok(ReadAnswer::Current(None));
        }
        Err(error) => return Err(RequestError::from_coordinator(&error)),
    };
    ReadAnswer::from_command(result, |result| match result {
        CommandResult::Resource { detail, .. } => Ok(Some(*detail)),
        _ => Ok(None),
    })
}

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

/// Targets whose copy Kitling delivered should leave: one a reader's folder now serves, one a
/// harness's own plugin now provides or the person's own folder serves (under another name, or
/// in a folder the harness only reads: it would load the item twice), or one at a Target that no longer takes the Resource's kind (Codex's user Target
/// stopped taking Commands), which no delivery would ever update again. Only copies with a receipt qualify, so
/// a file the person wrote there is never touched; a served or provided copy only while it is
/// unedited, and the removal plan re-hashes it under the write lock. The plan takes only the
/// link of a linked alias, and never a copy a live link still points at.
fn kitling_copies_to_remove(
    detail: &ResourceDetail,
    request: &HarnessReconciliationRequest,
    active_harnesses: &[HarnessId],
) -> Vec<HarnessTarget> {
    requested_targets(detail, request, active_harnesses)
        .filter(|target| {
            let unsupported = !target.supports_kind(detail.resource.kind);
            let duplicated = !unsupported
                && (detail.plugin_providing(target.id.as_str()).is_some()
                    || served_through_a_reader(detail, target, active_harnesses)
                    || (detail.resource.kind != domain::resource::ResourceKind::Instruction
                        && detail
                            .own_copy_targets
                            .iter()
                            .any(|own| own.as_str() == target.id.as_str())));
            (unsupported || duplicated)
                && detail.installation_receipts.iter().any(|receipt| {
                    receipt.target_id == target.id
                        && (unsupported
                            || receipt.status == domain::installation::InstallationStatus::InSync)
                })
        })
        .cloned()
        .collect()
}

/// Kitling's edited copies at a Target a harness's own plugin provides stay for the person to
/// decide (Keep mine, Move to Trash); the one-time cleanup notice counts them.
fn record_edited_copies_beside_plugins(
    runtime: &LaneRuntime,
    detail: &ResourceDetail,
    request: &HarnessReconciliationRequest,
    active_harnesses: &[HarnessId],
) {
    let Ok(backend) = runtime.content_backend.lock() else {
        return;
    };
    for target in requested_targets(detail, request, active_harnesses) {
        if detail.plugin_providing(target.id.as_str()).is_none()
            || detail.excluded_target_ids.contains(&target.id.to_string())
        {
            continue;
        }
        for receipt in detail.installation_receipts.iter().filter(|receipt| {
            receipt.target_id == target.id
                && receipt.status == domain::installation::InstallationStatus::Modified
        }) {
            if let Err(error) = backend
                .record_plugin_duplicate_kept(receipt.id.as_str(), detail.resource.id.as_str())
            {
                tracing::debug!(%error, "the kept copy beside a plugin was not recorded");
            }
        }
    }
}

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
    let mutation = engine::mutations::LibraryMutation::RemoveAvailability {
        plan: Box::new(removal),
    };
    let queued = if detail.plugin_providing(target.id.as_str()).is_some() {
        scheduler.enqueue_plugin_duplicate_removal(
            mutation,
            request.clone(),
            target.id.to_string(),
            receipt.id.to_string(),
        )
    } else {
        scheduler.enqueue_automatic_harness_mutation(
            mutation,
            request.clone(),
            target.id.to_string(),
        )
    };
    if queued {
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

/// The Targets a first pass over every harness delivers `detail` to, in the order it would.
pub(crate) fn first_delivery_targets(
    detail: &ResourceDetail,
    active_harnesses: &[HarnessId],
) -> Vec<HarnessTarget> {
    let request = HarnessReconciliationRequest::all_active();
    engine::target_application::automatic_delivery_order(
        &detail.resource,
        automatic_reconciliation_targets(detail, &request, active_harnesses),
    )
    .targets
}

pub(crate) fn execute_automatic_harness_mutation(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: AutomaticHarnessMutation,
    scheduler: &LibraryScheduler,
    runtime: &LaneRuntime,
) -> ExecutionOutcome {
    let AutomaticHarnessMutation {
        mutation,
        resume,
        target_id,
        plugin_duplicate,
        ..
    } = request;
    let update = execute_library_mutation(coordinator, mutation);
    if let (LibraryMutationUpdate::Completed { .. }, Some(installation_id)) =
        (&update, plugin_duplicate)
        && let Ok(backend) = runtime.content_backend.lock()
        && let Err(error) = backend.record_plugin_duplicate_removed(&installation_id)
    {
        tracing::debug!(%error, "the removed copy beside a plugin was not recorded");
    }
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

#[must_use]
pub(super) fn resume_after_automatic_failure(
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

pub(super) fn continue_reconciliation(
    scheduler: &LibraryScheduler,
    next: HarnessReconciliationRequest,
) {
    log_rejected_admission(
        scheduler.enqueue_harness_reconciliation_request(next),
        "reconciliation_continuation",
    );
}
