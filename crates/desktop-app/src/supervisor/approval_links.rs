//! Where an approval link's decision is made in the app, read from the registered Library.
//!
//! A link (`kitling://approval/<id>`, [`ApprovalLink`]) only names a decision; anyone can write
//! one. Resolving it reads what waits now and answers where the user makes that decision, or
//! that nothing waits. It never answers anything.

use super::proposals::execute_direct;
use super::{SupervisorHandle, SupervisorRequestError};
use domain::approval_link::ApprovalLink;
use domain::content_proposal::{ContentProposal, ProposedChange};
use domain::identifiers::ResourceId;
use domain::resource::InvocationPolicy;
use engine::commands::{CommandResult, LibraryCommand};
use engine::errors::FailureClass;
use engine::ids::LibraryId;
use gpui::{App, AppContext as _, Task};

/// Where the decision an approval link names is made.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApprovalPlace {
    /// The Resource's details: its banner (tools an agent asked for) or its header's menu
    /// (whether the model may use it on its own).
    Resource(ResourceId),
    /// Settings › Agent access, which holds the eval budget.
    AgentSettings,
    /// Nothing waits: the link names nothing, or the user already decided.
    NothingWaiting,
}

/// The Resource whose banner asks about the permissions request `request_id`, while it waits.
#[must_use]
pub fn permissions_place(request_id: &str, requests: &[ContentProposal]) -> ApprovalPlace {
    requests
        .iter()
        .find(|request| {
            request.id == request_id && matches!(request.change, ProposedChange::Permissions(_))
        })
        .and_then(|request| request.target_id.as_deref())
        .and_then(|target| ResourceId::try_new(target).ok())
        .map_or(ApprovalPlace::NothingWaiting, ApprovalPlace::Resource)
}

/// The skill `resource_id` while the model may not use it on its own; `policy` is `None` when
/// the Library no longer holds it.
#[must_use]
pub fn model_invocation_place(
    resource_id: &ResourceId,
    policy: Option<&InvocationPolicy>,
) -> ApprovalPlace {
    match policy {
        Some(policy) if !policy.allow_model_invocation => {
            ApprovalPlace::Resource(resource_id.clone())
        }
        _ => ApprovalPlace::NothingWaiting,
    }
}

impl SupervisorHandle {
    /// Reads where `link`'s decision is made in `library` now.
    ///
    /// # Errors
    ///
    /// Fails when `library` is not registered or a read failed for another reason than the
    /// link naming nothing.
    pub fn resolve_approval_link(
        &self,
        library: &LibraryId,
        link: ApprovalLink,
        cx: &App,
    ) -> Task<Result<ApprovalPlace, SupervisorRequestError>> {
        match link {
            ApprovalLink::EvalBudget => Task::ready(Ok(ApprovalPlace::AgentSettings)),
            ApprovalLink::Permissions(request_id) => {
                // An unregistered Library reads as no requests, which is not "nothing waits".
                if self.registered_runtime(library).is_none() {
                    return SupervisorRequestError::not_open();
                }
                let requests = self.read_proposals(library, cx);
                cx.background_spawn(async move {
                    let requests = requests.await?;
                    Ok(permissions_place(&request_id, &requests.content))
                })
            }
            ApprovalLink::ModelInvocation(resource_id) => {
                let Some(reads) = self.direct_reads(library, cx) else {
                    return SupervisorRequestError::not_open();
                };
                cx.background_spawn(async move {
                    let read = execute_direct(&reads, |generation| LibraryCommand::ReadResource {
                        generation,
                        resource_id: resource_id.clone(),
                    })
                    .await;
                    match read {
                        Ok(CommandResult::Resource { detail, .. }) => Ok(model_invocation_place(
                            &resource_id,
                            Some(&detail.resource.invocation_policy),
                        )),
                        Ok(_) => Err(SupervisorRequestError::Mismatched("a Resource")),
                        Err(failure) if matches!(failure.class, FailureClass::NotFound) => {
                            Ok(model_invocation_place(&resource_id, None))
                        }
                        Err(failure) => Err(SupervisorRequestError::Command(failure)),
                    }
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "approval_links_tests.rs"]
mod tests;
