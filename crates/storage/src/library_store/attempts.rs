//! Unpublished revisions: an agent's attempts at a Resource (docs/mcp-agent-ux-plan.md, 5.1).
//!
//! An attempt is an ordinary immutable revision whose parent was the head when it was saved,
//! with a row in `unpublished_revisions` saying the head does not point to it. The canonical
//! bundle, the `resources` row and the head stay as they are, so nothing is delivered or
//! adopted. Publishing selects the attempt itself as the head (a fast-forward) through the
//! ordinary publication path; its siblings from the same actor go, and attempts no one
//! publishes are pruned by retention.

use super::authority_metadata::revision_summary_from_resource;
use super::revisions::{
    flush_revision_publication, insert_revision, pin_revision_bytes,
    revision_content_matches_summary, revision_directory_name, sync_revision_directory,
    verify_pinned_revision,
};
use super::{
    LibraryError, LibraryStore, PreparedRevisionChange, PreparedRevisionPublication, REVISIONS_DIR,
    sqlite_error,
};
use crate::revision_content_from_summary;
use domain::{
    identifiers::{ResourceId, RevisionId},
    library::Project,
    lineage::RevisionParents,
    resource::Resource,
    revision::{ResourceRevision, RevisionOrigin},
};
use engine::canonical_bundle::CanonicalBundle;
use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior, params};
use std::path::Path;

/// An attempt a publication or retention deleted, whose pinned files go after the commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DiscardedAttempt {
    pub(crate) resource_id: String,
    pub(crate) revision_id: String,
}

/// What `unpublished_revisions` records about an attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UnpublishedRevision {
    pub(crate) resource_id: ResourceId,
    /// Who saved it, such as `agent:claude-code`.
    pub(crate) actor: String,
}

