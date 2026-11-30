//! Typed results a Library runtime publishes to its owner: compact status, query results,
//! mutation outcomes, and create-time Harness delivery evidence.

use domain::harness::HarnessId;
use domain::identifiers::ResourceId;
use domain::resource::ResourceNameTaken;
use domain::revision::RestoreRevisionError;
use domain::upstream::SourceAlreadyAdded;
use engine::{
    errors::RequestError,
    mutations::MutationOutcome,
    read_models::{LibraryStatusReadModel, ResourceDetail, ResourcePage, SourceRefreshResult},
};
use std::{fmt, ops::Deref, sync::Arc};

/// Compact state published by the process-owned library coordinator. The read model is shared
/// so owners can fan one update out to subscribers and caches without copying it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryStatusUpdate {
    /// A refresh completed and produced the latest compact library state.
    Updated(Arc<LibraryStatusReadModel>),
    /// A mandatory activity observation completed and produced fresh compact state.
    ActivityUpdated(Arc<LibraryStatusReadModel>),
    /// Activity observation failed without invalidating the Library or its existing data.
    ActivityUnavailable,
    /// A background refresh failed without invalidating the detailed UI snapshot.
    Error(RequestError),
}

/// Lightweight resource-list updates published by the process-owned coordinator.
#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "a page is the usual update; boxing it would allocate for every page"
)]
pub enum LibraryPageUpdate {
    /// A bounded resource page completed.
    Updated(ResourcePage),
    /// A page query failed without invalidating the detailed UI snapshot.
    Error { error: RequestError },
}

/// Verified single-resource detail updates published by the process-owned coordinator.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryResourceUpdate {
    /// One resource and its bounded harness context were hydrated and verified.
    Updated(Box<ResourceDetail>),
    /// The requested detail read failed.
    Error {
        resource_id: ResourceId,
        error: RequestError,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryMutationFailureKind {
    /// The mutation was rejected before any external effect was admitted.
    Rejected,
    /// Durable evidence says that an external effect may have been applied incompletely.
    RecoveryRequired,
    /// The completion boundary could not establish whether the mutation applied.
    OutcomeUnknown,
    /// An optimistic precondition failed: the Resource changed since it was opened. No effect
    /// was applied, but the caller's view is stale and must be refreshed.
    Conflict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryMutationError {
    message: String,
    kind: LibraryMutationFailureKind,
    operation_id: Option<String>,
    /// The typed reason a restore was refused, so hosts can explain it without parsing copy.
    restore: Option<Box<RestoreRevisionError>>,
    /// The typed reason an install was refused because the source is already installed.
    already_added: Option<SourceAlreadyAdded>,
    /// The Resource that already has the name a create or rename asked for.
    name_taken: Option<Box<ResourceNameTaken>>,
    /// Whether `message` is a sentence written for the person (a refused Library file), which
    /// hosts show as it is.
    for_person: bool,
}

/// Harness delivery evidence for one committed Resource.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeliveryOutcome {
    /// Harnesses the Resource was installed into.
    pub delivered: Vec<HarnessId>,
    /// Harnesses whose delivery could not finish.
    pub failed: Vec<HarnessId>,
    /// Harnesses that already have an unmanaged file at the Resource's native name.
    pub collisions: Vec<HarnessId>,
}

/// What a mutation submitted as an engine command answers: the coordinator's result plus the
/// create-time Harness delivery, when a committed create ran it inline.
#[derive(Debug)]
pub struct MutationAnswer {
    pub result: engine::commands::CommandResult,
    pub delivery: Option<CreatedResourceDelivery>,
}

/// An agent's change to a Resource that applied at once, for the app to say so and offer Undo
/// (restore `previous_revision_id`, `LibraryMutation::RestoreRevision`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentChange {
    pub resource_id: ResourceId,
    /// The Resource's name after the change, for "Claude changed <name>". Untrusted text.
    pub name: String,
    /// The agent's name from its `agent:<name>` actor, such as `claude-code`; shown through
    /// `domain::revision::agent_display_name`.
    pub agent: String,
    /// The version before the change; `None` when the agent created the Resource.
    pub previous_revision_id: Option<domain::identifiers::RevisionId>,
    /// The version the change made, the Resource's head when it was reported.
    pub revision_id: domain::identifiers::RevisionId,
    /// The `permissions` request waiting on the Resource, when the change (or an earlier one)
    /// asked for tools the user has not allowed yet.
    pub waiting_request_id: Option<String>,
}

/// Create-time Harness delivery result for a committed Resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CreatedResourceDelivery {
    /// The committed Resource could not be read back, so delivery was not attempted.
    Unverified,
    /// Harnesses are active, but none supports this Resource.
    NoCompatibleHarness,
    /// Every active Harness that supports this Resource already loads it from an enabled
    /// plugin (sources plan, Phase 8), so Kitling added no copy.
    ProvidedByPlugin,
    /// Every active Target either waits for Kitling's first check of harness plugins or is
    /// provided by one: the Resource is delivered once that check completes.
    AwaitingPluginCheck,
    /// Delivery ran for every eligible Harness.
    Attempted(DeliveryOutcome),
}

impl CreatedResourceDelivery {
    /// Whether delivery settled every Harness inline, so the commit needs no follow-up
    /// reconciliation. An unverified Resource, or one waiting for the plugin check, is left to
    /// the reconciliation the commit queues.
    #[must_use]
    pub const fn settled_inline(&self) -> bool {
        !matches!(self, Self::Unverified | Self::AwaitingPluginCheck)
    }
}

