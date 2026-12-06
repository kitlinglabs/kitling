//! Typed failures of Library registration, request admission, and query paths.
//!
//! These carry technical detail for logs; presentation decides the customer copy.

use engine::errors::{
    ClassifyFailure, CoordinatorError, CoordinatorStateError, FailureClass, RequestError,
};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestQueue {
    Resource,
    Prompt,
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
    #[error("the Kitling supervisor is shutting down")]
    ShuttingDown,
    #[error("library could not be opened: {0}")]
    LibraryUnavailable(String),
    #[error("library is not registered")]
    LibraryNotRegistered,
    #[error("library registration disappeared unexpectedly")]
    RegistrationLost,
    #[error("library is owned by another Kitling runtime: {0}")]
    LibraryInUse(String),
    /// A newer Kitling has used the Library, and this build cannot read its database.
    #[error("library was created by a newer version of Kitling: {0}")]
    NewerLibrary(String),
    #[error("the library at {} is in a folder a sync service mirrors", .0.display())]
    SyncedFolder(PathBuf),
    /// This folder holds a copy of a Library already open from another folder. A copy keeps its
    /// Library's identity, so it cannot be registered beside the original.
    #[error("the library at {} is a copy of the library open at {}", .copy.display(), .original.display())]
    CopiedLibrary { copy: PathBuf, original: PathBuf },
    #[error("library watcher unavailable: {0}")]
    WatchUnavailable(String),
    #[error("library coordinator unavailable: {0}")]
    CoordinatorUnavailable(String),
    #[error("the {} request queue is full", .0.label())]
    QueueFull(RequestQueue),
    #[error("query returned a value for a different key")]
    MismatchedQuery,
    #[error("content store failed: {detail}")]
    Content { detail: String },
    #[error("content request rejected: {detail}")]
    ContentRejected { class: FailureClass, detail: String },
    #[error(transparent)]
    Request(#[from] RequestError),
}

impl SupervisorError {
    pub fn content(error: &(impl std::fmt::Display + ClassifyFailure)) -> Self {
        let detail = error.to_string();
        match error.failure_class() {
            FailureClass::Storage | FailureClass::Unexpected => Self::Content { detail },
            class => Self::ContentRejected { class, detail },
        }
    }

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
    #[must_use]
    pub fn from_coordinator<E: ClassifyFailure + std::error::Error>(
        error: &CoordinatorError<E>,
    ) -> Self {
        Self {
            class: FailureClass::from_coordinator(error),
            detail: error.message(),
        }
    }

    #[must_use]
    pub fn unexpected(what: &str) -> Self {
        Self {
            class: FailureClass::Unexpected,
            detail: format!("the Library answered {what} with another result"),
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
