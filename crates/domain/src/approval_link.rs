//! Approval links: `kitling://approval/<id>` URLs that open, in the Kitling app, a decision an
//! agent's change left waiting for the user.
//!
//! A link only says where the decision is. Anyone can write one, so opening it never decides
//! anything: the app shows the decision and the user answers it there. The id names the kind of
//! decision and the stable, non-secret id of what it is about (a stored request's id, or a
//! Resource id), so the same decision always has the same link.

use crate::identifiers::ResourceId;

pub const SCHEME: &str = "kitling";

const HOST: &str = "approval";

const MAX_ID_LEN: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApprovalLink {
    Permissions(String),
    /// A skill the model won't use on its own until the user allows it.
    ModelInvocation(ResourceId),
    EvalBudget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ApprovalLinkError {
    #[error("not a kitling:// link")]
    NotKitling,
    #[error("not a kitling://approval/ link")]
    NotAnApproval,
    #[error("the approval link's id is malformed")]
    Malformed,
}

impl ApprovalLink {
    #[must_use]
    pub fn id(&self) -> String {
        match self {
            Self::Permissions(request_id) => format!("permissions.{request_id}"),
            Self::ModelInvocation(resource_id) => format!("model-invocation.{resource_id}"),
            Self::EvalBudget => "eval-budget".to_owned(),
        }
    }

    #[must_use]
    pub fn url(&self) -> String {
        format!("{SCHEME}://{HOST}/{}", self.id())
    }

    /// Reads a link. Only the scheme is case-insensitive; nothing is percent-decoded, and a
    /// query, fragment, or more than one path segment is refused rather than ignored.
    pub fn parse(url: &str) -> Result<Self, ApprovalLinkError> {
        let rest = url
            .split_once("://")
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case(SCHEME))
            .map(|(_, rest)| rest)
            .ok_or(ApprovalLinkError::NotKitling)?;
        let id = rest
            .strip_prefix(HOST)
            .and_then(|rest| rest.strip_prefix('/'))
            .ok_or(ApprovalLinkError::NotAnApproval)?;
        Self::from_id(id).ok_or(ApprovalLinkError::Malformed)
    }

    fn from_id(id: &str) -> Option<Self> {
        if id == "eval-budget" {
            return Some(Self::EvalBudget);
        }
        let (kind, target) = id.split_once('.')?;
        // The stored-identifier alphabet: no `/`, `.`, `%`, `?`, `#`, or space can follow.
        let plain = !target.is_empty()
            && target.len() <= MAX_ID_LEN
            && target
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'));
        if !plain {
            return None;
        }
        match kind {
            "permissions" => Some(Self::Permissions(target.to_owned())),
            "model-invocation" => ResourceId::try_new(target).ok().map(Self::ModelInvocation),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "approval_link_tests.rs"]
mod tests;
