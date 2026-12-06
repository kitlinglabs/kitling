//! Interactive reads: Resource pages and details, drafts, revisions, and read-only plans.

use super::{ExecutionOutcome, OneShotResponse};
use crate::outcomes::{LibraryPageUpdate, LibraryResourceUpdate};
use domain::identifiers::ResourceId;
use domain::revision::ResourceRevision;
use engine::{
    commands::{CommandResult, LibraryCommand},
    coordinator::LibraryCoordinator,
    errors::{CoordinatorError, RequestError, command_value},
    library_runtime::{
        HeadReplies, InteractiveLibraryRead, ResourceDeletionPlansRequest,
        ResourceDraftReadRequest, ResourceHeadsRequest, ResourceRevisionRequest,
    },
    queries::ResourcePageRequest,
    responder::Responders,
};
use library_backend::SqliteLibraryBackend;

pub enum ReadOutcome {
    /// Publishes through the page query admission. Boxed: a page is much larger than the
    /// other outcomes.
    Page(Box<LibraryPageUpdate>),
    /// Publishes through the Resource-detail query admission and the Resource lane.
    Resource(LibraryResourceUpdate),
    /// Answers the request's own one-shot channel.
    Response(OneShotResponse),
}

/// Answers every caller of the read with `response`.
fn respond<T: Clone + Send + 'static>(
    responders: Responders<T>,
    response: Result<T, RequestError>,
) -> ExecutionOutcome {
    ExecutionOutcome::Read(ReadOutcome::Response(OneShotResponse::to_all(
        responders, response,
    )))
}

/// Runs one command at the coordinator's current generation and extracts its typed value.
pub(crate) fn execute_current<T>(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
    extract: impl FnOnce(CommandResult) -> Option<T>,
) -> Result<T, RequestError> {
    let generation = coordinator.current_generation()?;
    command_value(coordinator.execute(command(generation)), extract)
}

pub(crate) fn execute_interactive_read(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    work: InteractiveLibraryRead,
) -> ExecutionOutcome {
    match work {
        InteractiveLibraryRead::Page(request) => execute_page(coordinator, request),
        InteractiveLibraryRead::Resource(resource_id) => execute_resource(coordinator, resource_id),
        InteractiveLibraryRead::ResourceRevisions(request) => {
            execute_resource_revisions(coordinator, request)
        }
        InteractiveLibraryRead::RevisionFiles(request) => {
            let (resource_id, revision_id, responders) = request.into_parts();
            let result = execute_current(
                coordinator,
                |generation| LibraryCommand::ReadRevisionFiles {
                    generation,
                    resource_id,
                    revision_id,
                },
                |result| match result {
                    CommandResult::RevisionFiles { files } => Some(files),
                    _ => None,
                },
            );
            respond(responders, result)
        }
        InteractiveLibraryRead::ResourceDraft(request) => {
            execute_resource_draft_read(coordinator, request)
        }
        InteractiveLibraryRead::ResourceDeletionPlans(request) => {
            execute_resource_deletion_plans(coordinator, request)
        }
        InteractiveLibraryRead::ResourceHeads(request) => {
            execute_resource_heads(coordinator, request)
        }
    }
}

fn execute_page(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourcePageRequest,
) -> ExecutionOutcome {
    let page = execute_current(
        coordinator,
        |generation| LibraryCommand::ReadResourcePage {
            generation,
            request,
        },
        |result| match result {
            CommandResult::Page { page, .. } => Some(page),
            _ => None,
        },
    );
    let update = match page {
        Ok(page) => LibraryPageUpdate::Updated(page),
        Err(error) if superseded(&error) => return ExecutionOutcome::Superseded,
        Err(error) => LibraryPageUpdate::Error { error },
    };
    ExecutionOutcome::Read(ReadOutcome::Page(Box::new(update)))
}

/// A stale or cancelled page/detail read is replaced by the newer read that superseded it.
const fn superseded(error: &RequestError) -> bool {
    matches!(
        error,
        RequestError::Stale { .. } | RequestError::Cancelled | RequestError::Superseded
    )
}

