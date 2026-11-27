//! Typed coordinator, admission, and one-shot request errors.
//!
//! Every variant carries technical detail for logs. Callers decide what to show a person from the
//! variant alone; no error in this module is written as user copy.

use std::error::Error;

use domain::revision::RestoreRevisionError;

use crate::commands::CommandResult;
use crate::ids::{Generation, OperationId};
use crate::target_application::TargetApplicationError;

/// Why a command could not be admitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AdmissionError {
    /// The coordinator was closed for shutdown.
    #[error("library is closed")]
    Closed,
    /// The library is already using its bounded job budget.
    #[error("library job admission is full at {limit} jobs")]
    AtCapacity { limit: usize },
    /// The caller submitted work based on an old read model.
    #[error(
        "command generation {} is stale; current generation is {}",
        expected.get(),
        actual.get()
    )]
    StaleGeneration {
        expected: Generation,
        actual: Generation,
    },
}

/// Errors caused by a poisoned coordinator lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum CoordinatorStateError {
    /// A coordinator lock was poisoned by a panic in another thread.
    #[error("library coordinator state is unavailable")]
    Poisoned,
}

/// Errors returned while executing a command.
#[derive(Debug, thiserror::Error)]
pub enum CoordinatorError<E> {
    /// The command could not enter the bounded coordinator.
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    /// A coordinator lock was poisoned.
    #[error("library coordinator state is unavailable")]
    Poisoned,
    /// An earlier command panicked inside this lane's backend, which is no longer used.
    #[error(
        "operation {} found its library backend unusable after an earlier panic",
        operation_id.get()
    )]
    BackendPoisoned { operation_id: OperationId },
    /// An admitted operation was unexpectedly missing from the operation ledger.
    #[error("operation {} disappeared from the ledger", operation_id.get())]
    OperationStateLost { operation_id: OperationId },
    /// The command's own input is out of bounds, before the backend ran it.
    #[error("operation {} was refused: {reason}", operation_id.get())]
    InvalidCommand {
        operation_id: OperationId,
        reason: String,
    },
    /// A backend returned a result variant that does not match the submitted command.
    #[error("operation {} returned an unexpected backend result", operation_id.get())]
    UnexpectedBackendResult { operation_id: OperationId },
    /// The backend failed after the operation was admitted.
    #[error("operation {} failed in the library backend: {source}", operation_id.get())]
    Backend {
        operation_id: OperationId,
        #[source]
        source: E,
    },
}

/// Why a queued, one-shot library request did not produce its value.
///
/// This is the error carried by every [`crate::responder::Response`] the engine hands out. It is
/// `Clone` so it can cross channels and be retained by caches.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RequestError {
    /// A newer request for the same key replaced this one before it ran.
    #[error("request superseded by a newer request")]
    Superseded,
    /// The work was cancelled, or its responder was dropped without answering.
    #[error("request cancelled before it completed")]
    Cancelled,
    /// The library changed after the caller observed it; the caller should refresh and retry.
    #[error("request is stale: {reason}")]
    Stale { reason: String },
    /// The caller supplied an identity or input the library cannot act on.
    #[error("invalid request: {reason}")]
    Invalid { reason: String },
    /// The bounded per-library runtime cannot accept more work right now.
    #[error("library is busy: {reason}")]
    Busy { reason: String },
    /// Persistence or a Harness Adapter failed while serving the request.
    #[error("library storage failed: {detail}")]
    Storage { detail: String },
    /// The engine or an Adapter violated its typed contract.
    #[error("library request failed unexpectedly: {detail}")]
    Unexpected { detail: String },
    /// The lane's Adapter panicked again after it was reopened, so this Library takes no more
    /// work on it until it reopens.
    #[error("library backend is unusable after repeated internal errors")]
    Unusable,
}

impl RequestError {
    /// Classifies a coordinator failure.
    ///
    /// Backend errors are walked through their `source()` chain so typed Target failures keep
    /// their stale/invalid meaning even when wrapped by a storage Adapter error.
    #[must_use]
    pub fn from_coordinator<E>(error: &CoordinatorError<E>) -> Self
    where
        E: Error + 'static,
    {
        match error {
            CoordinatorError::Admission(AdmissionError::StaleGeneration { .. }) => Self::Stale {
                reason: error.to_string(),
            },
            CoordinatorError::Admission(AdmissionError::AtCapacity { .. }) => Self::Busy {
                reason: error.to_string(),
            },
            CoordinatorError::Admission(AdmissionError::Closed) => Self::Cancelled,
            CoordinatorError::BackendPoisoned { .. } => Self::Unusable,
            CoordinatorError::InvalidCommand { reason, .. } => Self::Invalid {
                reason: reason.clone(),
            },
            CoordinatorError::Poisoned
            | CoordinatorError::OperationStateLost { .. }
            | CoordinatorError::UnexpectedBackendResult { .. } => Self::Unexpected {
                detail: error.to_string(),
            },
            CoordinatorError::Backend { source, .. } => Self::from_backend(source),
        }
    }