/// Results returned by the process-owned serialized mutation lane.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryMutationUpdate {
    /// A typed mutation committed and published a compact read model. Shared: the supervisor
    /// publishes the same model to every subscriber without copying it.
    Completed {
        read_model: Arc<LibraryStatusReadModel>,
        outcome: MutationOutcome,
        /// Create-time Harness delivery evidence; `None` when delivery did not run inline.
        /// Boxed: the evidence is rare and would otherwise widen every mutation update.
        delivery: Option<Box<CreatedResourceDelivery>>,
    },
    /// The mutation did not reach a proven successful completion.
    Error(LibraryMutationError),
}

/// Read-only native-source reconciliation published by the process-owned controller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibrarySourceUpdate {
    /// Supported source roots were reconciled against authoritative library state.
    /// Shared: the supervisor keeps the latest result and hands it to every subscriber.
    Updated(Arc<SourceRefreshResult>),
    /// Source observation failed without invalidating the last good result.
    Error(RequestError),
}

impl LibraryMutationError {
    pub fn rejected(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: LibraryMutationFailureKind::Rejected,
            operation_id: None,
            restore: None,
            already_added: None,
            name_taken: None,
            for_person: false,
        }
    }

    pub fn recovery_required(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: LibraryMutationFailureKind::RecoveryRequired,
            operation_id: None,
            restore: None,
            already_added: None,
            name_taken: None,
            for_person: false,
        }
    }

    pub fn recovery_required_with_operation(
        operation_id: String,
        message: impl Into<String>,
    ) -> Self {
        let mut error = Self::recovery_required(message);
        error.operation_id = Some(operation_id);
        error
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: LibraryMutationFailureKind::Conflict,
            operation_id: None,
            restore: None,
            already_added: None,
            name_taken: None,
            for_person: false,
        }
    }

    pub fn outcome_unknown(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: LibraryMutationFailureKind::OutcomeUnknown,
            operation_id: None,
            restore: None,
            already_added: None,
            name_taken: None,
            for_person: false,
        }
    }

    /// A restore the Library refused. A moved head is a conflict; every other reason is a
    /// rejection that applied no effect.
    #[must_use]
    pub fn restore_rejected(error: RestoreRevisionError) -> Self {
        let kind = if matches!(error, RestoreRevisionError::StaleHead { .. }) {
            LibraryMutationFailureKind::Conflict
        } else {
            LibraryMutationFailureKind::Rejected
        };
        Self {
            message: error.to_string(),
            kind,
            operation_id: None,
            restore: Some(Box::new(error)),
            already_added: None,
            name_taken: None,
            for_person: false,
        }
    }

    /// An install the Library refused because it already has that source. Nothing changed.
    #[must_use]
    pub fn source_already_added(error: SourceAlreadyAdded) -> Self {
        Self {
            message: error.to_string(),
            kind: LibraryMutationFailureKind::Rejected,
            operation_id: None,
            restore: None,
            already_added: Some(error),
            name_taken: None,
            for_person: false,
        }
    }

    /// A create or rename the Library refused because another Resource of the same kind has the
    /// name. Nothing changed.
    #[must_use]
    pub fn name_taken(taken: ResourceNameTaken) -> Self {
        Self {
            message: taken.to_string(),
            kind: LibraryMutationFailureKind::Rejected,
            operation_id: None,
            restore: None,
            already_added: None,
            name_taken: Some(Box::new(taken)),
            for_person: false,
        }
    }

    /// A refusal the Library explained in a sentence for the person, such as a Library file
    /// from a newer Kitling. Nothing was written.
    #[must_use]
    pub fn refused_for_person(message: impl Into<String>) -> Self {
        Self {
            for_person: true,
            ..Self::rejected(message)
        }
    }

    /// The sentence to show the person as it is, when the Library wrote one for this refusal.
    #[must_use]
    pub fn sentence_for_person(&self) -> Option<&str> {
        self.for_person.then_some(self.message.as_str())
    }

    /// The Resource that already has the name, when this error refused a create or rename for
    /// it.
    #[must_use]
    pub fn taken_name(&self) -> Option<&ResourceNameTaken> {
        self.name_taken.as_deref()
    }

    /// Whether this error refused an install because the source is already in the Library.
    #[must_use]
    pub const fn already_added(&self) -> Option<&SourceAlreadyAdded> {
        self.already_added.as_ref()
    }

    /// The typed reason a restore was refused, when this error is a restore rejection.
    #[must_use]
    pub fn restore_error(&self) -> Option<&RestoreRevisionError> {
        self.restore.as_deref()
    }

    #[must_use]
    pub const fn kind(&self) -> LibraryMutationFailureKind {
        self.kind
    }

    #[must_use]
    pub fn operation_id(&self) -> Option<&str> {
        self.operation_id.as_deref()
    }
}

impl Deref for LibraryMutationError {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.message
    }
}

impl fmt::Display for LibraryMutationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_mutation_errors_retain_the_durable_operation_identity() {
        let error = LibraryMutationError::recovery_required_with_operation(
            "operation-42".to_owned(),
            "receipt publication failed",
        );
        assert_eq!(error.kind(), LibraryMutationFailureKind::RecoveryRequired);
        assert_eq!(error.operation_id(), Some("operation-42"));
    }
}
