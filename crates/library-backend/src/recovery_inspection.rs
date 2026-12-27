//! Read-only inspection of interrupted operations and their recommended resolutions.

use super::installation::InstallMetadata;
use super::recovery::{Observed, recommend};
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, recovery};
use domain::harness::HarnessId;
use engine::{
    canonical_bundle::CanonicalBundle,
    recovery::{
        RecoveryInspection, RecoveryJournalPlan, RecoveryReceiptObservation,
        RecoveryRecommendation, RecoveryTargetObservation,
    },
};
use harnesses::{
    adapter::supports_resource_kind, fingerprint::target_fingerprint, workflow::TargetObservation,
};
use storage::library_store::LibraryStore;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PairReceipts {
    Absent,
    Recorded,
    Partial,
}

impl PairReceipts {
    fn classify(
        plan: &domain::installation::LinkedInstallGroupPlan,
        receipts: &[domain::installation::InstallationReceipt],
    ) -> Self {
        let alias = &plan.aliases[0];
        let at_pair = receipts
            .iter()
            .filter(|receipt| {
                receipt.target_id == plan.owner_target.id || receipt.target_id == alias.target.id
            })
            .collect::<Vec<_>>();
        let owner = at_pair.iter().any(|receipt| {
            receipt.id == plan.owner_plan.id
                && receipt.target_id == plan.owner_target.id
                && receipt.linked_alias.is_none()
        });
        let link = at_pair.iter().any(|receipt| {
            receipt.target_id == alias.target.id && receipt.linked_alias == alias.plan.linked_alias
        });
        match at_pair.len() {
            0 => Self::Absent,
            2 if owner && link => Self::Recorded,
            _ => Self::Partial,
        }
    }
}

pub(super) struct InstallRecoveryContext {
    pub(super) plan: domain::installation::InstallPlan,
    pub(super) resource: domain::resource::Resource,
    pub(super) target: domain::installation::HarnessTarget,
    pub(super) files: CanonicalBundle,
    pub(super) existing_receipt: Option<domain::installation::InstallationReceipt>,
}

impl SqliteLibraryBackend {
    pub(super) fn install_recovery_context(
        &self,
        details: &serde_json::Value,
    ) -> Result<InstallRecoveryContext, SqliteLibraryBackendError> {
        let context = self.observed_install_recovery_context(details)?;
        self.validate_linked_owner(
            &context.resource,
            &context.files,
            &context.target,
            &context.plan,
        )?;
        Ok(context)
    }

    pub(super) fn observed_install_recovery_context(
        &self,
        details: &serde_json::Value,
    ) -> Result<InstallRecoveryContext, SqliteLibraryBackendError> {
        let plan: domain::installation::InstallPlan = serde_json::from_value(
            details
                .get("plan")
                .cloned()
                .ok_or_else(|| recovery::invalid_recovery_details("install plan is missing"))?,
        )
        .map_err(|source| {
            recovery::invalid_recovery_details(&format!("install plan is invalid: {source}"))
        })?;
        let InstallMetadata {
            resource,
            persisted_target,
            existing_receipt,
            projects,
            files,
        } = self.load_install_metadata(&plan)?;
        let target = self
            .resolve_current_install_target(
                &plan.target_id,
                &resource,
                persisted_target,
                projects,
                existing_receipt.as_ref(),
            )
            .ok_or_else(|| recovery::invalid_recovery_details("install target is missing"))?;
        Ok(InstallRecoveryContext {
            plan,
            resource,
            target,
            files,
            existing_receipt,
        })
    }

    /// [`Self::inspect_operation`] of an operation by its id, naming its Resource for the person
    /// who reviews it.
    pub(super) fn inspect_for_review(
        &self,
        operation_id: &str,
    ) -> Result<RecoveryInspection, SqliteLibraryBackendError> {
        let record = self
            .with_index_store(|store| store.operation(operation_id))?
            .ok_or_else(|| {
                SqliteLibraryBackendError::invalid(format!(
                    "recovery operation {operation_id} was not found"
                ))
            })?;
        let mut inspection = self.inspect_operation(&record)?;
        let details = recovery::operation_details(&record)?;
        let plan = details.get("plan");
        let resource_id = details
            .get("resourceId")
            .or_else(|| plan.and_then(|plan| plan.get("resourceId")))
            .and_then(serde_json::Value::as_str);
        if let Some(resource_id) = resource_id {
            inspection.resource_name = self
                .with_index_store(|store| store.resource_metadata(resource_id))?
                .map(|resource| resource.name.clone());
        }
        Ok(inspection)
    }

