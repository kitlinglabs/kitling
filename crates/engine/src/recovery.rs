//! Read-only recovery evidence and explicit recovery decisions.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryTargetObservation {
    NotApplicable,
    InSync,
    Missing,
    Modified,
    Blocked,
}

/// Read-only observation of the durable receipt associated with a recoverable operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryReceiptObservation {
    NotApplicable,
    Present,
    Missing,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryJournalPlan {
    NotApplicable,
    None,
    CleanupStaged,
    RestorePrevious,
    FinalizeCommitted,
    Review,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryRecommendation {
    Complete,
    /// The user may explicitly mark the operation failed because no external effect is present.
    Failed,
    Review,
}

/// Bounded, read-only evidence for one durable operation awaiting recovery review.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryInspection {
    pub operation_id: String,
    pub kind: String,
    /// The Resource the operation changes, when it names one the Library still holds.
    pub resource_name: Option<String>,
    /// Durable ledger state at inspection time.
    pub ledger_state: String,
    pub target: RecoveryTargetObservation,
    pub receipt: RecoveryReceiptObservation,
    pub journal: RecoveryJournalPlan,
    pub recommendation: RecoveryRecommendation,
    pub explanation: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryResolution {
    Complete,
    Failed,
    Cancelled,
    RestorePrevious,
    /// Revalidates and discards a staged transaction that never replaced the prior target.
    CleanupStaged,
    FinalizeCommitted,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryOperationSummary {
    pub operation_id: String,
    pub kind: String,
    /// Last durable error or recovery explanation.
    pub error: Option<String>,
    /// Last durable transition timestamp in RFC 3339 form.
    pub updated_at: String,
}
