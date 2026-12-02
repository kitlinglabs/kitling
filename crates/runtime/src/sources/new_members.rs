//! New members of a followed source: Add and Skip.
//!
//! An update check offers the member folders a source's snapshot holds that it does not follow
//! and this machine never answered ("1 new skill in team-plugins"). Add installs them into the
//! existing source, taking the update that brought them first; Skip remembers them on this
//! machine, so they are not offered again. Neither is ever done for the user: Update
//! automatically applies only changed files.

use domain::identifiers::UpstreamSourceId;
use domain::trust::remote_text;
use domain::upstream::UpstreamPath;
use engine::mutations::LibraryMutation;
use engine::upstream::{
    ReviewedUpstream, UpdateCheckWrite, UpstreamAnswer, UpstreamQuery, UpstreamSourceStatus,
    added_member_reviews,
};

use super::{
    SourceError, UpdateAccess, read_update, read_upstream, record_update_check, resolve_update,
    source_status, unexpected,
};
use crate::errors::CommandFailure;
use crate::git::sources::Caller;
use crate::library::LibraryRuntime;

/// Skip: the new members `paths` of `source_id` are never offered again on this machine.
///
/// # Errors
///
/// Returns the Library's failure.
pub fn skip_new_members(
    runtime: &LibraryRuntime,
    source_id: &UpstreamSourceId,
    paths: Vec<Option<UpstreamPath>>,
) -> Result<(), CommandFailure> {
    record_update_check(
        runtime,
        source_id,
        UpdateCheckWrite::SkipNewMembers { paths },
    )
}

/// Add: installs the new members `paths` that `status` offers into its source, as new
/// Resources that follow it.
///
/// The members are read at the pin the check found them at. When that is not the source's pin
/// yet, the update that brought them resolves first, answered as Kitling applies an update
/// (`engine::source_review::update_answers`), so adding never skips past an update. Every
/// permission of an added member is answered "Don't allow", as an update's is. Each write goes
/// through `submit` (the app's write path, as the app).
///
/// # Errors
///
/// Returns [`SourceError::NothingToAdd`] when `status` offers none of `paths`, why the update
/// or a member could not be read, and the Library's refusal (a source that moved since
/// `status` was read is refused, never added to).
pub fn add_new_members(
    runtime: &LibraryRuntime,
    access: UpdateAccess<'_>,
    status: &UpstreamSourceStatus,
    paths: &[Option<UpstreamPath>],
    caller: Caller<'_>,
    submit: impl Fn(LibraryMutation) -> Result<(), CommandFailure>,
) -> Result<(), SourceError> {
    let offered = status.new_members();
    if paths.is_empty() || paths.iter().any(|path| !offered.contains(path)) {
        return Err(SourceError::NothingToAdd);
    }
    let incoming = status
        .offered_update()
        .cloned()
        .ok_or(SourceError::NothingToAdd)?;
    let read = read_update(runtime, access, status, &incoming, caller)?;
    if read.plan.pin != status.source.pin {
        return Err(SourceError::Library(
            "the source changed; read it again".into(),
        ));
    }
    let status = if incoming.upstream_digest == status.source.pin.upstream_digest {
        status.clone()
    } else {
        let answers = engine::source_review::update_answers(&read.plan);
        submit(resolve_update(&read, answers.resolutions)?)?;
        source_status(runtime, &status.source.id)?
    };
    // Planned again against the source as it is now, at the pin it now has.
    let UpstreamAnswer::PlanUpdate(plan) = read_upstream(
        runtime,
        UpstreamQuery::PlanUpdate {
            source_id: status.source.id.clone(),
            kind: status.source.kind.clone(),
            snapshot: Box::new((*read.snapshot).clone()),
        },
    )?
    else {
        return Err(unexpected("a plan").into());
    };
    let members = added_member_reviews(&plan, paths)
        .map_err(|refusal| SourceError::Library(remote_text(&refusal.to_string())))?;
    submit(LibraryMutation::AddUpstreamMembers {
        source_id: status.source.id.clone(),
        snapshot: Box::new((*read.snapshot).clone()),
        reviewed: Box::new(ReviewedUpstream {
            kind: status.source.kind.clone(),
            base_pin: Some(status.source.pin),
            commit: read.snapshot.commit.clone(),
            upstream_digest: read.snapshot.upstream_digest.clone(),
            members,
            request_id: None,
            project_id: None,
            origin: engine::upstream::InstallOrigin::Reviewed,
        }),
    })?;
    Ok(())
}