    pub(super) fn inspect_operation(
        &self,
        record: &storage::library_store::OperationRecord,
    ) -> Result<RecoveryInspection, SqliteLibraryBackendError> {
        let details = recovery::operation_details(record)?;
        if recovery::is_removal(&record.kind) {
            return recovery::removal_inspection(self, record, &details);
        }
        let mutation = record.kind.as_str();
        let (target, receipt, journal, recommendation, explanation) = match mutation {
            super::operation_kinds::INSTALL => self.inspect_install_recovery(&details)?,
            super::operation_kinds::INSTALL_LINKED_GROUP => {
                self.inspect_linked_group_recovery(&details)?
            }
            super::operation_kinds::CLEAR_ACTIVITY_HISTORY => {
                self.inspect_activity_history_recovery(&details)?
            }
            _ => (
                RecoveryTargetObservation::NotApplicable,
                RecoveryReceiptObservation::NotApplicable,
                RecoveryJournalPlan::NotApplicable,
                recommend(Observed::Unclear),
                "This operation has no native target evidence; review its durable result manually."
                    .to_owned(),
            ),
        };
        Ok(RecoveryInspection {
            operation_id: record.operation_id.clone(),
            kind: record.kind.clone(),
            resource_name: None,
            ledger_state: record.state.wire_name().to_owned(),
            target,
            receipt,
            journal,
            recommendation,
            explanation,
        })
    }

    fn inspect_activity_history_recovery(
        &self,
        details: &serde_json::Value,
    ) -> Result<
        (
            RecoveryTargetObservation,
            RecoveryReceiptObservation,
            RecoveryJournalPlan,
            RecoveryRecommendation,
            String,
        ),
        SqliteLibraryBackendError,
    > {
        let expected = details
            .get("effectiveAtMs")
            .and_then(serde_json::Value::as_i64)
            .filter(|value| *value >= 0)
            .ok_or_else(|| {
                recovery::invalid_recovery_details(
                    "activity history clear baseline is missing or invalid",
                )
            })?;
        let persisted = self.with_index_store(|store| store.activity_history_start_ms())?;
        let recommendation = recommend(if persisted.is_some_and(|value| value >= expected) {
            Observed::Done
        } else {
            Observed::Untouched
        });
        let explanation = format!(
            "Activity history clear evidence: persisted baseline is {persisted:?}; requested baseline is {expected}."
        );
        Ok((
            RecoveryTargetObservation::NotApplicable,
            RecoveryReceiptObservation::NotApplicable,
            RecoveryJournalPlan::NotApplicable,
            recommendation,
            explanation,
        ))
    }

