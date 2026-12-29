//! Settling interrupted operations: closing the ones whose outcome is known, and explicit
//! resolution of the rest, with repair of linked groups, install journals, and receipts.

use super::recovery_inspection::PairReceipts;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, recovery};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    mutations::MutationOutcome,
    recovery::{RecoveryJournalPlan, RecoveryRecommendation, RecoveryResolution},
};
use harnesses::{
    adapter::supports_resource_kind,
    filesystem::JournalRecoveryPlan,
    fingerprint::target_fingerprint,
    workflow::{TargetObservation, reconstruct_installation_receipt},
};
use storage::authoring::Clock as _;
use storage::{
    LibraryError,
    authoring::{InstallationPrecondition, LibraryWriteSession, SystemDependencies},
    library_store::OperationLedgerState,
};

impl SqliteLibraryBackend {
    /// Closes the interrupted operations a person has nothing to decide about: those whose
    /// inspection proves they finished or changed nothing, and those that change only the
    /// Library. The rest stay for review. Returns whether any was closed. One pass closes a few
    /// at most, and looks past those that wait for review, however many there are.
    pub(super) fn settle_interrupted_operations(&self) -> bool {
        const CLOSED_PER_PASS: usize = 32;
        let Ok(records) = self.with_index_store(|store| {
            store.operations(Some(OperationLedgerState::RecoveryRequired))
        }) else {
            return false;
        };
        let mut closed = 0;
        for record in records {
            if closed == CLOSED_PER_PASS {
                break;
            }
            let recommendation = self
                .inspect_operation(&record)
                .map_or(RecoveryRecommendation::Review, |inspection| {
                    inspection.recommendation
                });
            let (resolution, reason) = match recommendation {
                RecoveryRecommendation::Complete => (
                    RecoveryResolution::Complete,
                    "interrupted; its whole change was found in place",
                ),
                RecoveryRecommendation::Failed => (
                    RecoveryResolution::Failed,
                    "interrupted before it changed anything",
                ),
                RecoveryRecommendation::Review if recovery::changes_only_the_library(&record) => (
                    RecoveryResolution::Failed,
                    "interrupted; it changes only the Library, which holds all or none of it",
                ),
                RecoveryRecommendation::Review => continue,
            };
            match self.resolve_recovery(&record.operation_id, resolution, reason) {
                Ok(_) => closed += 1,
                Err(error) => {
                    tracing::warn!(operation_id = %record.operation_id, error = %error,
                        "an interrupted operation was not closed; it waits for review");
                }
            }
        }
        closed > 0
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn resolve_recovery(
        &self,
        operation_id: &str,
        resolution: RecoveryResolution,
        reason: &str,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let reason = reason.trim();
        if operation_id.trim().is_empty() {
            return Err(SqliteLibraryBackendError::invalid(
                "recovery operation identity must not be empty",
            ));
        }
        if reason.is_empty() {
            return Err(SqliteLibraryBackendError::invalid(
                "recovery resolution requires a review reason",
            ));
        }
        if reason.len() > 4_096 {
            return Err(SqliteLibraryBackendError::invalid(
                "recovery resolution reason is too long",
            ));
        }
        let recovery_record = self
            .with_index_store(|store| store.operation(operation_id))?
            .ok_or_else(|| {
                SqliteLibraryBackendError::invalid(format!(
                    "recovery operation {operation_id} was not found"
                ))
            })?;
        // Every resolution that records the operation failed must first see an inspection that
        // does not recommend Complete: a durable change is never recorded as failed. Evidence is
        // validated inside each resolution that depends on it rather than up front so invalid or
        // unreadable evidence cannot lock out Failed/Cancelled as the way out.
        if matches!(
            resolution,
            RecoveryResolution::Failed
                | RecoveryResolution::Cancelled
                | RecoveryResolution::RestorePrevious
                | RecoveryResolution::CleanupStaged
        ) {
            match self.inspect_operation(&recovery_record) {
                Ok(inspection) if inspection.recommendation == RecoveryRecommendation::Complete => {
                    return Err(recovery::invalid_recovery_details(
                        "the operation's change is durable; resolve it as complete",
                    ));
                }
                // Evidence that can never be read (invalid or no longer resolvable details)
                // cannot prove completion either, so failure stays available as the way out.
                Ok(_) | Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(_))) => {}
                // Anything else (a busy Library, I/O) may pass on retry: fail closed with the
                // original, retryable error.
                Err(error) => return Err(error),
            }
        }
        let kind = recovery_record.kind.as_str();
        if recovery::is_removal(kind) && resolution == RecoveryResolution::Complete {
            let details = recovery::operation_details(&recovery_record)?;
            let inspection = recovery::removal_inspection(self, &recovery_record, &details)?;
            if inspection.recommendation != RecoveryRecommendation::Complete {
                return Err(recovery::invalid_recovery_details(
                    "removal completion is not proven; inspect native artifacts and metadata before resolving it",
                ));
            }
        }
        match resolution {
            RecoveryResolution::Complete if kind == super::operation_kinds::INSTALL => {
                let _ = recovery::operation_details(&recovery_record)?;
                self.ensure_install_journal_clear(&recovery_record.details_json)?;
                self.repair_install_receipt(&recovery_record.details_json)?;
            }
            RecoveryResolution::Complete
                if kind == super::operation_kinds::INSTALL_LINKED_GROUP =>
            {
                let details = recovery::operation_details(&recovery_record)?;
                if self.inspect_operation(&recovery_record)?.recommendation
                    != RecoveryRecommendation::Complete
                {
                    return Err(recovery::invalid_recovery_details(
                        "linked group completion is not proven",
                    ));
                }
                self.repair_linked_group(&details)?;
            }
            RecoveryResolution::Complete
                if kind == super::operation_kinds::CLEAR_ACTIVITY_HISTORY =>
            {
                let details = recovery::operation_details(&recovery_record)?;
                let effective_at_ms = details
                    .get("effectiveAtMs")
                    .and_then(serde_json::Value::as_i64)
                    .filter(|value| *value >= 0)
                    .ok_or_else(|| {
                        recovery::invalid_recovery_details(
                            "activity history clear baseline is missing or invalid",
                        )
                    })?;
                let persisted = self.with_index_store(|store| store.activity_history_start_ms())?;
                if persisted.is_none_or(|value| value < effective_at_ms) {
                    self.with_index_store(|store| {
                        store.clear_activity_history(effective_at_ms).map(|_| ())
                    })?;
                }
            }
            RecoveryResolution::Complete => {
                let _ = recovery::operation_details(&recovery_record)?;
            }
            RecoveryResolution::RestorePrevious => {
                if kind != super::operation_kinds::INSTALL {
                    return Err(SqliteLibraryBackendError::invalid(
                        "restore-previous recovery is only valid for install operations",
                    ));
                }
                let _ = recovery::operation_details(&recovery_record)?;
                self.resolve_install_journal(
                    &recovery_record.details_json,
                    JournalRecoveryPlan::RestorePrevious,
                )?;
            }
            RecoveryResolution::CleanupStaged => {
                if kind != super::operation_kinds::INSTALL {
                    return Err(SqliteLibraryBackendError::invalid(
                        "cleanup-staged recovery is only valid for install operations",
                    ));
                }
                let _ = recovery::operation_details(&recovery_record)?;
                self.resolve_install_journal(
                    &recovery_record.details_json,
                    JournalRecoveryPlan::CleanupStaged,
                )?;
            }
            RecoveryResolution::FinalizeCommitted
                if kind == super::operation_kinds::INSTALL_LINKED_GROUP =>
            {
                // The owner's swap committed; finalise its journal, then complete the group as
                // a `Complete` resolution would.
                let details = recovery::operation_details(&recovery_record)?;
                let (plan, resource, bundle, _) = self.linked_group_recovery_context(&details)?;
                self.harness_target_gateway
                    .resolve_install_recovery(
                        &resource,
                        &bundle,
                        &plan.owner_target,
                        &plan.owner_plan,
                        JournalRecoveryPlan::FinalizeCommitted,
                    )
                    .map_err(SqliteLibraryBackendError::Harness)?;
                if self.inspect_operation(&recovery_record)?.recommendation
                    != RecoveryRecommendation::Complete
                {
                    return Err(recovery::invalid_recovery_details(
                        "linked group completion is not proven",
                    ));
                }
                self.repair_linked_group(&details)?;
            }
            RecoveryResolution::FinalizeCommitted => {
                if kind != super::operation_kinds::INSTALL {
                    return Err(SqliteLibraryBackendError::invalid(
                        "finalize-committed recovery is only valid for install operations",
                    ));
                }
                let _ = recovery::operation_details(&recovery_record)?;
                self.resolve_install_journal(
                    &recovery_record.details_json,
                    JournalRecoveryPlan::FinalizeCommitted,
                )?;
                self.repair_install_receipt(&recovery_record.details_json)?;
            }
            RecoveryResolution::Failed | RecoveryResolution::Cancelled
                if kind == super::operation_kinds::INSTALL =>
            {
                match recovery::operation_details(&recovery_record) {
                    Ok(details) => self.restore_interrupted_replacement(&details)?,
                    Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(_))) => {}
                    Err(error) => return Err(error),
                }
            }
            RecoveryResolution::Failed | RecoveryResolution::Cancelled => {}
        }
        let ledger_state = match resolution {
            RecoveryResolution::Complete | RecoveryResolution::FinalizeCommitted => {
                OperationLedgerState::Complete
            }
            RecoveryResolution::Failed
            | RecoveryResolution::Cancelled
            | RecoveryResolution::RestorePrevious
            | RecoveryResolution::CleanupStaged => OperationLedgerState::Failed,
        };
        self.with_index_store(|store| {
            store
                .resolve_recovery(operation_id, ledger_state, Some(reason))
                .map(|_| ())
        })?;
        Ok(MutationOutcome::RecoveryResolved {
            operation_id: operation_id.to_owned(),
            resolution,
        })
    }

    fn repair_linked_group(
        &self,
        details: &serde_json::Value,
    ) -> Result<(), SqliteLibraryBackendError> {
        let _session = LibraryWriteSession::acquire(&self.data_root)?;
        let (plan, resource, bundle, receipts) = self.linked_group_recovery_context(details)?;
        match receipts {
            PairReceipts::Recorded => return Ok(()),
            PairReceipts::Partial => {
                return Err(recovery::invalid_recovery_details(
                    "linked group receipts are incomplete",
                ));
            }
            PairReceipts::Absent => {}
        }
        let alias = &plan.aliases[0];
        if self.harness_target_gateway.inspect_install_plan(
            &resource,
            &bundle,
            &plan.owner_target,
            &plan.owner_plan,
        )? != TargetObservation::InSync
        {
            return Err(recovery::invalid_recovery_details(
                "linked owner is not verified",
            ));
        }
        let now = SystemDependencies.now();
        let mut owner_receipt = reconstruct_installation_receipt(
            &resource,
            &bundle,
            &plan.owner_target,
            &plan.owner_plan,
            None,
            &now,
        )?;
        owner_receipt.id = domain::identifiers::InstallationId::try_new(plan.owner_plan.id.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let expected_link = harnesses::linked_delivery::link_from_owner(
            &resource,
            &bundle,
            &alias.target,
            &plan.owner_target,
            &owner_receipt,
        )?;
        if alias.plan.linked_alias.as_ref() != Some(&expected_link) {
            return Err(recovery::invalid_recovery_details(
                "linked owner no longer matches the reviewed alias",
            ));
        }
        let alias_receipt = match self.harness_target_gateway.inspect_install_plan(
            &resource,
            &bundle,
            &alias.target,
            &alias.plan,
        )? {
            TargetObservation::InSync => harnesses::linked_delivery::reconstruct_linked_receipt(
                &resource,
                &bundle,
                &alias.target,
                &self.harness_environment,
                &alias.plan,
                None,
                &now,
            )?,
            TargetObservation::Missing => self.harness_target_gateway.apply(
                &resource,
                &bundle,
                &alias.target,
                &alias.plan,
                None,
                &now,
            )?,
            TargetObservation::Modified => {
                return Err(recovery::invalid_recovery_details("linked alias changed"));
            }
        };
        self.with_index_store(|store| {
            store.record_installations_authoritative(vec![
                (
                    owner_receipt,
                    plan.owner_target.clone(),
                    InstallationPrecondition {
                        expected_bundle_digest: resource.bundle_digest.to_string(),
                        expected_target_root: plan.owner_target.root_path.clone(),
                    },
                ),
                (
                    alias_receipt,
                    alias.target.clone(),
                    InstallationPrecondition {
                        expected_bundle_digest: resource.bundle_digest.to_string(),
                        expected_target_root: alias.target.root_path.clone(),
                    },
                ),
            ])
        })?;
        Ok(())
    }

    fn restore_interrupted_replacement(
        &self,
        details: &serde_json::Value,
    ) -> Result<(), SqliteLibraryBackendError> {
        let Ok(context) = self.observed_install_recovery_context(details) else {
            return Ok(());
        };
        harnesses::linked_delivery::restore_interrupted_replacement(
            &context.resource,
            &context.target,
            &context.plan,
        )
        .map_err(SqliteLibraryBackendError::Harness)
    }

    fn resolve_install_journal(
        &self,
        details_json: &str,
        recovery_plan: JournalRecoveryPlan,
    ) -> Result<(), SqliteLibraryBackendError> {
        let details: serde_json::Value = serde_json::from_str(details_json).map_err(|source| {
            recovery::invalid_recovery_details(&format!(
                "install recovery details are invalid: {source}"
            ))
        })?;
        let context = self.install_recovery_context(&details)?;
        if !context.target.supports_kind(context.resource.kind)
            || !supports_resource_kind(context.target.harness, context.resource.kind)
        {
            return Err(recovery::invalid_recovery_details(
                "install target does not support the Resource kind",
            ));
        }
        self.harness_target_gateway
            .resolve_install_recovery(
                &context.resource,
                &context.files,
                &context.target,
                &context.plan,
                recovery_plan,
            )
            .map_err(SqliteLibraryBackendError::Harness)
    }

    fn ensure_install_journal_clear(
        &self,
        details_json: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        let details: serde_json::Value = serde_json::from_str(details_json).map_err(|source| {
            recovery::invalid_recovery_details(&format!(
                "install recovery details are invalid: {source}"
            ))
        })?;
        let context = self.install_recovery_context(&details)?;
        let journal_plan = recovery::inspect_install_journal(
            &self.harness_target_gateway,
            &context.resource,
            &context.files,
            &context.target,
            &context.plan,
        );
        if journal_plan != RecoveryJournalPlan::None {
            return Err(SqliteLibraryBackendError::invalid(format!(
                "install journal requires explicit {journal_plan:?} resolution before completion"
            )));
        }
        Ok(())
    }

    fn repair_install_receipt(&self, details_json: &str) -> Result<(), SqliteLibraryBackendError> {
        let details: serde_json::Value = serde_json::from_str(details_json).map_err(|source| {
            recovery::invalid_recovery_details(&format!(
                "install recovery details are invalid: {source}"
            ))
        })?;
        let context = self.install_recovery_context(&details)?;
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        if context.plan.shared_source.is_some() {
            return self.record_shared_delivery(
                &mut session,
                &context.resource,
                &context.files,
                &context.target,
                &context.plan,
            );
        }
        // An interrupted update still has the last version's receipt: only one that records this
        // plan's files says the install finished.
        if context.plan.linked_alias.is_none()
            && context.existing_receipt.as_ref().is_some_and(|receipt| {
                receipt.digest == harnesses::workflow::planned_target_fingerprint(&context.plan)
            })
        {
            return Ok(());
        }
        if !context.target.supports_kind(context.resource.kind)
            || !supports_resource_kind(context.target.harness, context.resource.kind)
        {
            return Err(recovery::invalid_recovery_details(
                "install target does not support the Resource kind",
            ));
        }
        let installation = if context.plan.linked_alias.is_some() {
            // An interrupted Replace: make its link and drop the reviewed file it moved aside.
            harnesses::linked_delivery::finish_interrupted_replacement(
                &context.resource,
                &context.files,
                &context.target,
                &self.harness_environment,
                &context.plan,
            )?;
            match self.harness_target_gateway.inspect_install_plan(
                &context.resource,
                &context.files,
                &context.target,
                &context.plan,
            )? {
                TargetObservation::Missing
                    if context.plan.expected_target_fingerprint == target_fingerprint(&[]) =>
                {
                    self.harness_target_gateway.apply(
                        &context.resource,
                        &context.files,
                        &context.target,
                        &context.plan,
                        context.existing_receipt.as_ref(),
                        &SystemDependencies.now(),
                    )?
                }
                TargetObservation::InSync => {
                    harnesses::linked_delivery::reconstruct_linked_receipt(
                        &context.resource,
                        &context.files,
                        &context.target,
                        &self.harness_environment,
                        &context.plan,
                        context.existing_receipt.as_ref(),
                        &SystemDependencies.now(),
                    )?
                }
                TargetObservation::Missing | TargetObservation::Modified => {
                    return Err(recovery::invalid_recovery_details(
                        "linked target changed after the recorded install plan",
                    ));
                }
            }
        } else {
            reconstruct_installation_receipt(
                &context.resource,
                &context.files,
                &context.target,
                &context.plan,
                context.existing_receipt.as_ref(),
                &SystemDependencies.now(),
            )?
        };
        self.with_index_store(|store| {
            store.record_installation_authoritative(
                installation,
                &context.target,
                &InstallationPrecondition {
                    expected_bundle_digest: context.resource.bundle_digest.to_string(),
                    expected_target_root: context.target.root_path.clone(),
                },
            )
        })?;
        // The interrupted install had written the new copy but not yet taken the former one away.
        if let Some(former) = context
            .existing_receipt
            .filter(|former| Self::is_former_copy(&context.resource, former, &context.target))
        {
            harnesses::workflow::retire_moved_artifact(&context.target, &former);
        }
        Ok(())
    }
}
