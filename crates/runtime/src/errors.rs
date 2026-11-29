//! Typed failures of Library registration, request admission, and query paths.
//!
//! These carry technical detail for logs; presentation decides the customer copy.

use engine::errors::{
    ClassifyFailure, CoordinatorError, CoordinatorStateError, FailureClass, RequestError,
};
use std::path::PathBuf;

/// Which bounded per-library queue refused new work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestQueue {
    /// Resource page reads.
    Resource,
    /// Prompt reads and mutations.
    Prompt,
    /// Context reads and mutations.
    Context,
}

impl RequestQueue {
    const fn label(self) -> &'static str {
        match self {
            Self::Resource => "resource",
            Self::Prompt => "prompt",
            Self::Context => "context",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SupervisorError {
    /// The supervisor is draining for quit and admits no new registrations.
    #[error("the Kitling supervisor is shutting down")]
    ShuttingDown,
    /// The Library directory could not be opened to resolve its identity.
    #[error("library could not be opened: {0}")]
    LibraryUnavailable(String),
    /// The Library has no process-owned registration.
    #[error("library is not registered")]
    LibraryNotRegistered,
    /// A registration or subscriber vanished while it was being attached.
    #[error("library registration disappeared unexpectedly")]
    RegistrationLost,
    /// Another runtime (this or another process) already owns the Library.
    #[error("library is owned by another Kitling runtime: {0}")]
    LibraryInUse(String),
    /// A newer Kitling has used the Library, and this build cannot read its database.
    #[error("library was created by a newer version of Kitling: {0}")]
    NewerLibrary(String),
    /// The Library folder is inside a folder a file-sync service mirrors, which can damage it.
    #[error("the library at {} is in a folder a sync service mirrors", .0.display())]
    SyncedFolder(PathBuf),
    /// This folder holds a copy of a Library already open from another folder. A copy keeps its
    /// Library's identity, so it cannot be registered beside the original.
    #[error("the library at {} is a copy of the library open at {}", .copy.display(), .original.display())]
    CopiedLibrary { copy: PathBuf, original: PathBuf },
    /// The Library or source watcher could not start.
    #[error("library watcher unavailable: {0}")]
    WatchUnavailable(String),
    /// The Library coordinator could not be configured.
    #[error("library coordinator unavailable: {0}")]
    CoordinatorUnavailable(String),
    /// A bounded per-library queue refused the work.
    #[error("the {} request queue is full", .0.label())]
    QueueFull(RequestQueue),
    /// A query answered with a value for a different key than the one requested.
    #[error("query returned a value for a different key")]
    MismatchedQuery,
    /// Prompt or Context storage failed while serving a request.
    #[error("content store failed: {detail}")]
    Content { detail: String },
    /// The Prompt or Context store refused the request as invalid, missing, or conflicting.
    #[error("content request rejected: {detail}")]
    ContentRejected { class: FailureClass, detail: String },
    /// Queued Library work did not produce its value.
    #[error(transparent)]
    Request(#[from] RequestError),
}

impl SupervisorError {
    /// Wraps a Prompt or Context store failure, keeping its technical detail for logs.
    pub fn content(error: &(impl std::fmt::Display + ClassifyFailure)) -> Self {
        let detail = error.to_string();
        match error.failure_class() {
            FailureClass::Storage | FailureClass::Unexpected => Self::Content { detail },
            class => Self::ContentRejected { class, detail },
        }
    }

    /// The stable failure class of this error.
    #[must_use]
    pub fn failure_class(&self) -> FailureClass {
        match self {
            Self::ShuttingDown | Self::QueueFull(_) => FailureClass::Busy,
            Self::LibraryNotRegistered => FailureClass::NotFound,
            Self::MismatchedQuery | Self::RegistrationLost => FailureClass::Unexpected,
            Self::ContentRejected { class, .. } => class.clone(),
            Self::Request(error) => FailureClass::from_request(error),
            Self::LibraryUnavailable(_)
            | Self::LibraryInUse(_)
            | Self::NewerLibrary(_)
            | Self::SyncedFolder(_)
            | Self::CopiedLibrary { .. }
            | Self::WatchUnavailable(_)
            | Self::CoordinatorUnavailable(_)
            | Self::Content { .. } => FailureClass::Storage,
        }
    }
}

/// A Library command failure that keeps the backend's failure class, so hosts can report a
/// precondition conflict or a missing entity precisely.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("{detail}")]
pub struct CommandFailure {
    pub class: FailureClass,
    pub detail: String,
}

impl CommandFailure {
    /// Classifies a coordinator failure through the backend's own classification.
    #[must_use]
    pub fn from_coordinator<E: ClassifyFailure + std::error::Error>(
        error: &CoordinatorError<E>,
    ) -> Self {
        Self {
            class: FailureClass::from_coordinator(error),
            detail: error.message(),
        }
    }
}

impl From<RequestError> for CommandFailure {
    fn from(error: RequestError) -> Self {
        Self {
            class: FailureClass::from_request(&error),
            detail: error.to_string(),
        }
    }
}

impl From<CoordinatorStateError> for CommandFailure {
    fn from(error: CoordinatorStateError) -> Self {
        RequestError::from(error).into()
    }
}
