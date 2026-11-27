//! Read-only recovery evidence and explicit recovery decisions.

/// Read-only observation of the native artifact involved in a recoverable operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryTargetObservation {
    /// The operation did not identify a native artifact.
    NotApplicable,
    /// The observed artifact matches the reviewed receipt or install plan.
    InSync,
    /// The artifact is absent.
    Missing,
    /// The artifact exists but differs from the reviewed state.
    Modified,
    /// The artifact could not be inspected safely.
    Blocked,
}

/// Read-only observation of the durable receipt associated with a recoverable operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryReceiptObservation {
    /// The operation did not identify a receipt.
    NotApplicable,
    /// A matching receipt is present in authoritative metadata.
    Present,
    /// No matching receipt is present in authoritative metadata.
    Missing,
}

/// Read-only guidance for an interrupted native filesystem transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryJournalPlan {
    /// The operation has no native journal or the journal is not applicable.
    NotApplicable,
    /// No transaction sidecar was found beside the reviewed target.
    None,
    /// The staged transaction can be discarded while preserving the current target.
    CleanupStaged,
    /// The prior target can be restored after verifying its expected fingerprint.
    RestorePrevious,
    /// The committed target is exact and only transaction cleanup remains.
    FinalizeCommitted,
    /// The journal or target state is ambiguous and must remain untouched for review.
    Review,
}

/// Safe next-step guidance derived from a recovery inspection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryRecommendation {
    /// The user may explicitly mark the operation complete after reviewing this evidence.
    Complete,
    /// The user may explicitly mark the operation failed because no external effect is present.
    Failed,
    /// The evidence is ambiguous and requires a manual review workflow.
    Review,
}

/// Bounded, read-only evidence for one durable operation awaiting recovery review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryInspection {
    /// Durable operation identity.
    pub operation_id: String,
    /// Durable operation kind.
    pub kind: String,
    /// Durable ledger state at inspection time.
    pub ledger_state: String,
    /// Observed native target state.
    pub target: RecoveryTargetObservation,
    /// Observed authoritative receipt state.
    pub receipt: RecoveryReceiptObservation,
    /// Read-only journal-specific restore or cleanup guidance.
    pub journal: RecoveryJournalPlan,
    /// Conservative explicit-resolution guidance.
    pub recommendation: RecoveryRecommendation,
    /// Bounded explanation suitable for a recovery view.
    pub explanation: String,
}

/// The terminal decision available for an operation awaiting explicit recovery review.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryResolution {
    /// The caller verified that the external and persisted effects completed.
    Complete,
    /// The caller verified that the operation did not complete safely.
    Failed,
    /// The caller verified that the operation should be treated as cancelled.
    Cancelled,
    /// Revalidates and restores the prior native target from a safe journal plan.
    RestorePrevious,
    /// Revalidates and discards a staged transaction that never replaced the prior target.
    CleanupStaged,
    /// Revalidates and finalizes a committed native target, then records its receipt.
    FinalizeCommitted,
}

/// The bounded recovery metadata needed by the desktop and menu-bar surfaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryOperationSummary {
    /// Stable operation identity used by the resolution mutation.
    pub operation_id: String,
    /// User-facing operation kind, such as `install` or `delete-resource`.
    pub kind: String,
    /// Last durable error or recovery explanation.
    pub error: Option<String>,
    /// Last durable transition timestamp in RFC 3339 form.
    pub updated_at: String,
}
