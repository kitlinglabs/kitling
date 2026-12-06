//! Command inputs for creating and updating Resources, Projects, and Prompts.

use crate::identifiers::{PromptId, ResourceId};
use crate::prompt_context::ContentFormat;
use crate::resource::{InvocationPolicy, Resource, ResourceKind};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreateResourceInput {
    pub name: String,
    pub description: String,
    pub kind: ResourceKind,
    pub content: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub invocation_policy: InvocationPolicy,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdateResourceInput {
    pub id: ResourceId,
    pub name: String,
    pub description: String,
    pub content: String,
    pub tags: Vec<String>,
    #[serde(default)]
    pub invocation_policy: InvocationPolicy,
}

impl UpdateResourceInput {
    /// Builds an update input from `resource`'s current fields with `content` as the new body.
    #[must_use]
    pub fn of(resource: &Resource, content: impl Into<String>) -> Self {
        Self {
            id: resource.id.clone(),
            name: resource.name.clone(),
            description: resource.description.clone(),
            content: content.into(),
            tags: resource.tags.clone(),
            invocation_policy: resource.invocation_policy,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AddProjectInput {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ImportResourceInput {
    pub path: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CreatePromptInput {
    pub name: String,
    pub description: String,
    pub content: String,
    pub content_format: ContentFormat,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct UpdatePromptInput {
    pub id: PromptId,
    pub name: String,
    pub description: String,
    pub content: String,
    pub content_format: ContentFormat,
}
