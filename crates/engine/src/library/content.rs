//! Request types shared by native Prompts and Context Documents.

use domain::prompt_context::{ContextDocument, Prompt};

/// A bounded, query-filtered page request for native Prompts or Context Collections.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentPageRequest {
    pub offset: usize,
    pub limit: usize,
    pub query: String,
}

impl ContentPageRequest {
    /// The largest page any native content list returns.
    pub const MAX_LIMIT: usize = 512;

    /// Creates a bounded request, clamping the page size to the engine limit.
    #[must_use]
    pub fn new(offset: usize, limit: usize, query: impl Into<String>) -> Self {
        Self {
            offset,
            limit: limit.clamp(1, Self::MAX_LIMIT),
            query: query.into(),
        }
    }
}

/// The digest and timestamp a Prompt or Context Document mutation expects to replace.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentPrecondition {
    pub digest: String,
    pub updated_at: String,
}

impl ContentPrecondition {
    #[must_use]
    pub fn from_prompt(prompt: &Prompt) -> Self {
        Self {
            digest: prompt.digest.as_str().to_owned(),
            updated_at: prompt.updated_at.clone(),
        }
    }

    #[must_use]
    pub fn from_document(document: &ContextDocument) -> Self {
        Self {
            digest: document.digest.as_str().to_owned(),
            updated_at: document.updated_at.clone(),
        }
    }
}