    /// Classifies an Adapter error by the first typed engine or restore error in its source
    /// chain.
    #[must_use]
    pub fn from_backend(error: &(dyn Error + 'static)) -> Self {
        let mut cursor: Option<&(dyn Error + 'static)> = Some(error);
        while let Some(current) = cursor {
            if let Some(restore) = current.downcast_ref::<RestoreRevisionError>() {
                return match restore {
                    RestoreRevisionError::StaleHead { .. } => Self::Stale {
                        reason: restore.to_string(),
                    },
                    _ => Self::Invalid {
                        reason: restore.to_string(),
                    },
                };
            }
            if let Some(target) = current.downcast_ref::<TargetApplicationError>() {
                match target {
                    TargetApplicationError::Stale { reason } => {
                        return Self::Stale {
                            reason: reason.clone(),
                        };
                    }
                    TargetApplicationError::Invalid { reason } => {
                        return Self::Invalid {
                            reason: reason.clone(),
                        };
                    }
                    _ => {}
                }
            }
            if let Some(conflict) = current.downcast_ref::<domain::errors::ConflictError>()
                && conflict.kind == domain::errors::ConflictKind::StaleResource
            {
                return Self::Stale {
                    reason: conflict.message.clone(),
                };
            }
            cursor = current.source();
        }
        Self::Storage {
            detail: error.to_string(),
        }
    }
}

impl From<CoordinatorStateError> for RequestError {
    fn from(error: CoordinatorStateError) -> Self {
        Self::Unexpected {
            detail: error.to_string(),
        }
    }
}

/// The stable meaning of a failure, independent of the Adapter type that produced it.
///
/// Transports (the CLI protocol, future MCP tools) map these classes to their own codes; they
/// never parse error text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FailureClass {
    /// The caller supplied an identity or input the library cannot act on.
    Invalid,
    /// A referenced identity does not exist.
    NotFound,
    /// An optimistic precondition or generation no longer matches durable state.
    Conflict,
    /// A conflict because the Resource changed since the caller reviewed it (its head or
    /// authored state moved past the caller's precondition).
    StaleResource,
    /// Another Resource of the same kind already has the name: a conflict that names the
    /// Resource holding it, so a caller can use that one instead.
    NameTaken(Box<domain::resource::ResourceNameTaken>),
    /// The library or its bounded runtime cannot accept the work right now.
    Busy,
    /// A committed effect needs explicit recovery review before further writes.
    RecoveryRequired {
        /// Durable ledger identity of the operation awaiting review, when known.
        operation_id: Option<String>,
    },
    /// Persistence or a Harness Adapter failed.
    Storage,
    /// The engine or an Adapter violated its typed contract.
    Unexpected,
}

/// Implemented by Adapter errors so transports can classify failures without downcasting.
pub trait ClassifyFailure {
    /// Returns the stable class of this failure.
    fn failure_class(&self) -> FailureClass;

    /// The sentence to show a person when this failure is a refusal written for them, such as a
    /// Project that keeps its own instruction file. `None` keeps the full error chain, which
    /// storage and unexpected failures need for debugging.
    fn refusal(&self) -> Option<String> {
        None
    }
}

impl<E: ClassifyFailure + std::fmt::Display> CoordinatorError<E> {
    /// The message transports report: a backend refusal's own sentence, otherwise the full
    /// error chain.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Backend { source, .. } => source.refusal().unwrap_or_else(|| self.to_string()),
            Self::InvalidCommand { reason, .. } => reason.clone(),
            _ => self.to_string(),
        }
    }
}

impl FailureClass {
    /// Classifies a coordinator failure, deferring backend failures to the Adapter.
    #[must_use]
    pub fn from_coordinator<E: ClassifyFailure>(error: &CoordinatorError<E>) -> Self {
        match error {
            CoordinatorError::Admission(AdmissionError::StaleGeneration { .. }) => Self::Conflict,
            CoordinatorError::Admission(
                AdmissionError::AtCapacity { .. } | AdmissionError::Closed,
            ) => Self::Busy,
            CoordinatorError::InvalidCommand { .. } => Self::Invalid,
            CoordinatorError::Poisoned
            | CoordinatorError::BackendPoisoned { .. }
            | CoordinatorError::OperationStateLost { .. }
            | CoordinatorError::UnexpectedBackendResult { .. } => Self::Unexpected,
            CoordinatorError::Backend { source, .. } => source.failure_class(),
        }
    }

    /// Classifies a one-shot request failure.
    #[must_use]
    pub const fn from_request(error: &RequestError) -> Self {
        match error {
            RequestError::Superseded | RequestError::Stale { .. } => Self::Conflict,
            RequestError::Cancelled | RequestError::Busy { .. } => Self::Busy,
            RequestError::Invalid { .. } => Self::Invalid,
            RequestError::Storage { .. } => Self::Storage,
            RequestError::Unexpected { .. } | RequestError::Unusable => Self::Unexpected,
        }
    }
}

