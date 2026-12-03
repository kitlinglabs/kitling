//! Saved-copy revisions: harness copies backed up into Version history before Kitling writes its
//! own version over them.
//!
//! A saved copy is an ordinary immutable revision whose parent was the head when it was saved,
//! with a row in `saved_copy_revisions` marking it as never the head and excluded from published
//! reads, eval versions, and portable export. Unlike an unpublished attempt, a saved copy is
//! never pruned by retention and counts as recoverable.

use super::authority_metadata::revision_summary_from_resource;
use super::revisions::{flush_revision_publication, insert_revision, pin_revision_bytes};
use super::{LibraryError, LibraryStore, meta_get, meta_set, sqlite_error};
use crate::revision_content_from_summary;
use domain::{
    harness::HarnessId,
    identifiers::{ResourceId, RevisionId},
    library::Project,
    lineage::RevisionParents,
    resource::{NativeSourceRef, Resource},
    revision::{ResourceRevision, RevisionOrigin},
};
use engine::{canonical_bundle::CanonicalBundle, read_models::SavedCopyNote};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

/// Machine-local `workspace_meta` key tracking the one-time automatic-sync notice (D1).
/// Absent = nothing synced yet; `"<N>"` = pending notice for `N` backed-up copies;
/// `"dismissed"` = already dismissed and never shown again.
const AUTO_SYNC_NOTICE_META_KEY: &str = "auto_sync_notice";
const AUTO_SYNC_NOTICE_DISMISSED: &str = "dismissed";

