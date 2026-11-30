//! What a version changed, for Version history.
//!
//! L5 in `design/library-control/wireframes.html`: one Revision against the one before it, and
//! a source's waiting update against the current version before it applies. Both compare
//! pinned or fetched bytes in a read; nothing is stored.

use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::operation::Actor;
use engine::revision_changes::{RevisionChanges, compare_revisions, upstream_revision_files};
use engine::upstream::UpstreamSourceStatus;

use crate::errors::CommandFailure;
use crate::git::sources::Caller;
use crate::library::LibraryRuntime;
use crate::sources::{SourceError, UpdateAccess, read_update, unexpected};

/// Runs one Library read as the app.
fn execute(
    runtime: &LibraryRuntime,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
) -> Result<CommandResult, CommandFailure> {
    let generation = runtime.coordinator().current_generation()?;
    runtime.execute_direct(command(generation), Actor::app())
}

/// What `revision_id` changed from the version before it.
///
/// # Errors
///
/// Returns the Library's failure: an unknown revision, or bytes that cannot be verified.
pub fn revision_changes(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
) -> Result<RevisionChanges, CommandFailure> {
    match execute(runtime, |generation| LibraryCommand::ReadRevisionChanges {
        generation,
        resource_id: resource_id.clone(),
        revision_id: revision_id.clone(),
    })? {
        CommandResult::RevisionChanges { changes } => Ok(*changes),
        _ => Err(unexpected("a version's changes")),
    }
}

/// What the update waiting for `resource_id` would change in its current version `head`.
///
/// That is the update it kept out (its source's files held as the baseline, when the person
/// edited or paused it), else the update `status` offers it (Update automatically off), read at
/// the offered pin (from the cache when it holds the commit). `None` when no update waits.
///
/// # Errors
///
/// Returns why the update or the current version could not be read.
pub fn waiting_update_changes(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    resource_id: &ResourceId,
    head: &RevisionId,
    caller: Caller<'_>,
) -> Result<Option<RevisionChanges>, SourceError> {
    let CommandResult::EvalIncoming { incoming } =
        execute(runtime, |generation| LibraryCommand::ReadEvalIncoming {
            generation,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err(unexpected("a waiting update").into());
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
        execute(runtime, |generation| LibraryCommand::ReadRevisionFiles {
            generation,
            resource_id: resource_id.clone(),
            revision_id: head.clone(),
        })?
    else {
        return Err(unexpected("the current version's files").into());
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
