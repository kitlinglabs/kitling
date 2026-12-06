//! What a version changed, for Version history.
//!
//! L5 in `design/library-control/wireframes.html`: one Revision against the one before it, and
//! a source's waiting update against the current version before it applies. Both compare
//! pinned or fetched bytes in a read; nothing is stored.

use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::revision_changes::{RevisionChanges, compare_revisions, upstream_revision_files};
use engine::upstream::UpstreamSourceStatus;

use crate::errors::CommandFailure;
use crate::git::sources::Caller;
use crate::library::LibraryRuntime;
use crate::sources::{SourceError, UpdateAccess, read_update};

pub fn revision_changes(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
) -> Result<RevisionChanges, CommandFailure> {
    match runtime.execute_current(|generation| LibraryCommand::ReadRevisionChanges {
        generation,
        resource_id: resource_id.clone(),
        revision_id: revision_id.clone(),
    })? {
        CommandResult::RevisionChanges { changes } => Ok(*changes),
        _ => Err(CommandFailure::unexpected("a version's changes")),
    }
}

/// What the update waiting for `resource_id` would change in its current version `head`.
///
/// That is the update it kept out (its source's files held as the baseline, when the person
/// edited or paused it), else the update `status` offers it (Update automatically off), read at
/// the offered pin (from the cache when it holds the commit). `None` when no update waits.
pub fn waiting_update_changes(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    resource_id: &ResourceId,
    head: &RevisionId,
    caller: Caller<'_>,
) -> Result<Option<RevisionChanges>, SourceError> {
    let CommandResult::EvalIncoming { incoming } =
        runtime.execute_current(|generation| LibraryCommand::ReadEvalIncoming {
            generation,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err(CommandFailure::unexpected("a waiting update").into());
    };
    let incoming = if let Some(kept) = incoming {
        kept.files
    } else {
        let (Some(offered), Some(member)) = (
            status
                .offered_changes()
                .filter(|_| status.offers_update_to(resource_id)),
            status
                .members
                .iter()
                .find(|member| member.resource_id == *resource_id),
        ) else {
            return Ok(None);
        };
        let offered = offered.clone();
        read_update(runtime, access, status, &offered, caller)?
            .snapshot
            .member_files(member.upstream_path.as_ref())
    };
    let CommandResult::RevisionFiles { files } =
        runtime.execute_current(|generation| LibraryCommand::ReadRevisionFiles {
            generation,
            resource_id: resource_id.clone(),
            revision_id: head.clone(),
        })?
    else {
        return Err(CommandFailure::unexpected("the current version's files").into());
    };
    Ok(Some(compare_revisions(
        resource_id.clone(),
        None,
        Some(head.clone()),
        &files.files,
        &upstream_revision_files(incoming),
        None,
    )))
}