    pub(super) fn inspect_install_recovery(
        &self,
        details: &serde_json::Value,
    ) -> Result<
        (
            RecoveryTargetObservation,
            RecoveryReceiptObservation,
            RecoveryJournalPlan,
            RecoveryRecommendation,
            String,
        ),
        SqliteLibraryBackendError,
    > {
        let context = self.observed_install_recovery_context(details)?;
        let InstallRecoveryContext {
            plan,
            resource,
            target,
            files,
            existing_receipt,
        } = context;
        let receipt_observation = if plan.shared_source.is_some() {
            RecoveryReceiptObservation::NotApplicable
        } else if let Some(link) = &plan.linked_alias {
            if existing_receipt.as_ref().is_some_and(|receipt| {
                receipt.linked_alias.as_ref() == Some(link)
                    && receipt.resource_id == resource.id
                    && receipt.target_id == target.id
            }) {
                RecoveryReceiptObservation::Present
            } else {
                RecoveryReceiptObservation::Missing
            }
        } else if existing_receipt.is_some() {
            RecoveryReceiptObservation::Present
        } else {
            RecoveryReceiptObservation::Missing
        };
        let journal_plan = recovery::inspect_install_journal(
            &self.harness_target_gateway,
            &resource,
            &files,
            &target,
            &plan,
        );
        let target_observation = if target.available
            && target.supports_kind(resource.kind)
            && supports_resource_kind(target.harness, resource.kind)
        {
            match self
                .harness_target_gateway
                .inspect_install_plan(&resource, &files, &target, &plan)
            {
                Ok(TargetObservation::InSync) => RecoveryTargetObservation::InSync,
                Ok(TargetObservation::Missing) => RecoveryTargetObservation::Missing,
                Ok(TargetObservation::Modified) => RecoveryTargetObservation::Modified,
                Err(_) => RecoveryTargetObservation::Blocked,
            }
        } else {
            RecoveryTargetObservation::Blocked
        };
        let recommendation = recommend(
            match (journal_plan, target_observation, receipt_observation) {
                (RecoveryJournalPlan::None, RecoveryTargetObservation::InSync, _)
                    if plan.shared_source.is_some() =>
                {
                    Observed::Done
                }
                (
                    RecoveryJournalPlan::None,
                    RecoveryTargetObservation::InSync,
                    RecoveryReceiptObservation::Present,
                ) => Observed::Done,
                (
                    RecoveryJournalPlan::None,
                    RecoveryTargetObservation::InSync,
                    RecoveryReceiptObservation::Missing,
                ) if plan.linked_alias.is_some() => Observed::Done,
                (
                    RecoveryJournalPlan::None,
                    RecoveryTargetObservation::Missing,
                    RecoveryReceiptObservation::Missing,
                ) if plan.linked_alias.is_some()
                    && (plan.expected_target_fingerprint == target_fingerprint(&[])
                        || self.replace_awaits_link(&resource, &files, &target, &plan)) =>
                {
                    Observed::Done
                }
                (
                    RecoveryJournalPlan::None,
                    RecoveryTargetObservation::Missing,
                    RecoveryReceiptObservation::Missing,
                ) => Observed::Untouched,
                (_, _, _) => Observed::Unclear,
            },
        );
        let explanation = if plan.shared_source.is_some() {
            format!(
                "Shared source evidence: target is {target_observation:?}; journal plan is {journal_plan:?}. Completion verifies and records all source baselines."
            )
        } else {
            format!(
                "Install evidence: target is {target_observation:?}; receipt is {receipt_observation:?}; journal plan is {journal_plan:?}."
            )
        };
        Ok((
            target_observation,
            receipt_observation,
            journal_plan,
            recommendation,
            explanation,
        ))
    }

    /// A Replace interrupted between moving the reviewed file aside and making the link is
    /// finished as an empty linked target is: the reviewed bytes wait at its quarantine.
    fn replace_awaits_link(
        &self,
        resource: &domain::resource::Resource,
        files: &CanonicalBundle,
        target: &domain::installation::HarnessTarget,
        plan: &domain::installation::InstallPlan,
    ) -> bool {
        harnesses::linked_delivery::replacement_awaits_link(
            resource,
            files,
            target,
            &self.harness_environment,
            plan,
        )
        .unwrap_or(false)
    }