fn execute_resource(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    resource_id: ResourceId,
) -> ExecutionOutcome {
    let requested_resource_id = resource_id.clone();
    let detail = execute_current(
        coordinator,
        |generation| LibraryCommand::ReadResourceReview {
            generation,
            resource_id,
        },
        |result| match result {
            CommandResult::Resource { detail, .. } => Some(detail),
            _ => None,
        },
    );
    let update = match detail {
        Ok(detail) => LibraryResourceUpdate::Updated(detail),
        Err(error) if superseded(&error) => return ExecutionOutcome::Superseded,
        Err(error) => LibraryResourceUpdate::Error {
            resource_id: requested_resource_id,
            error,
        },
    };
    ExecutionOutcome::Read(ReadOutcome::Resource(update))
}

fn execute_resource_draft_read(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourceDraftReadRequest,
) -> ExecutionOutcome {
    let (resource_id, responders) = request.into_parts();
    let result = execute_current(
        coordinator,
        |generation| LibraryCommand::ReadResourceDraft {
            generation,
            resource_id,
        },
        |result| match result {
            CommandResult::ResourceDraft { draft, .. } => Some(draft),
            _ => None,
        },
    );
    respond(responders, result)
}

pub(crate) fn execute_resource_revisions(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourceRevisionRequest,
) -> ExecutionOutcome {
    let include_unpublished = request.include_unpublished();
    let (resource_id, limit, responders) = request.into_parts();
    let requested_resource_id = resource_id.clone();
    let result = match coordinator.current_generation() {
        Ok(generation) => map_resource_revision_command_result(
            coordinator.execute(LibraryCommand::ReadResourceRevisions {
                generation,
                resource_id,
                limit,
                include_unpublished,
            }),
            &requested_resource_id,
            limit,
        ),
        Err(error) => Err(error.into()),
    };
    respond(responders, result)
}

pub(crate) fn map_resource_revision_command_result<E: std::error::Error + 'static>(
    result: Result<CommandResult, CoordinatorError<E>>,
    requested_resource_id: &ResourceId,
    limit: usize,
) -> Result<Vec<ResourceRevision>, RequestError> {
    let revisions = command_value(result, |result| match result {
        CommandResult::Revisions {
            resource_id,
            revisions,
            ..
        } => Some((resource_id, revisions)),
        _ => None,
    })?;
    match revisions {
        (resource_id, revisions)
            if resource_id == *requested_resource_id && revisions.len() <= limit =>
        {
            Ok(revisions)
        }
        _ => Err(RequestError::Unexpected {
            detail: "revision read returned an invalid identity or page size".to_owned(),
        }),
    }
}

/// Every member's plan in one job, in member order: one member that can't be planned (changed,
/// gone) fails alone.
fn execute_resource_deletion_plans(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourceDeletionPlansRequest,
) -> ExecutionOutcome {
    let (members, responders) = request.into_parts();
    let replies = members
        .into_iter()
        .map(|(resource_id, precondition)| {
            execute_current(
                coordinator,
                |generation| LibraryCommand::PrepareResourceDeletion {
                    generation,
                    resource_id,
                    precondition,
                },
                |result| match result {
                    CommandResult::ResourceDeletionPlan { plan, .. } => Some(plan),
                    _ => None,
                },
            )
        })
        .collect();
    respond(responders, Ok(replies))
}

/// Every Resource's head in one job, in request order: one that can't be read fails alone.
fn execute_resource_heads(
    coordinator: &LibraryCoordinator<SqliteLibraryBackend>,
    request: ResourceHeadsRequest,
) -> ExecutionOutcome {
    let (resource_ids, responders) = request.into_parts();
    let replies: HeadReplies = resource_ids
        .into_iter()
        .map(|resource_id| {
            let generation = coordinator.current_generation()?;
            let requested_resource_id = resource_id.clone();
            map_resource_revision_command_result(
                coordinator.execute(LibraryCommand::ReadResourceRevisions {
                    generation,
                    resource_id,
                    limit: 1,
                    include_unpublished: false,
                }),
                &requested_resource_id,
                1,
            )
            .map(|revisions| revisions.into_iter().next())
        })
        .collect();
    respond(responders, Ok(replies))
}
