//! Restoring an earlier revision's content as a new head revision.

use super::bundle_transaction::{
    AuthorityChange, CanonicalBundleWrite, UpstreamCommit, commit, commit_authority,
};
use super::upstream::{follow_rows, followed_source};
use super::write_session::load_for_write;
use super::{
    AuthoringError, BundleContent, Clock, IdGenerator, LibraryWriteSession, ResourceAuthoring,
    plans,
};
use crate::library_store::{LibraryStore, RevisionOrigins, file_approvals::now_ms};
use domain::{
    errors::{NotFoundError, ValidationError},
    identifiers::{ResourceId, RevisionId},
    resource::{Resource, ResourceFile, ResourceKind},
    revision::{ResourceRevision, RestoreRevisionError, RevisionOrigin},
};
use engine::upstream::PauseReason;
use std::path::Path;

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// History only moves forward: the content is appended as a new revision on the current
    /// head, so installs and receipts see the restore exactly like an editor save.
    pub fn restore_revision(
        &self,
        data_root: &Path,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
        expected_head_revision_id: &RevisionId,
    ) -> Result<Resource, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let current_index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id.as_str())
            .ok_or_else(|| {
                NotFoundError::new(
                    "Resource was not found",
                    "Resource",
                    resource_id.to_string(),
                )
            })?;
        let (revision, files) = match restorable_revision(
            session.store()?,
            resource_id,
            revision_id,
            expected_head_revision_id,
        ) {
            Err(error @ AuthoringError::Restore(RestoreRevisionError::AlreadyCurrent { .. })) => {
                let current = snapshot.resources.swap_remove(current_index);
                return repair_current(session.store()?, current, expected_head_revision_id)?
                    .ok_or(error);
            }
            restorable => restorable?,
        };
        // The current version is read from its pinned files, not the canonical ones, so a
        // Resource whose files were damaged can still go back.
        let head_content = pinned_entrypoint(session.store()?, expected_head_revision_id)?;
        snapshot.resources[current_index].hydrate_entrypoint_content(head_content)?;
        let current = snapshot.resources[current_index].clone();
        if revision.kind != current.kind {
            return Err(RestoreRevisionError::KindChanged {
                revision_id: revision_id.clone(),
            }
            .into());
        }
        // A version does not record its format, and an agent's or command's entrypoint is a
        // file in that format: one at another path (a Codex agent's `reviewer.toml` after a
        // Replace made it Markdown, or a Kitling-made `AGENT.md`) would be read in the wrong
        // one and reach harnesses broken, so it is refused rather than guessed.
        if current.kind != ResourceKind::Skill
            && revision.entrypoint_path != current.entrypoint_path
        {
            return Err(ValidationError::new(
                "This version is in another format than the current one, so it can't be used \
                 in its place",
                "revisionId",
            )
            .into());
        }
        let bundle = files
            .into_iter()
            .map(|(file, content)| BundleContent {
                relative_path: file.relative_path,
                content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect();
        let mut plan = plans::plan_restore(
            &snapshot,
            current_index,
            &current,
            &revision,
            bundle,
            &self.clock,
        )?;
        // Going back is the person's choice, so the restored version may reach committed files.
        super::resources::approve_committed_sources(&mut plan.snapshot, &mut plan.resource);
        let origins = RevisionOrigins::every(RevisionOrigin::Restored {
            from_revision_id: revision_id.clone(),
        });
        // Going back on a Resource that follows a source pauses its updates in the same
        // transaction, so the next update cannot undo the user's choice.
        let followed = followed_source(session.store()?, resource_id)?;
        match followed {
            Some((source, mut row)) => {
                row.follow.paused = Some(PauseReason::WentBack);
                row.follow.resumed_digest = None;
                commit_authority(
                    &mut session,
                    &plan.snapshot,
                    &self.ids,
                    AuthorityChange::Write {
                        writes: &[CanonicalBundleWrite {
                            resource_id: &plan.resource_id,
                            bundle: &plan.bundle,
                        }],
                        origins: &origins,
                        upstream: UpstreamCommit {
                            capsules: &[],
                            rows: vec![follow_rows(&source, row, Vec::new(), now_ms())],
                        },
                        meta: Vec::new(),
                    },
                )?;
            }
            None => commit(
                &mut session,
                &plan.snapshot,
                &plan.resource_id,
                &plan.bundle,
                &origins,
                &self.ids,
            )?,
        }
        Ok(plan.resource)
    }
}

/// Restoring the version already in use only puts it back over the Resource's own damaged files:
/// no version is added, and a source's updates go on. `None` when nothing was damaged.
fn repair_current(
    store: &LibraryStore,
    mut resource: Resource,
    head_revision_id: &RevisionId,
) -> Result<Option<Resource>, AuthoringError> {
    if !store.replace_damaged_files(&resource)? {
        return Ok(None);
    }
    resource.hydrate_entrypoint_content(pinned_entrypoint(store, head_revision_id)?)?;
    Ok(Some(resource))
}

fn pinned_entrypoint(
    store: &LibraryStore,
    revision_id: &RevisionId,
) -> Result<String, AuthoringError> {
    let revision = store.resource_revision(revision_id)?;
    store
        .revision_file_bytes(&revision)?
        .into_iter()
        .find(|(file, _)| file.relative_path == revision.entrypoint_path)
        .and_then(|(_, bytes)| String::from_utf8(bytes).ok())
        .ok_or_else(|| {
            AuthoringError::RecoveryRequired(format!(
                "revision {revision_id} has no readable entrypoint in its pinned bundle"
            ))
        })
}

type RestorableRevision = (ResourceRevision, Vec<(ResourceFile, Vec<u8>)>);

/// The caller holds the library write lock, so the checked head cannot move before the commit.
fn restorable_revision(
    store: &LibraryStore,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
    expected_head_revision_id: &RevisionId,
) -> Result<RestorableRevision, AuthoringError> {
    let head = store
        .resource_head(resource_id)?
        .map(|head| head.revision_id)
        .ok_or_else(|| {
            AuthoringError::RecoveryRequired(format!(
                "Resource {resource_id} has no selected revision head"
            ))
        })?;
    if head != *expected_head_revision_id {
        return Err(RestoreRevisionError::StaleHead {
            resource_id: resource_id.clone(),
            expected: expected_head_revision_id.clone(),
            actual: head,
        }
        .into());
    }
    match store.revision_owner(revision_id)? {
        None => {
            return Err(RestoreRevisionError::RevisionNotFound {
                revision_id: revision_id.clone(),
            }
            .into());
        }
        Some(owner) if owner != *resource_id => {
            return Err(RestoreRevisionError::WrongResource {
                resource_id: resource_id.clone(),
                revision_id: revision_id.clone(),
            }
            .into());
        }
        Some(_) => {}
    }
    if *revision_id == head {
        return Err(RestoreRevisionError::AlreadyCurrent {
            revision_id: revision_id.clone(),
        }
        .into());
    }
    if store.read_resource_draft(resource_id)?.is_some() {
        return Err(RestoreRevisionError::DraftPending {
            resource_id: resource_id.clone(),
        }
        .into());
    }
    let revision = store.resource_revision(revision_id)?;
    if !revision.content_available {
        return Err(RestoreRevisionError::ContentUnavailable {
            revision_id: revision_id.clone(),
        }
        .into());
    }
    let files = store.revision_file_bytes(&revision)?;
    Ok((revision, files))
}