/// Extracts the value of one executed command, mapping every other outcome to a [`RequestError`].
///
/// `Stale` results become [`RequestError::Stale`], `Cancelled` results become
/// [`RequestError::Cancelled`], and a result from the wrong family (`extract` returns `None`)
/// becomes [`RequestError::Unexpected`].
///
/// # Errors
///
/// Returns the classified failure when the command did not produce the expected value.
pub fn command_value<T, E>(
    result: Result<CommandResult, CoordinatorError<E>>,
    extract: impl FnOnce(CommandResult) -> Option<T>,
) -> Result<T, RequestError>
where
    E: Error + 'static,
{
    match result {
        Ok(CommandResult::Stale) => Err(RequestError::Stale {
            reason: "the library changed while the request ran".to_owned(),
        }),
        Ok(CommandResult::Cancelled) => Err(RequestError::Cancelled),
        Ok(result) => extract(result).ok_or_else(|| RequestError::Unexpected {
            detail: "command returned a result from another family".to_owned(),
        }),
        Err(error) => Err(RequestError::from_coordinator(&error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("adapter failed")]
    struct AdapterError(#[source] TargetApplicationError);

    #[test]
    fn stale_target_failures_survive_adapter_wrapping() {
        let error: CoordinatorError<AdapterError> = CoordinatorError::Backend {
            operation_id: OperationId(1),
            source: AdapterError(TargetApplicationError::Stale {
                reason: "Target root changed".to_owned(),
            }),
        };
        assert_eq!(
            RequestError::from_coordinator(&error),
            RequestError::Stale {
                reason: "Target root changed".to_owned()
            }
        );
    }

    #[test]
    fn invalid_target_input_is_not_reported_as_stale() {
        let error: CoordinatorError<AdapterError> = CoordinatorError::Backend {
            operation_id: OperationId(1),
            source: AdapterError(TargetApplicationError::Invalid {
                reason: "Target identity must not be empty".to_owned(),
            }),
        };
        let classified = RequestError::from_coordinator(&error);
        assert!(matches!(classified, RequestError::Invalid { .. }));
    }

    impl ClassifyFailure for AdapterError {
        fn failure_class(&self) -> FailureClass {
            FailureClass::NotFound
        }
    }

    #[test]
    fn failure_classes_defer_backend_meaning_to_the_adapter() {
        let backend: CoordinatorError<AdapterError> = CoordinatorError::Backend {
            operation_id: OperationId(1),
            source: AdapterError(TargetApplicationError::Invalid {
                reason: "missing".to_owned(),
            }),
        };
        assert_eq!(
            FailureClass::from_coordinator(&backend),
            FailureClass::NotFound
        );
        let stale: CoordinatorError<AdapterError> =
            CoordinatorError::Admission(AdmissionError::StaleGeneration {
                expected: Generation(1),
                actual: Generation(2),
            });
        assert_eq!(
            FailureClass::from_coordinator(&stale),
            FailureClass::Conflict
        );
        assert_eq!(
            FailureClass::from_request(&RequestError::Busy {
                reason: "full".to_owned()
            }),
            FailureClass::Busy
        );
    }

    #[test]
    fn admission_failures_are_classified_without_strings() {
        let stale: CoordinatorError<AdapterError> =
            CoordinatorError::Admission(AdmissionError::StaleGeneration {
                expected: Generation(1),
                actual: Generation(2),
            });
        assert!(matches!(
            RequestError::from_coordinator(&stale),
            RequestError::Stale { .. }
        ));
        let busy: CoordinatorError<AdapterError> =
            CoordinatorError::Admission(AdmissionError::AtCapacity { limit: 1 });
        assert!(matches!(
            RequestError::from_coordinator(&busy),
            RequestError::Busy { .. }
        ));
    }

    #[derive(Debug, thiserror::Error)]
    #[error("{0}")]
    struct RefusingAdapter(&'static str, FailureClass);

    impl ClassifyFailure for RefusingAdapter {
        fn failure_class(&self) -> FailureClass {
            self.1.clone()
        }

        fn refusal(&self) -> Option<String> {
            (self.1 == FailureClass::Conflict).then(|| self.0.to_owned())
        }
    }

    #[test]
    fn a_backend_refusal_reports_only_its_own_sentence() {
        let error = CoordinatorError::Backend {
            operation_id: OperationId(4),
            source: RefusingAdapter(
                "This project already has its own CLAUDE.md",
                FailureClass::Conflict,
            ),
        };
        assert_eq!(
            error.message(),
            "This project already has its own CLAUDE.md"
        );
    }

    #[test]
    fn a_storage_failure_keeps_its_full_chain() {
        let error = CoordinatorError::Backend {
            operation_id: OperationId(4),
            source: RefusingAdapter("SQLite index state is unavailable", FailureClass::Storage),
        };
        assert_eq!(
            error.message(),
            "operation 4 failed in the library backend: SQLite index state is unavailable"
        );
    }
}