    pub(super) fn linked_group_recovery_context(
        &self,
        details: &serde_json::Value,
    ) -> Result<
        (
            domain::installation::LinkedInstallGroupPlan,
            domain::resource::Resource,
            CanonicalBundle,
            PairReceipts,
        ),
        SqliteLibraryBackendError,
    > {
        let plan: domain::installation::LinkedInstallGroupPlan =
            serde_json::from_value(details.get("plan").cloned().ok_or_else(|| {
                recovery::invalid_recovery_details("linked group plan is missing")
            })?)
            .map_err(|error| {
                recovery::invalid_recovery_details(&format!(
                    "linked group plan is invalid: {error}"
                ))
            })?;
        if plan.aliases.len() != 1 || plan.owner_target.harness != HarnessId::Codex {
            return Err(recovery::invalid_recovery_details(
                "linked group shape is invalid",
            ));
        }
        let engine::target_application::DeliveryBundle {
            resource, bundle, ..
        } = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, &plan.resource_id)
            })?
            .ok_or_else(|| recovery::invalid_recovery_details("linked resource is missing"))?;
        if self
            .check_resource_precondition(
                &resource,
                &domain::lineage::Precondition::HeadAndBundle {
                    head: plan.expected_head_revision_id.clone(),
                    bundle_digest: plan.expected_bundle_digest.clone(),
                },
            )
            .is_err()
            || !matches!(
                resource.kind,
                domain::resource::ResourceKind::Instruction | domain::resource::ResourceKind::Skill
            )
        {
            return Err(recovery::invalid_recovery_details(
                "linked resource revision changed",
            ));
        }
        let mut snapshot = self.with_index_store(LibraryStore::authoritative_snapshot)?;
        self.apply_inventory(&mut snapshot);
        if !snapshot.targets.contains(&plan.owner_target)
            || !snapshot.targets.contains(&plan.aliases[0].target)
            || !plan.owner_target.available
            || !plan.aliases[0].target.available
        {
            return Err(recovery::invalid_recovery_details("linked targets changed"));
        }
        let receipts = snapshot
            .installation_receipts
            .into_iter()
            .filter(|receipt| receipt.resource_id == resource.id)
            .collect::<Vec<_>>();
        let receipts = PairReceipts::classify(&plan, &receipts);
        Ok((plan, resource, bundle, receipts))
    }

    fn inspect_linked_group_recovery(
        &self,
        details: &serde_json::Value,
    ) -> Result<
        (
            RecoveryTargetObservation,
            RecoveryReceiptObservation,
            RecoveryJournalPlan,
            RecoveryRecommendation,
            String,
        ),
        SqliteLibraryBackendError,
    > {
        let (plan, resource, bundle, receipts) = self.linked_group_recovery_context(details)?;
        let alias = &plan.aliases[0];
        let journal = recovery::inspect_install_journal(
            &self.harness_target_gateway,
            &resource,
            &bundle,
            &plan.owner_target,
            &plan.owner_plan,
        );
        let owner = self.harness_target_gateway.inspect_install_plan(
            &resource,
            &bundle,
            &plan.owner_target,
            &plan.owner_plan,
        );
        let linked = self.harness_target_gateway.inspect_install_plan(
            &resource,
            &bundle,
            &alias.target,
            &alias.plan,
        );
        let receipt = if receipts == PairReceipts::Recorded {
            RecoveryReceiptObservation::Present
        } else {
            RecoveryReceiptObservation::Missing
        };
        let recommendation = recommend(
            if journal != RecoveryJournalPlan::None || receipts == PairReceipts::Partial {
                Observed::Unclear
            } else {
                match (&owner, &linked) {
                    (
                        Ok(TargetObservation::InSync),
                        Ok(TargetObservation::InSync | TargetObservation::Missing),
                    ) => Observed::Done,
                    (Ok(TargetObservation::Missing), Ok(TargetObservation::Missing))
                        if receipts == PairReceipts::Absent =>
                    {
                        Observed::Untouched
                    }
                    _ => Observed::Unclear,
                }
            },
        );
        let target = match (&owner, &linked) {
            (Ok(TargetObservation::InSync), Ok(TargetObservation::InSync)) => {
                RecoveryTargetObservation::InSync
            }
            (Ok(TargetObservation::Missing), Ok(TargetObservation::Missing)) => {
                RecoveryTargetObservation::Missing
            }
            (Err(_), _) | (_, Err(_)) => RecoveryTargetObservation::Blocked,
            _ => RecoveryTargetObservation::Modified,
        };
        Ok((
            target,
            receipt,
            journal,
            recommendation,
            format!(
                "Linked install evidence: Codex owner is {owner:?}; Claude Code link is {linked:?}; receipts are {receipt:?}."
            ),
        ))
    }
}
