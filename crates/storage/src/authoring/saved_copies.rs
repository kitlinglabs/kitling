//! Saving a harness copy into Version history without moving the Resource head.

use super::adoption::adopted_bundle;
use super::validation::validate_generated;
use super::write_session::{current_resource_head, hydrate_for_write, load_for_write};
use super::{
    AdoptedResourceFile, AuthoringError, BundleContent, Clock, IdGenerator, LibraryWriteSession,
    ResourceAuthoring,
};
use crate::library_store::timestamps::timestamp_ms;
use domain::{
    errors::{ConflictError, NotFoundError},
    harness::HarnessId,
    identifiers::{BundleDigest, ResourceId, RevisionId},
    resource::NativeSourceRef,
    revision::ResourceRevision,
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use std::path::Path;

/// What [`ResourceAuthoring::save_copy_revision`] did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SavedCopyOutcome {
    /// Recorded as a new saved-copy revision on the current head.
    Saved(Box<ResourceRevision>),
    /// The copy's bundle digest already matched the head or a recoverable revision; nothing was
    /// written.
    AlreadyKept,
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Records the files of a harness copy into Version history as a saved-copy revision on
    /// `expected_head`, without changing `resources`, the canonical bundle, or the Resource head.
    ///
    /// Inside the Library write lock, returns [`SavedCopyOutcome::AlreadyKept`] when the copy's
    /// bundle digest already matches the head or any recoverable revision (including an earlier
    /// saved copy).
    ///
    /// # Errors
    ///
    /// Returns [`AuthoringError::NotFound`] for an unknown Resource, [`AuthoringError::Conflict`]
    /// when the head moved away from `expected_head`, [`AuthoringError::Validation`] when `files`
    /// are invalid or omit the Resource's entrypoint, and a lock, recovery, or persistence error
    /// otherwise.
    pub fn save_copy_revision(
        &self,
        data_root: &Path,
        resource_id: &ResourceId,
        expected_head: &RevisionId,
        (source, harness): (&NativeSourceRef, HarnessId),
        files: Vec<AdoptedResourceFile>,
    ) -> Result<SavedCopyOutcome, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let mut snapshot = load_for_write(&mut session, false)?;
        let index = snapshot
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
        let actual_head = current_resource_head(&mut session, &snapshot.resources[index].id)?;
        if actual_head.as_ref() != Some(expected_head) {
            return Err(ConflictError::new(
                "The Resource changed before its harness copy was saved",
                resource_id.to_string(),
            )
            .into());
        }
        hydrate_for_write(data_root, &mut snapshot.resources[index])?;
        let current = &snapshot.resources[index];
        let (bundle, manifest, entrypoint_content) =
            adopted_bundle(files, &current.entrypoint_path)?;
        let kept_digest = BundleDigest::of_manifest(&manifest);
        if kept_digest.as_str() == current.bundle_digest.as_str()
            || session
                .store()?
                .recoverable_bundle_digests(resource_id)?
                .iter()
                .any(|digest| digest == kept_digest.as_str())
        {
            return Ok(SavedCopyOutcome::AlreadyKept);
        }
        let updated_at = validate_generated(&self.clock.now(), "clock")?;
        let created_at_ms = timestamp_ms(&updated_at, "saved copy updatedAt")?;
        let transition = current.replace_bundle(
            current.format,
            current.entrypoint_path.clone(),
            entrypoint_content,
            kept_digest,
            manifest,
            updated_at,
        )?;
        let (copy_resource, _) = transition.into_parts();
        let canonical = canonical(bundle)?;
        let revision = session.store()?.commit_saved_copy_revision(
            &snapshot.projects,
            &copy_resource,
            &canonical,
            expected_head,
            (source, harness),
            created_at_ms,
        )?;
        Ok(SavedCopyOutcome::Saved(Box::new(revision)))
    }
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
    .map_err(|error| AuthoringError::RecoveryRequired(format!("saved copy bundle: {error}")))
}
