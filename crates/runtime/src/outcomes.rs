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
    Updated(Arc<LibraryStatusReadModel>),
    ActivityUpdated(Arc<LibraryStatusReadModel>),
    ActivityUnavailable,
    Error(RequestError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[allow(
    clippy::large_enum_variant,
    reason = "a page is the usual update; boxing it would allocate for every page"
)]
pub enum LibraryPageUpdate {
    Updated(ResourcePage),
    Error { error: RequestError },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryResourceUpdate {
    Updated(Box<ResourceDetail>),
    Error {
        resource_id: ResourceId,
        error: RequestError,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryMutationFailureKind {
    Rejected,
    /// Durable evidence says that an external effect may have been applied incompletely.
    RecoveryRequired,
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
    name_taken: Option<Box<ResourceNameTaken>>,
    for_person: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DeliveryOutcome {
    pub delivered: Vec<HarnessId>,
    pub failed: Vec<HarnessId>,
    pub collisions: Vec<HarnessId>,
}

#[derive(Debug)]
pub struct MutationAnswer {
    pub result: engine::commands::CommandResult,
    pub delivery: Option<CreatedResourceDelivery>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentChange {
    pub resource_id: ResourceId,
    /// The Resource's name after the change, for "Claude changed <name>". Untrusted text.
    pub name: String,
    pub agent: String,
    pub previous_revision_id: Option<domain::identifiers::RevisionId>,
    pub revision_id: domain::identifiers::RevisionId,
    pub waiting_request_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CreatedResourceDelivery {
    Unverified,
    NoCompatibleHarness,
    ProvidedByPlugin,
    AwaitingPluginCheck,
    /// Every harness it could go to is held until the person chooses its folder.
    FolderChanged,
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibraryMutationUpdate {
    Completed {
        read_model: Arc<LibraryStatusReadModel>,
        outcome: MutationOutcome,
        /// Create-time Harness delivery evidence; `None` when delivery did not run inline.
        /// Boxed: the evidence is rare and would otherwise widen every mutation update.
        delivery: Option<Box<CreatedResourceDelivery>>,
    },
    Error(LibraryMutationError),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LibrarySourceUpdate {
    Updated(Arc<SourceRefreshResult>),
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

    #[must_use]
    pub fn refused_for_person(message: impl Into<String>) -> Self {
        Self {
            for_person: true,
            ..Self::rejected(message)
        }
    }

    #[must_use]
    pub fn sentence_for_person(&self) -> Option<&str> {
        self.for_person.then_some(self.message.as_str())
    }

    #[must_use]
    pub fn taken_name(&self) -> Option<&ResourceNameTaken> {
        self.name_taken.as_deref()
    }

    /// Whether this error refused an install because the source is already in the Library.
    #[must_use]
    pub const fn already_added(&self) -> Option<&SourceAlreadyAdded> {
        self.already_added.as_ref()
    }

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