impl LibraryStore {
    /// Records `resource` (the head's Resource with an attempt's changes, never written to the
    /// canonical bundle) as an unpublished revision on the current head, pinning `bundle` as its
    /// files. The head, the `resources` row and the canonical bundle are untouched.
    ///
    /// Saving the same attempt twice (same content and time) returns the first.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::Conflict`] when the head moved while the attempt was pinned, an
    /// invalid error for a Resource without a head, or a validation, filesystem or storage
    /// error.
    pub(crate) fn commit_unpublished_revision(
        &mut self,
        projects: &[Project],
        resource: &Resource,
        bundle: &CanonicalBundle,
        origin: RevisionOrigin,
        actor: &str,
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
                    "Resource {resource_id} has no published version to try a change on"
                ))
            })?;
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
            .map_err(|source| sqlite_error("begin attempt", source))?;
        let actual_head = transaction
            .query_row(
                "SELECT revision_id FROM resource_heads WHERE resource_id = ?1",
                params![resource_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("verify attempt head", source))?;
        if actual_head.as_deref() != Some(head.as_str()) {
            return Err(LibraryError::Conflict(format!(
                "Resource {resource_id} head changed while the attempt was saved"
            )));
        }
        insert_revision(&transaction, &revision)?;
        transaction
            .execute(
                "INSERT INTO unpublished_revisions (revision_id, resource_id, actor, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    revision.revision_id().as_str(),
                    resource_id.as_str(),
                    actor,
                    created_at_ms
                ],
            )
            .map_err(|source| sqlite_error("record unpublished revision", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit attempt", source))?;
        Ok(revision.with_unpublished(true))
    }

    /// The unpublished row of `revision_id`, or `None` when it is published or unknown.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or a validation error for a malformed stored id.
    pub(crate) fn unpublished_revision(
        &self,
        revision_id: &RevisionId,
    ) -> Result<Option<UnpublishedRevision>, LibraryError> {
        self.connection
            .query_row(
                "SELECT resource_id, actor FROM unpublished_revisions WHERE revision_id = ?1",
                params![revision_id.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|source| sqlite_error("read unpublished revision", source))?
            .map(|(resource_id, actor)| {
                Ok(UnpublishedRevision {
                    resource_id: ResourceId::try_new(resource_id)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                    actor,
                })
            })
            .transpose()
    }

    /// Prepares publishing `attempt` as the head of `resource`, which must already hold exactly
    /// the attempt's content (so the `resources` row and the new head agree). Sources linked
    /// since the attempt was saved are machine-local and do not refuse it. The publication
    /// selects the stored attempt rather than appending a copy.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::Conflict`] when `resource` no longer matches the attempt (the
    /// published version changed in a way the attempt did not see), or a filesystem error when
    /// the attempt's pinned files are not intact.
    pub(crate) fn prepare_attempt_publication(
        &self,
        projects: &[Project],
        resource: &Resource,
        attempt: ResourceRevision,
    ) -> Result<PreparedRevisionPublication, LibraryError> {
        let paths = self.portable_paths(projects)?;
        let summary = revision_summary_from_resource(resource, &paths);
        if !revision_content_matches_summary(&attempt, &summary) {
            return Err(LibraryError::Conflict(format!(
                "Resource {} changed since attempt {} was saved",
                resource.id,
                attempt.revision_id()
            )));
        }
        verify_pinned_revision(&self.data_root, &attempt)?;
        Ok(PreparedRevisionPublication {
            changes: vec![PreparedRevisionChange {
                expected_head: attempt.parents.as_slice().first().cloned(),
                revision: attempt,
                existing: true,
            }],
            upstream: Vec::new(),
            meta: Vec::new(),
            imported: None,
        })
    }

    /// How many attempts are unpublished, across every Resource.
    #[cfg(test)]
    pub(crate) fn unpublished_revision_count(&self) -> Result<i64, LibraryError> {
        self.connection
            .query_row("SELECT COUNT(*) FROM unpublished_revisions", [], |row| {
                row.get(0)
            })
            .map_err(|source| sqlite_error("count unpublished revisions", source))
    }
}

/// Inside a publication: deletes `attempt`'s unpublished row, so the head may name it, and its
/// siblings (unpublished attempts of the same Resource by the same actor on the same parent).
/// Returns the siblings deleted.
pub(super) fn publish_attempt_row(
    transaction: &Transaction<'_>,
    attempt: &ResourceRevision,
) -> Result<Vec<DiscardedAttempt>, LibraryError> {
    let actor = transaction
        .query_row(
            "DELETE FROM unpublished_revisions WHERE revision_id = ?1 RETURNING actor",
            params![attempt.revision_id().as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| sqlite_error("publish attempt", source))?
        .ok_or_else(|| {
            LibraryError::Conflict(format!(
                "revision {} is not an unpublished attempt",
                attempt.revision_id()
            ))
        })?;
    let Some(parent) = attempt.parents.as_slice().first() else {
        return Ok(Vec::new());
    };
    delete_attempts(
        transaction,
        "DELETE FROM resource_revisions
         WHERE revision_id IN (
             SELECT attempt.revision_id FROM unpublished_revisions AS attempt
             JOIN revision_parents AS edge
               ON edge.child_revision_id = attempt.revision_id AND edge.ordinal = 0
             WHERE attempt.resource_id = ?1 AND attempt.actor = ?2
               AND edge.parent_revision_id = ?3
               AND NOT EXISTS (SELECT 1 FROM revision_parents AS child
                               WHERE child.parent_revision_id = attempt.revision_id))
         RETURNING resource_id, revision_id",
        params![attempt.resource_id.as_str(), actor, parent.as_str()],
        "discard sibling attempts",
    )
}

/// Inside the retention prune: deletes every attempt saved before `cutoff_ms` that is still
/// unpublished, has no child revision, is not the head, and is not named by a kept eval result
/// or a kept check. Returns the attempts deleted.
pub(super) fn prune_abandoned_attempts(
    transaction: &Transaction<'_>,
    cutoff_ms: i64,
) -> Result<Vec<DiscardedAttempt>, LibraryError> {
    delete_attempts(
        transaction,
        "DELETE FROM resource_revisions
         WHERE revision_id IN (
             SELECT attempt.revision_id FROM unpublished_revisions AS attempt
             WHERE attempt.created_at_ms < ?1
               AND NOT EXISTS (SELECT 1 FROM revision_parents AS child
                               WHERE child.parent_revision_id = attempt.revision_id)
               AND NOT EXISTS (SELECT 1 FROM resource_heads AS head
                               WHERE head.revision_id = attempt.revision_id)
               AND NOT EXISTS (SELECT 1 FROM eval_arm_runs AS arm
                               WHERE arm.arm = attempt.revision_id)
               AND NOT EXISTS (SELECT 1 FROM eval_checks AS checks
                               WHERE checks.kept_revision_id = attempt.revision_id))
         RETURNING resource_id, revision_id",
        params![cutoff_ms],
        "prune abandoned attempts",
    )
}

/// Runs one `DELETE … RETURNING resource_id, revision_id` over attempts. Each deleted
/// revision's unpublished row and parent edge cascade with it.
fn delete_attempts(
    transaction: &Transaction<'_>,
    sql: &str,
    values: impl rusqlite::Params,
    context: &'static str,
) -> Result<Vec<DiscardedAttempt>, LibraryError> {
    let mut statement = transaction
        .prepare(sql)
        .map_err(|source| sqlite_error(context, source))?;
    statement
        .query_map(values, |row| {
            Ok(DiscardedAttempt {
                resource_id: row.get(0)?,
                revision_id: row.get(1)?,
            })
        })
        .map_err(|source| sqlite_error(context, source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error(context, source))
}

/// Removes the pinned files of attempts whose rows a committed transaction deleted. Best
/// effort, like a deleted Resource's files: a folder left behind holds bytes nothing reads.
pub(crate) fn remove_attempt_files(data_root: &Path, discarded: &[DiscardedAttempt]) {
    if discarded.is_empty() {
        return;
    }
    let revisions_root = data_root.join(REVISIONS_DIR);
    for attempt in discarded {
        let (Ok(resource_id), Ok(revision_id)) = (
            ResourceId::try_new(attempt.resource_id.clone()),
            RevisionId::try_new(attempt.revision_id.clone()),
        ) else {
            continue;
        };
        let Ok(directory) = revision_directory_name(&revision_id) else {
            continue;
        };
        let resource_root = revisions_root.join(resource_id.as_str());
        let path = resource_root.join(directory);
        // `remove_dir_all` removes a symlink itself, never what it points to.
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {
                if let Err(error) = sync_revision_directory(&resource_root) {
                    tracing::warn!(%error, "revision folder was not synced after an attempt went");
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "files of a discarded attempt were not removed"
            ),
        }
    }
}
