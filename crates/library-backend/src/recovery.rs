//! Recovery inspection and durable recovery-detail validation for the `SQLite` backend.

use domain::{
    installation::{HarnessTarget, InstallPlan},
    resource::Resource,
};
use engine::{
    canonical_bundle::CanonicalBundle,
    recovery::{RecoveryJournalPlan, RecoveryRecommendation},
};
use harnesses::{adapter::supports_resource_kind, filesystem::JournalRecoveryPlan};

use super::SqliteLibraryBackendError;

const MAX_REMOVAL_EVIDENCE_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn inspect_install_journal(
    gateway: &harnesses::capability::NativeHarnessTargetGateway,
    resource: &Resource,
    files: &CanonicalBundle,
    target: &HarnessTarget,
    plan: &InstallPlan,
) -> RecoveryJournalPlan {
    if !target.available {
        return RecoveryJournalPlan::Review;
    }
    if !target.supports_kind(resource.kind)
        || !supports_resource_kind(target.harness, resource.kind)
    {
        return RecoveryJournalPlan::NotApplicable;
    }
    gateway
        .inspect_install_recovery(resource, files, target, plan)
        .map_or(RecoveryJournalPlan::Review, |inspection| {
            match inspection.plan {
                JournalRecoveryPlan::None => RecoveryJournalPlan::None,
                JournalRecoveryPlan::CleanupStaged => RecoveryJournalPlan::CleanupStaged,
                JournalRecoveryPlan::RestorePrevious => RecoveryJournalPlan::RestorePrevious,
                JournalRecoveryPlan::FinalizeCommitted => RecoveryJournalPlan::FinalizeCommitted,
                JournalRecoveryPlan::Review => RecoveryJournalPlan::Review,
            }
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Observed {
    /// The operation's durable result is visible.
    Done,
    Untouched,
    Unclear,
}

/// The recovery table. Each kind's inspection reduces what it reads on disk and in the authority
/// to one [`Observed`]; the recommendation follows from that alone:
///
/// | kind                     | `Done` → Complete                                              | `Untouched` → Failed                   |
/// |--------------------------|----------------------------------------------------------------|----------------------------------------|
/// | `install`                | no journal, target in sync, receipt present (linked or shared: target in sync; an empty linked target missing) | no journal, target and receipt missing |
/// | `install-linked-group`   | no journal, owner in sync, link in sync or missing, no stray receipts | no journal, both missing, no receipts |
/// | `remove-availability`    | its `availability-removal-<id>` history row is in the authority | artifacts and revision as reviewed    |
/// | `delete-resource`        | Resource gone, and no other ledger row deletes it              | artifacts and revision as reviewed     |
/// | `clear-activity-history` | persisted baseline reaches the requested one                   | it does not                            |
/// | any other kind           | —                                                              | —                                      |
///
/// Everything else is `Unclear` → Review. A Complete recommendation also bars Failed and
/// Cancelled: a change proven durable is never recorded as failed.
///
/// A refresh applies Complete and Failed itself, and closes an `Unclear` operation of another
/// kind that changes only the Library: its one transaction is there whole or not at all, and the
/// ledger does not say which. What is left waits for the person.
pub(super) const fn recommend(observed: Observed) -> RecoveryRecommendation {
    match observed {
        Observed::Done => RecoveryRecommendation::Complete,
        Observed::Untouched => RecoveryRecommendation::Failed,
        Observed::Unclear => RecoveryRecommendation::Review,
    }
}

pub(crate) fn invalid_recovery_details(message: &str) -> SqliteLibraryBackendError {
    SqliteLibraryBackendError::invalid(format!("recovery operation details are invalid: {message}"))
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RemovalKind {
    RemoveAvailability,
    DeleteResource,
}

impl RemovalKind {
    const fn name(self) -> &'static str {
        match self {
            Self::RemoveAvailability => super::operation_kinds::REMOVE_AVAILABILITY,
            Self::DeleteResource => super::operation_kinds::DELETE_RESOURCE,
        }
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemovalEvidence {
    mutation: RemovalKind,
    version: u8,
    resource_id: String,
    expected_bundle_digest: String,
    expected_head_revision_id: String,
    artifacts: Vec<RemovalArtifact>,
}

const REMOVAL_EVIDENCE_VERSION: u8 = 2;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemovalArtifact {
    artifact_id: String,
    expected_fingerprint: Option<String>,
    installation_ids: Vec<String>,
    source_ids: Vec<String>,
    source_aliases: Vec<bool>,
    state: RemovalState,
}

impl RemovalArtifact {
    fn has_unrecorded(&self) -> bool {
        self.source_ids
            .iter()
            .any(|id| id.starts_with(engine::insights::deletion::UNRECORDED_SOURCE))
    }

    /// Whether nothing in the Library records it.
    fn is_unrecorded(&self) -> bool {
        self.installation_ids.is_empty()
            && self
                .source_ids
                .iter()
                .all(|id| id.starts_with(engine::insights::deletion::UNRECORDED_SOURCE))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RemovalState {
    Clean,
    Missing,
    Modified,
    ConfirmedChanged,
    Blocked,
}

impl From<engine::insights::deletion::DeletionArtifactState> for RemovalState {
    fn from(state: engine::insights::deletion::DeletionArtifactState) -> Self {
        match state {
            engine::insights::deletion::DeletionArtifactState::Clean => Self::Clean,
            engine::insights::deletion::DeletionArtifactState::Missing => Self::Missing,
            engine::insights::deletion::DeletionArtifactState::Modified => Self::Modified,
            engine::insights::deletion::DeletionArtifactState::ConfirmedChanged => {
                Self::ConfirmedChanged
            }
            engine::insights::deletion::DeletionArtifactState::Blocked => Self::Blocked,
        }
    }
}

impl RemovalEvidence {
    fn valid(&self) -> bool {
        let bounded = |value: &str, limit| !value.trim().is_empty() && value.len() <= limit;
        let mut artifacts = std::collections::HashSet::new();
        let mut contributors = std::collections::HashSet::new();
        let revision_evidence = self.version == REMOVAL_EVIDENCE_VERSION
            && domain::identifiers::RevisionId::try_new(&self.expected_head_revision_id).is_ok();
        revision_evidence
            && self.artifacts.len() <= engine::insights::deletion::MAX_DELETION_PLAN_ARTIFACTS
            && (!matches!(self.mutation, RemovalKind::RemoveAvailability)
                || self.artifacts.len() == 1)
            && bounded(
                &self.expected_bundle_digest,
                engine::insights::deletion::MAX_DELETION_PRECONDITION_BYTES,
            )
            && self.artifacts.iter().all(|artifact| {
                bounded(
                    &artifact.artifact_id,
                    engine::insights::deletion::MAX_DELETION_ARTIFACT_ID_BYTES,
                ) && artifacts.insert(&artifact.artifact_id)
                    && artifact.source_ids.len() == artifact.source_aliases.len()
                    && !(artifact.source_ids.is_empty() && artifact.installation_ids.is_empty())
                    && artifact.expected_fingerprint.as_ref().is_none_or(|value| {
                        bounded(
                            value,
                            engine::insights::deletion::MAX_DELETION_FINGERPRINT_BYTES,
                        )
                    })
                    && (!matches!(
                        artifact.state,
                        RemovalState::Clean | RemovalState::ConfirmedChanged
                    ) || artifact.expected_fingerprint.is_some())
                    && artifact
                        .source_ids
                        .iter()
                        .map(|id| ("source", id))
                        .chain(artifact.installation_ids.iter().map(|id| ("receipt", id)))
                        .all(|(kind, id)| {
                            bounded(
                                id,
                                engine::insights::deletion::MAX_DELETION_ARTIFACT_ID_BYTES,
                            ) && contributors.insert((kind, id))
                        })
            })
    }
}

impl From<&engine::insights::deletion::DeletionArtifactPlan> for RemovalArtifact {
    fn from(plan: &engine::insights::deletion::DeletionArtifactPlan) -> Self {
        Self {
            artifact_id: plan.artifact_id.clone(),
            expected_fingerprint: plan.expected_fingerprint.clone(),
            installation_ids: plan.installation_ids.clone(),
            source_ids: plan.source_ids.clone(),
            source_aliases: plan.source_aliases.clone(),
            state: plan.state.into(),
        }
    }
}

pub(super) fn removal_ledger_details(
    mutation: &engine::mutations::LibraryMutation,
) -> Result<Option<(&'static str, String)>, SqliteLibraryBackendError> {
    let evidence = match mutation {
        engine::mutations::LibraryMutation::RemoveAvailability { plan } => RemovalEvidence {
            mutation: RemovalKind::RemoveAvailability,
            version: REMOVAL_EVIDENCE_VERSION,
            resource_id: plan.resource_id.as_str().to_owned(),
            expected_bundle_digest: removal_bundle_digest(&plan.precondition)?,
            expected_head_revision_id: removal_head_revision_id(&plan.precondition)?,
            artifacts: vec![RemovalArtifact::from(&plan.artifact)],
        },
        engine::mutations::LibraryMutation::DeleteResource { plan } => deletion_evidence(plan)?,
        _ => return Ok(None),
    };
    encode_removal_evidence(&evidence).map(Some)
}

pub(super) fn deletion_ledger_details(
    plan: &engine::insights::deletion::ResourceDeletionPlan,
) -> Result<(&'static str, String), SqliteLibraryBackendError> {
    encode_removal_evidence(&deletion_evidence(plan)?)
}

fn deletion_evidence(
    plan: &engine::insights::deletion::ResourceDeletionPlan,
) -> Result<RemovalEvidence, SqliteLibraryBackendError> {
    Ok(RemovalEvidence {
        mutation: RemovalKind::DeleteResource,
        version: REMOVAL_EVIDENCE_VERSION,
        resource_id: plan.resource_id.as_str().to_owned(),
        expected_bundle_digest: removal_bundle_digest(&plan.precondition)?,
        expected_head_revision_id: removal_head_revision_id(&plan.precondition)?,
        artifacts: plan.artifacts.iter().map(RemovalArtifact::from).collect(),
    })
}

fn encode_removal_evidence(
    evidence: &RemovalEvidence,
) -> Result<(&'static str, String), SqliteLibraryBackendError> {
    if !evidence.valid() {
        return Err(invalid_recovery_details(
            "removal evidence is not bounded or internally consistent",
        ));
    }
    let details = serde_json::to_string(evidence)
        .map_err(|_| invalid_recovery_details("could not encode removal evidence"))?;
    if details.len() > MAX_REMOVAL_EVIDENCE_BYTES {
        return Err(invalid_recovery_details(
            "removal evidence exceeds its byte limit",
        ));
    }
    Ok((evidence.mutation.name(), details))
}

fn removal_head_revision_id(
    precondition: &domain::lineage::Precondition,
) -> Result<String, SqliteLibraryBackendError> {
    precondition
        .head()
        .map(ToString::to_string)
        .ok_or_else(|| invalid_recovery_details("removal evidence does not pin a head revision"))
}

fn removal_bundle_digest(
    precondition: &domain::lineage::Precondition,
) -> Result<String, SqliteLibraryBackendError> {
    precondition
        .bundle_digest()
        .map(ToString::to_string)
        .ok_or_else(|| invalid_recovery_details("removal evidence does not pin a bundle digest"))
}

pub(super) fn changes_only_the_library(record: &storage::library_store::OperationRecord) -> bool {
    let details = serde_json::from_str::<serde_json::Value>(&record.details_json).ok();
    let evidence = details
        .as_ref()
        .and_then(|details| details.get("mutation"))
        .and_then(serde_json::Value::as_str);
    super::operation_kinds::changes_only_the_library(&record.kind, evidence)
}

pub(super) fn is_removal(kind: &str) -> bool {
    matches!(
        kind,
        super::operation_kinds::REMOVE_AVAILABILITY | super::operation_kinds::DELETE_RESOURCE
    )
}

pub(super) fn operation_details(
    record: &storage::library_store::OperationRecord,
) -> Result<serde_json::Value, SqliteLibraryBackendError> {
    if is_removal(&record.kind) && record.details_json.len() > MAX_REMOVAL_EVIDENCE_BYTES {
        return Err(invalid_recovery_details(
            "removal evidence exceeds its byte limit",
        ));
    }
    let details: serde_json::Value = serde_json::from_str(&record.details_json)
        .map_err(|_| invalid_recovery_details("operation evidence is not valid JSON"))?;
    if details.get("mutation").is_some_and(|mutation| {
        !mutation
            .as_str()
            .is_some_and(|mutation| super::operation_kinds::evidence_agrees(&record.kind, mutation))
    }) {
        return Err(invalid_recovery_details(
            "operation kind disagrees with its evidence",
        ));
    }
    Ok(details)
}

pub(super) fn removal_inspection(
    backend: &super::SqliteLibraryBackend,
    record: &storage::library_store::OperationRecord,
    details: &serde_json::Value,
) -> Result<engine::recovery::RecoveryInspection, SqliteLibraryBackendError> {
    let mut inspection = engine::recovery::RecoveryInspection {
        operation_id: record.operation_id.clone(),
        kind: record.kind.clone(),
        resource_name: None,
        ledger_state: record.state.wire_name().to_owned(),
        target: engine::recovery::RecoveryTargetObservation::Blocked,
        receipt: engine::recovery::RecoveryReceiptObservation::NotApplicable,
        journal: engine::recovery::RecoveryJournalPlan::Review,
        recommendation: engine::recovery::RecoveryRecommendation::Review,
        explanation: "This removal has incomplete or unsupported recovery evidence. Review the native artifacts and Library metadata manually.".to_owned(),
    };
    let Ok(evidence) = serde_json::from_value::<RemovalEvidence>(details.clone()) else {
        return Ok(inspection);
    };
    if !evidence.valid() {
        return Ok(inspection);
    }
    let Ok(resource_id) = domain::identifiers::ResourceId::try_new(evidence.resource_id.clone())
    else {
        return Ok(inspection);
    };
    let _session = storage::authoring::LibraryWriteSession::acquire(&backend.data_root)?;
    let resource = backend
        .with_authoritative_index_store_locked(|store| store.resource(resource_id.as_str()))?;
    if let Some(explanation) = removal_committed(backend, record, &evidence, resource.is_some())? {
        inspection.target = engine::recovery::RecoveryTargetObservation::Missing;
        inspection.receipt = engine::recovery::RecoveryReceiptObservation::Missing;
        inspection.recommendation = recommend(Observed::Done);
        inspection.explanation = explanation.into();
        return Ok(inspection);
    }
    let Some(resource) = resource else {
        inspection.explanation = "The Resource metadata is absent, and another operation also deleted it. Path-free removal evidence cannot prove that its former native artifacts are absent; review them manually.".into();
        return Ok(inspection);
    };
    let head = backend.with_authoritative_index_store_locked(|store| {
        Ok(store
            .resource_head(&resource_id)?
            .map(|head| head.revision_id))
    })?;
    let revision_unchanged = head.is_some_and(|head| head == evidence.expected_head_revision_id);
    if resource.bundle_digest != evidence.expected_bundle_digest || !revision_unchanged {
        inspection.explanation = "The Resource revision changed after removal was prepared. Review its current native artifacts and metadata.".into();
        return Ok(inspection);
    }
    let (_, projects, targets, receipts) =
        backend.load_resource_deletion_metadata_locked(&resource_id)?;
    let resource = if evidence
        .artifacts
        .iter()
        .any(RemovalArtifact::has_unrecorded)
    {
        backend.with_unrecorded_copies(resource, &projects, &receipts)
    } else {
        resource
    };
    let current = backend.resource_deletion_artifacts(&resource, &projects, &targets, &receipts);
    observe_removal(&evidence, &current, &mut inspection);
    Ok(inspection)
}

fn removal_committed(
    backend: &super::SqliteLibraryBackend,
    record: &storage::library_store::OperationRecord,
    evidence: &RemovalEvidence,
    resource_present: bool,
) -> Result<Option<&'static str>, SqliteLibraryBackendError> {
    match evidence.mutation {
        // Only a Resource deletion removes a Resource row. With no other deletion of this
        // Resource in the ledger, its absence is this operation's publication.
        RemovalKind::DeleteResource if !resource_present => {
            let others = backend.with_authoritative_index_store_locked(|store| {
                store.other_operations_naming_resource(
                    &record.kind,
                    &record.operation_id,
                    &evidence.resource_id,
                )
            })?;
            Ok((others == 0).then_some(
                "The Resource and its metadata are gone, and no other operation deleted it: the deletion's publication committed after every reviewed native artifact was removed.",
            ))
        }
        RemovalKind::DeleteResource => Ok(None),
        // The availability publication writes this operation's history row in the same
        // transaction. A row that has since rolled off leaves the removal for review.
        RemovalKind::RemoveAvailability => {
            let history_id = format!("availability-removal-{}", record.operation_id);
            let published = backend.with_authoritative_index_store_locked(|store| {
                Ok(store
                    .authoritative_metadata_snapshot()?
                    .history
                    .iter()
                    .any(|entry| entry.id == history_id))
            })?;
            Ok(published.then_some(
                "The availability removal's metadata publication committed after its native artifact was removed.",
            ))
        }
    }
}

fn observe_removal(
    evidence: &RemovalEvidence,
    current: &[engine::insights::deletion::DeletionArtifactPlan],
    inspection: &mut engine::recovery::RecoveryInspection,
) {
    use engine::recovery::RecoveryTargetObservation;
    if matches!(evidence.mutation, RemovalKind::DeleteResource)
        && (current.len()
            != evidence
                .artifacts
                .iter()
                .filter(|artifact| {
                    !artifact.is_unrecorded()
                        || current
                            .iter()
                            .any(|item| item.artifact_id == artifact.artifact_id)
                })
                .count()
            || current.iter().any(|item| {
                !evidence
                    .artifacts
                    .iter()
                    .any(|artifact| artifact.artifact_id == item.artifact_id)
            }))
    {
        inspection.explanation = "The native artifact set changed after review. Inspect the current Resource availability before resolving this removal.".into();
        return;
    }
    let mut missing = 0;
    let mut unchanged = 0;
    let mut receipt_count = 0;
    for artifact in &evidence.artifacts {
        let Some(observed) = current
            .iter()
            .find(|item| item.artifact_id == artifact.artifact_id)
        else {
            // Only its own files say that such a copy exists, so without them it is gone.
            if artifact.is_unrecorded() {
                missing += 1;
                continue;
            }
            inspection.explanation = "A reviewed artifact can no longer be located from its Library relationships. Review its native state manually.".into();
            return;
        };
        receipt_count += observed.installation_ids.len();
        if observed.installation_ids != artifact.installation_ids
            || observed.source_ids != artifact.source_ids
            || observed.source_aliases != artifact.source_aliases
            || (observed.state != engine::insights::deletion::DeletionArtifactState::Missing
                && observed.expected_fingerprint != artifact.expected_fingerprint)
        {
            inspection.explanation = "The artifact relationships or fingerprint changed after removal was prepared. Review the current native state.".into();
            return;
        }
        // Alias-bearing removals need separate transaction evidence, including dangling links.
        if artifact.source_aliases.iter().any(|alias| *alias) {
            inspection.explanation = "This removal includes shared source aliases. Review both the physical artifact and every alias, including dangling links.".into();
            return;
        }
        let state = RemovalState::from(observed.state);
        // A confirmed changed copy still holding the recorded bytes (its fingerprint matched
        // above) was not touched yet; one that is gone went to the Trash.
        let untouched_change =
            artifact.state == RemovalState::ConfirmedChanged && state == RemovalState::Modified;
        if !untouched_change && matches!(state, RemovalState::Modified | RemovalState::Blocked) {
            inspection.target = if state == RemovalState::Modified {
                RecoveryTargetObservation::Modified
            } else {
                RecoveryTargetObservation::Blocked
            };
            inspection.explanation = "A native artifact changed or could not be inspected safely. Leave it untouched and review the removal.".into();
            return;
        }
        missing += usize::from(state == RemovalState::Missing);
        unchanged += usize::from(untouched_change || state == artifact.state);
    }
    inspection.receipt = if receipt_count == 0 {
        engine::recovery::RecoveryReceiptObservation::NotApplicable
    } else {
        engine::recovery::RecoveryReceiptObservation::Present
    };
    inspection.target = if evidence.artifacts.is_empty() {
        RecoveryTargetObservation::NotApplicable
    } else if missing == evidence.artifacts.len() {
        RecoveryTargetObservation::Missing
    } else if missing == 0 {
        RecoveryTargetObservation::InSync
    } else {
        RecoveryTargetObservation::Modified
    };
    inspection.explanation = format!(
        "Removal evidence: {missing} of {} native artifacts are absent; Resource metadata remains. No further native changes were made.",
        evidence.artifacts.len()
    );
    if unchanged == evidence.artifacts.len() {
        inspection.recommendation = recommend(Observed::Untouched);
        inspection.explanation = "The reviewed native artifacts and Resource revision are unchanged. The removal can be marked failed.".into();
    }
}
