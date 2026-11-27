//! Saving an agent's attempt at a Resource without publishing it, and publishing one
//! (docs/mcp-agent-ux-plan.md, 5.1).

use super::bundle_transaction::{commit_attempt_publication, read_bundle};
use super::write_session::{current_resource_head, hydrate_for_write, load_for_write};
use super::{
    AuthoringError, BundleContent, Clock, IdGenerator, LibraryWriteSession, ResourceAuthoring,
    plans,
};
use crate::library_store::timestamps::timestamp_ms;
use domain::{
    errors::{ConflictError, NotFoundError},
    identifiers::{ResourceId, RevisionId},
    inputs::UpdateResourceInput,
    lineage::Precondition,
    resource::Resource,
    revision::{ResourceRevision, RevisionOrigin},
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use std::path::Path;

/// A clock that reads one fixed instant: publishing keeps the attempt's own time, so the
/// published Resource matches the attempt's revision exactly.
struct At(String);

impl Clock for At {
    fn now(&self) -> String {
        self.0.clone()
    }
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Saves `input` as an attempt by `actor` (`agent:<name>`): a revision on the current head,
    /// recorded as unpublished, that the head does not move to. The canonical bundle and the
    /// Resource stay as they are, so nothing is delivered or adopted.
    ///
    /// # Errors
    ///
    /// Returns [`AuthoringError::Conflict`] when `precondition` is stale or the head moved while
    /// the attempt was saved, or a typed validation, lock or persistence error.
    pub fn save_attempt(
        &self,
        data_root: &Path,
        input: UpdateResourceInput,
        precondition: &Precondition,
        actor: &str,
    ) -> Result<ResourceRevision, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let current_index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == input.id)
            .ok_or_else(|| {
                NotFoundError::new("Resource was not found", "Resource", input.id.clone())
            })?;
        hydrate_for_write(data_root, &mut snapshot.resources[current_index])?;
        let current = snapshot.resources[current_index].clone();
        let actual_head = current_resource_head(&mut session, &current.id)?;
        precondition.check(&current.id, actual_head.as_ref(), &current)?;
        let before = read_bundle(data_root, &current)?;
        let plan = plans::plan_update(
            &snapshot,
            current_index,
            &current,
            input,
            before.clone(),
            &self.clock,
            None,
        )?;
        refuse_eval_changes(&before, &plan.bundle)?;
        let created_at_ms = timestamp_ms(&plan.resource.updated_at, "attempt updatedAt")?;
        let agent = actor.strip_prefix("agent:").unwrap_or(actor).to_owned();
        let bundle = canonical(plan.bundle)?;
        Ok(session.store()?.commit_unpublished_revision(
            &snapshot.projects,
            &plan.resource,
            &bundle,
            RevisionOrigin::TriedByAgent { agent },
            actor,
            created_at_ms,
        )?)
    }

    /// Publishes the attempt `revision_id` of `resource_id`: the head moves to it when the head
    /// is still the attempt's parent (a fast-forward) and `precondition` names the current head.
    /// The canonical bundle and the Resource take the attempt's content through the ordinary
    /// commit, so delivery runs as for any new head; the same actor's other attempts on that
    /// head are deleted. Publishing the head again changes nothing.
    ///
    /// # Errors
    ///
    /// Returns [`AuthoringError::Conflict`] when the published version moved since the attempt
    /// was saved, `precondition` is stale, or the revision is a published one;
    /// [`AuthoringError::NotFound`] for an unknown revision or one of another Resource; or a
    /// typed lock or persistence error.
    pub fn publish_attempt(
        &self,
        data_root: &Path,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
        precondition: &Precondition,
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
        hydrate_for_write(data_root, &mut snapshot.resources[current_index])?;
        let current = snapshot.resources[current_index].clone();
        let head = current_resource_head(&mut session, &current.id)?;
        if head.as_ref() == Some(revision_id) {
            return Ok(current);
        }
        let store = session.store()?;
        let not_found = || {
            AuthoringError::from(NotFoundError::new(
                "No attempt of this Resource has this revision id; it may have been discarded \
                 when another attempt was published",
                "revisionId",
                revision_id.to_string(),
            ))
        };
        if store.revision_owner(revision_id)?.as_ref() != Some(resource_id) {
            return Err(not_found());
        }
        if store.unpublished_revision(revision_id)?.is_none() {
            return Err(ConflictError::new(
                "This version was already published and has since been replaced",
                revision_id.to_string(),
            )
            .into());
        }
        let attempt = store.resource_revision(revision_id)?;
        if attempt.parents.as_slice().first() != head.as_ref() {
            return Err(ConflictError::new(
                "The published version moved since this attempt was saved",
                head.map(|head| head.to_string()).unwrap_or_default(),
            )
            .into());
        }
        precondition.check(&current.id, head.as_ref(), &current)?;
        let files = store.revision_file_bytes(&attempt)?;
        let bundle: Vec<BundleContent> = files
            .into_iter()
            .map(|(file, content)| BundleContent {
                relative_path: file.relative_path,
                content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect();
        let plan = plans::plan_restore(
            &snapshot,
            current_index,
            &current,
            &attempt,
            bundle,
            &At(attempt.created_at.clone()),
        )?;
        commit_attempt_publication(
            &mut session,
            &plan.snapshot,
            &plan.resource_id,
            &plan.bundle,
            &attempt,
            &self.ids,
        )?;
        Ok(plan.resource)
    }
}

/// The planned bundle as the verified bytes an attempt pins.
/// Refuses an attempt whose files change `evals/`: the cases are the exam, so an agent changes
/// them only through `eval_suite_save` (docs/mcp-agent-ux-plan.md, 5.3). Today an attempt only
/// replaces the entrypoint, so this holds the rule for any later way an attempt carries files.
fn refuse_eval_changes(
    before: &[BundleContent],
    after: &[BundleContent],
) -> Result<(), AuthoringError> {
    fn files(bundle: &[BundleContent]) -> impl Iterator<Item = (&str, &[u8])> {
        bundle
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice()))
    }
    if domain::eval_suite::evals_changed(files(before), files(after)) {
        return Err(domain::errors::ValidationError::new(
            domain::eval_suite::ATTEMPT_CHANGES_EVALS,
            "files",
        )
        .into());
    }
    Ok(())
}

fn canonical(bundle: Vec<BundleContent>) -> Result<CanonicalBundle, AuthoringError> {
    CanonicalBundle::from_verified_files(
        bundle
            .into_iter()
            .map(|file| CanonicalBundleFile {
                relative_path: file.relative_path,
                content: file.content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect(),
    )
    .map_err(|error| AuthoringError::RecoveryRequired(format!("attempt bundle: {error}")))
}