impl LibraryStore {
    /// Records `resource` (the head's Resource with a harness copy's files, never written to the
    /// canonical bundle) as a saved-copy revision on `expected_head`, pinning `bundle` as its
    /// files. The head, the `resources` row and the canonical bundle are untouched.
    ///
    /// Saving the exact same revision twice (same content, parent and time) returns the first.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::Conflict`] when the head does not match `expected_head` or moves
    /// while the revision is pinned, an invalid error for a Resource without a head, or a
    /// validation, filesystem or storage error.
    pub(crate) fn commit_saved_copy_revision(
        &mut self,
        projects: &[Project],
        resource: &Resource,
        bundle: &CanonicalBundle,
        expected_head: &RevisionId,
        (source, harness): (&NativeSourceRef, HarnessId),
        created_at_ms: i64,
    ) -> Result<ResourceRevision, LibraryError> {
        resource
            .validate()
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let device_id = self.device_id()?;
        let paths = self.portable_paths(projects)?;
        let summary = revision_summary_from_resource(resource, &paths);
        let resource_id = ResourceId::try_new(resource.id.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let head = self
            .resource_head(&resource_id)?
            .map(|head| head.revision_id)
            .ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "Resource {resource_id} has no published version to save a copy against"
                ))
            })?;
        if head != *expected_head {
            return Err(LibraryError::Conflict(format!(
                "Resource {resource_id} head is {head}, not the expected {expected_head}"
            )));
        }
        let origin = RevisionOrigin::SavedFromHarness {
            harness,
            path: paths.source_path(
                &source.real_path,
                source.scope,
                source.project_id.as_deref(),
            ),
        };
        let revision = revision_content_from_summary(
            &summary,
            Some(device_id),
            RevisionParents::ordinary(head.clone()),
            true,
        )
        .and_then(ResourceRevision::seal)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?
        .with_origin(Some(origin));
        if self.revision_owner(revision.revision_id())?.is_some() {
            return self.resource_revision(revision.revision_id());
        }
        pin_revision_bytes(&self.data_root, resource, revision.revision_id(), bundle)?;
        flush_revision_publication(&self.data_root)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin saved copy revision", source))?;
        let actual_head = transaction
            .query_row(
                "SELECT revision_id FROM resource_heads WHERE resource_id = ?1",
                params![resource_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("verify saved copy head", source))?;
        if actual_head.as_deref() != Some(head.as_str()) {
            return Err(LibraryError::Conflict(format!(
                "Resource {resource_id} head changed while the saved copy was pinned"
            )));
        }
        insert_revision(&transaction, &revision)?;
        transaction
            .execute(
                "INSERT INTO saved_copy_revisions (revision_id, resource_id, harness, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    revision.revision_id().as_str(),
                    resource_id.as_str(),
                    harness.wire_value(),
                    created_at_ms,
                ],
            )
            .map_err(|source| sqlite_error("record saved copy revision", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit saved copy revision", source))?;
        Ok(revision.with_saved_copy(true))
    }

    /// Saved harness copies of `resource_id` whose parent is `head_revision_id`, newest first,
    /// at most one note per harness (so a Resource's detail shows one quiet note per harness and
    /// clears automatically as soon as the head moves).
    ///
    /// # Errors
    ///
    /// Returns a storage error when the indexed query fails or a stored identifier is invalid.
    pub fn recent_saved_copies(
        &self,
        resource_id: &ResourceId,
        head_revision_id: &RevisionId,
    ) -> Result<Vec<SavedCopyNote>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT sc.harness, sc.revision_id
                 FROM saved_copy_revisions AS sc
                 INNER JOIN revision_parents AS rp
                     ON rp.child_revision_id = sc.revision_id
                    AND rp.ordinal = 0
                 WHERE sc.resource_id = ?1
                   AND rp.parent_revision_id = ?2
                 ORDER BY sc.created_at_ms DESC, sc.revision_id DESC",
            )
            .map_err(|source| sqlite_error("prepare recent saved copies query", source))?;
        let rows = statement
            .query_map(
                params![resource_id.as_str(), head_revision_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .map_err(|source| sqlite_error("query recent saved copies", source))?;
        let mut notes = Vec::new();
        for row in rows {
            let (harness, revision_id) =
                row.map_err(|source| sqlite_error("read recent saved copy row", source))?;
            let harness = HarnessId::parse(&harness)
                .map_err(|error| LibraryError::Invalid(format!("saved copy harness: {error}")))?;
            if notes
                .iter()
                .any(|note: &SavedCopyNote| note.harness == harness)
            {
                continue;
            }
            let revision_id = RevisionId::try_new(revision_id)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            notes.push(SavedCopyNote {
                harness,
                revision_id,
            });
        }
        Ok(notes)
    }

    /// Pending count for the one-time automatic-sync notice (D1): `0` when no differing copy has
    /// been backed up yet or once the notice has been dismissed.
    ///
    /// # Errors
    ///
    /// Returns a storage error when `workspace_meta` cannot be read.
    pub fn pending_auto_sync_notice_count(&self) -> Result<u64, LibraryError> {
        let Some(value) = meta_get(&self.connection, AUTO_SYNC_NOTICE_META_KEY)
            .map_err(|source| sqlite_error("read auto-sync notice count", source))?
        else {
            return Ok(0);
        };
        if value == AUTO_SYNC_NOTICE_DISMISSED {
            return Ok(0);
        }
        Ok(value.parse::<u64>().unwrap_or(0))
    }

    /// Records one newly backed-up differing copy toward the one-time automatic-sync notice (D1).
    /// Once dismissed, later syncs do not re-arm the notice.
    ///
    /// # Errors
    ///
    /// Returns a storage error when `workspace_meta` cannot be updated.
    pub fn record_auto_sync_notice_copy(&self) -> Result<(), LibraryError> {
        let current = meta_get(&self.connection, AUTO_SYNC_NOTICE_META_KEY)
            .map_err(|source| sqlite_error("read auto-sync notice state", source))?;
        if current.as_deref() == Some(AUTO_SYNC_NOTICE_DISMISSED) {
            return Ok(());
        }
        let next = current
            .as_deref()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_add(1);
        meta_set(
            &self.connection,
            AUTO_SYNC_NOTICE_META_KEY,
            &next.to_string(),
        )
        .map_err(|source| sqlite_error("write auto-sync notice count", source))
    }

    /// Marks the one-time automatic-sync notice (D1) dismissed so it is never shown again.
    ///
    /// # Errors
    ///
    /// Returns a storage error when `workspace_meta` cannot be updated.
    pub fn dismiss_auto_sync_notice(&self) -> Result<(), LibraryError> {
        meta_set(
            &self.connection,
            AUTO_SYNC_NOTICE_META_KEY,
            AUTO_SYNC_NOTICE_DISMISSED,
        )
        .map_err(|source| sqlite_error("dismiss auto-sync notice", source))
    }

    /// How many saved-copy revisions are stored across every Resource.
    #[cfg(test)]
    pub(crate) fn saved_copy_revision_count(&self) -> Result<i64, LibraryError> {
        self.connection
            .query_row("SELECT COUNT(*) FROM saved_copy_revisions", [], |row| {
                row.get(0)
            })
            .map_err(|source| sqlite_error("count saved copy revisions", source))
    }
}
