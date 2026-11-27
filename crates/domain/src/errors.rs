//! Serializable, typed domain errors.

use serde::{Deserialize, Serialize};
use thiserror::Error;

macro_rules! error_tag {
    ($name:ident, $wire:literal) => {
        #[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
        enum $name {
            #[default]
            #[serde(rename = $wire)]
            Value,
        }
    };
}

error_tag!(ValidationErrorTag, "ValidationError");
error_tag!(NotFoundErrorTag, "NotFoundError");
error_tag!(ConflictErrorTag, "ConflictError");

#[derive(Clone, Debug, Deserialize, Eq, Error, PartialEq, Serialize)]
#[error("{message}")]
pub struct ValidationError {
    #[serde(rename = "_tag")]
    tag: ValidationErrorTag,
    pub message: String,
    pub field: String,
}

impl ValidationError {
    #[must_use]
    pub fn new(message: impl Into<String>, field: impl Into<String>) -> Self {
        Self {
            tag: ValidationErrorTag::Value,
            message: message.into(),
            field: field.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Error, PartialEq, Serialize)]
#[error("{message}")]
pub struct NotFoundError {
    #[serde(rename = "_tag")]
    tag: NotFoundErrorTag,
    pub message: String,
    pub entity: String,
    pub id: String,
}

impl NotFoundError {
    #[must_use]
    pub fn new(
        message: impl Into<String>,
        entity: impl Into<String>,
        id: impl Into<String>,
    ) -> Self {
        Self {
            tag: NotFoundErrorTag::Value,
            message: message.into(),
            entity: entity.into(),
            id: id.into(),
        }
    }
}

/// What a [`ConflictError`] is about, so callers branch on it instead of its wording.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ConflictKind {
    /// Any other conflict.
    #[default]
    Other,
    /// The Resource's head or authored state moved past what the caller reviewed.
    StaleResource,
}

#[derive(Clone, Debug, Deserialize, Eq, Error, PartialEq, Serialize)]
#[error("{message}")]
pub struct ConflictError {
    #[serde(rename = "_tag")]
    tag: ConflictErrorTag,
    pub message: String,
    pub path: String,
    /// Not on the wire: it only routes the failure inside the process.
    #[serde(skip)]
    pub kind: ConflictKind,
}

impl ConflictError {
    #[must_use]
    pub fn new(message: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            tag: ConflictErrorTag::Value,
            message: message.into(),
            path: path.into(),
            kind: ConflictKind::Other,
        }
    }

    /// A conflict because the Resource at `path` changed since the caller reviewed it.
    #[must_use]
    pub fn stale_resource(message: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            kind: ConflictKind::StaleResource,
            ..Self::new(message, path)
        }
    }
}
