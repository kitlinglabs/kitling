//! Resource authority and immutable revision persistence.
//!
//! This module owns the resource-shaped `SQLite` queries, payload decoding, parent validation, and
//! canonical/pinned-byte verification used by [`super::LibraryStore`]. The parent store remains
//! the sole owner of the `SQLite` connection and transaction lifecycle.

use super::SqliteResultExt as _;
use super::{LibraryError, LibraryStore, MAX_PAGE_SIZE, MAX_RESOURCE_PAYLOAD_BYTES};
use crate::load_resource_files_with_entrypoint;
use domain::revision::{RevisionOrigin, RevisionRecord};
use domain::{
    identifiers::{ResourceId, RevisionId},
    lineage::{ResourceHead, RevisionParents},
    resource::Resource,
    revision::ResourceRevision,
};
use rusqlite::{OptionalExtension as _, params};
use std::collections::BTreeMap;
use std::path::PathBuf;

impl LibraryStore {
    /// Loads one durable resource and its verified canonical files in a single pass.
    ///
    /// This is useful for operations that need both the resource metadata and the bundle bytes;
    /// it avoids reading and verifying the same canonical files twice.
    pub fn resource_with_files(
        &self,
        resource_id: &str,
    ) -> Result<Option<(Resource, engine::canonical_bundle::CanonicalBundle)>, LibraryError> {
        let Some(mut resource) = self.resource_metadata(resource_id)? else {
            return Ok(None);
        };
        let (files, content) = load_resource_files_with_entrypoint(&self.data_root, &resource)?;
        resource
            .hydrate_entrypoint_content(content)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        Ok(Some((resource, files)))
    }

    /// Loads one durable resource's metadata from `SQLite` only.
    ///
    /// Never reads or verifies canonical files, so a resource whose files are missing still
    /// loads. Entrypoint content is not hydrated.
    pub fn resource_metadata(&self, resource_id: &str) -> Result<Option<Resource>, LibraryError> {
        crate::validate_resource_id_shape(resource_id)?;
        let payload = self
            .connection
            .query_row(
                "SELECT payload_json FROM resources WHERE id = ?1",
                params![resource_id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .context("read durable resource detail")?
            .flatten();
        Self::decode_resource_payload(resource_id, payload.as_deref())
    }

    pub(super) fn decode_resource_payload(
        resource_id: &str,
        payload: Option<&str>,
    ) -> Result<Option<Resource>, LibraryError> {
        let Some(payload) = payload else {
            return Ok(None);
        };
        if payload.len() > MAX_RESOURCE_PAYLOAD_BYTES {
            return Err(LibraryError::Invalid(format!(
                "indexed resource {resource_id} payload exceeds the {MAX_RESOURCE_PAYLOAD_BYTES}-byte limit"
            )));
        }
        let resource: Resource = serde_json::from_str(payload).map_err(|source| {
            LibraryError::Invalid(format!(
                "indexed resource {resource_id} payload is invalid: {source}"
            ))
        })?;
        if resource.id != resource_id || !resource.entrypoint_content.is_empty() {
            return Err(LibraryError::Invalid(format!(
                "indexed resource {resource_id} payload is inconsistent"
            )));
        }
        Ok(Some(resource))
    }

    pub(super) fn decode_required_resource_payload(
        resource_id: &str,
        payload: Option<&str>,
        subject: &str,
    ) -> Result<Resource, LibraryError> {
        Self::decode_resource_payload(resource_id, payload)?
            .ok_or_else(|| LibraryError::Invalid(format!("{subject} {resource_id} has no payload")))
    }

    pub(super) fn authoritative_resources(&self) -> Result<Vec<Resource>, LibraryError> {
        self.authoritative_resource_metadata()?
            .into_iter()
            .map(|mut resource| {
                let (_, content) = load_resource_files_with_entrypoint(&self.data_root, &resource)?;
                resource
                    .hydrate_entrypoint_content(content)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                Ok(resource)
            })
            .collect()
    }

    /// Every Resource's metadata from `SQLite` in one query; canonical files are not read and
    /// entrypoint content is not hydrated.
    pub fn authoritative_resource_metadata(&self) -> Result<Vec<Resource>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT id, payload_json FROM resources ORDER BY display_order, id",
            [],
            "query authoritative resource metadata",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        rows.into_iter()
            .map(|(resource_id, payload)| {
                Self::decode_required_resource_payload(
                    &resource_id,
                    payload.as_deref(),
                    "authoritative resource",
                )
            })
            .collect()
    }

    /// [`Self::resource_revisions`] with the unpublished attempts among them, each marked
    /// ([`ResourceRevision::is_unpublished`]), in the same newest-first order. Saved copies are
    /// excluded; use [`Self::resource_revision_history`] for the full Version history.
    pub fn resource_revisions_including_unpublished(
        &mut self,
        resource_id: &str,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        self.read_revision_page(&resource_id, 0, limit, HistoryScope::WithUnpublished)
    }

    /// Full Version history of `resource_id`: published revisions, unpublished attempts
    /// ([`ResourceRevision::is_unpublished`]), and saved harness copies
    /// ([`ResourceRevision::is_saved_copy`]), in newest-first publication order.
    pub fn resource_revision_history(
        &mut self,
        resource_id: &str,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        self.read_revision_page(&resource_id, 0, limit, HistoryScope::FullHistory)
    }

    pub fn resource_revision_page(
        &mut self,
        resource_id: &ResourceId,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        self.read_revision_page(resource_id, offset, limit, HistoryScope::PublishedOnly)
    }

    fn read_revision_page(
        &self,
        resource_id: &ResourceId,
        offset: usize,
        limit: usize,
        scope: HistoryScope,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        self.ensure_library_ready()?;
        let limit = limit.clamp(1, MAX_PAGE_SIZE);
        let rows = super::query_vec(
            &self.connection,
            "SELECT revision.payload_json, revision.origin_json,
                    attempt.revision_id IS NOT NULL,
                    saved.revision_id IS NOT NULL
             FROM resource_revisions AS revision
             LEFT JOIN unpublished_revisions AS attempt
               ON attempt.revision_id = revision.revision_id
             LEFT JOIN saved_copy_revisions AS saved
               ON saved.revision_id = revision.revision_id
             WHERE revision.resource_id = ?1
               AND (?4 OR attempt.revision_id IS NULL)
               AND (?5 OR saved.revision_id IS NULL)
             ORDER BY revision.publication_order DESC, revision.revision_id DESC
             LIMIT ?2 OFFSET ?3",
            params![
                resource_id.as_str(),
                i64::try_from(limit).unwrap_or(i64::MAX),
                i64::try_from(offset).unwrap_or(i64::MAX),
                scope.includes_unpublished(),
                scope.includes_saved_copies(),
            ],
            "query resource revision list",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )?;
        let mut records = Vec::with_capacity(rows.len());
        let mut labels = Vec::with_capacity(rows.len());
        for (payload, origin, unpublished, saved_copy) in rows {
            records.push(decode_revision_payload_without_parents(&payload)?);
            labels.push((
                revision_origin(origin.as_deref(), unpublished)?,
                unpublished,
                saved_copy,
            ));
        }
        Ok(
            hydrate_revision_page_parents(&self.connection, resource_id, records)?
                .into_iter()
                .zip(labels)
                .map(|(revision, (origin, unpublished, saved_copy))| {
                    revision
                        .with_origin(origin)
                        .with_unpublished(unpublished)
                        .with_saved_copy(saved_copy)
                })
                .collect(),
        )
    }

    pub(crate) fn resource_revision(
        &self,
        revision_id: &RevisionId,
    ) -> Result<ResourceRevision, LibraryError> {
        let (payload, origin, unpublished, saved_copy) = self
            .connection
            .prepare_cached(
                "SELECT revision.payload_json, revision.origin_json,
                        EXISTS(SELECT 1 FROM unpublished_revisions AS attempt
                               WHERE attempt.revision_id = revision.revision_id),
                        EXISTS(SELECT 1 FROM saved_copy_revisions AS saved
                               WHERE saved.revision_id = revision.revision_id)
                 FROM resource_revisions AS revision WHERE revision.revision_id = ?1",
            )
            .and_then(|mut statement| {
                statement
                    .query_row(params![revision_id.as_str()], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<String>>(1)?,
                            row.get::<_, bool>(2)?,
                            row.get::<_, bool>(3)?,
                        ))
                    })
                    .optional()
            })
            .context("read resource revision")?
            .ok_or_else(|| {
                LibraryError::Invalid(format!("resource revision {revision_id} was not found"))
            })?;
        Ok(self
            .decode_revision(&payload)?
            .with_origin(revision_origin(origin.as_deref(), unpublished)?)
            .with_unpublished(unpublished)
            .with_saved_copy(saved_copy))
    }

    pub fn revision_origin(
        &self,
        revision_id: &RevisionId,
    ) -> Result<Option<RevisionOrigin>, LibraryError> {
        let (origin, unpublished) = self
            .connection
            .query_row(
                "SELECT revision.origin_json,
                        EXISTS(SELECT 1 FROM unpublished_revisions AS attempt
                               WHERE attempt.revision_id = revision.revision_id)
                 FROM resource_revisions AS revision WHERE revision.revision_id = ?1",
                params![revision_id.as_str()],
                |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?)),
            )
            .optional()
            .context("read resource revision origin")?
            .ok_or_else(|| {
                LibraryError::NotFound(format!("resource revision {revision_id} was not found"))
            })?;
        revision_origin(origin.as_deref(), unpublished)
    }

    pub fn revision_parents(
        &self,
        revision_id: &RevisionId,
    ) -> Result<RevisionParents, LibraryError> {
        let child_resource = self.read_revision_resource_id(revision_id)?;
        let rows = super::query_vec(
            &self.connection,
            "SELECT parent.parent_revision_id, revision.resource_id
             FROM revision_parents AS parent
             JOIN resource_revisions AS revision
               ON revision.revision_id = parent.parent_revision_id
             WHERE parent.child_revision_id = ?1
             ORDER BY parent.ordinal",
            params![revision_id.as_str()],
            "query revision parents",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        let mut parents = Vec::with_capacity(rows.len());
        for (parent_id, parent_resource) in rows {
            if parent_resource != child_resource.as_str() {
                return Err(LibraryError::Invalid(format!(
                    "revision {revision_id} has a parent from another Resource"
                )));
            }
            parents.push(
                RevisionId::try_new(parent_id)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?,
            );
        }
        RevisionParents::try_new(parents).map_err(|error| LibraryError::Validation(Box::new(error)))
    }

    pub fn resource_head(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<ResourceHead>, LibraryError> {
        Ok(self
            .verified_resource_head(resource_id)?
            .map(|(head, _)| head))
    }

    /// The selected head revision's id as indexed, without reading or verifying the revision:
    /// enough to tell that a Resource is unchanged since an earlier verified read.
    pub fn resource_head_id(&self, resource_id: &str) -> Result<Option<String>, LibraryError> {
        self.connection
            .prepare_cached("SELECT revision_id FROM resource_heads WHERE resource_id = ?1")
            .and_then(|mut statement| {
                statement
                    .query_row(params![resource_id], |row| row.get(0))
                    .optional()
            })
            .context("read Resource head id")
    }

    /// [`Self::resource_head`] with the head revision it read and verified, so a caller that
    /// needs the revision does not read and decode it again.
    pub(crate) fn verified_resource_head(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<(ResourceHead, ResourceRevision)>, LibraryError> {
        let head = self.resource_head_revision(resource_id)?;
        if let Some((_, revision)) = &head {
            self.verify_head_bytes(revision)?;
        }
        Ok(head)
    }

    /// The selected head and its decoded revision, without reading its pinned bytes
    /// ([`Self::verify_head_bytes`]).
    pub(crate) fn resource_head_revision(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<(ResourceHead, ResourceRevision)>, LibraryError> {
        let revision_id = self
            .connection
            .prepare_cached("SELECT revision_id FROM resource_heads WHERE resource_id = ?1")
            .and_then(|mut statement| {
                statement
                    .query_row(params![resource_id.as_str()], |row| row.get::<_, String>(0))
                    .optional()
            })
            .context("read Resource head")?;
        let Some(revision_id) = revision_id else {
            return Ok(None);
        };
        let head = RevisionId::try_new(revision_id)
            .map(|revision_id| ResourceHead::new(resource_id.clone(), revision_id))
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let revision = self.resource_revision(&head.revision_id)?;
        if !revision.content_available {
            return Err(LibraryError::Invalid(format!(
                "selected Resource head {} does not have durable bytes",
                head.revision_id
            )));
        }
        Ok(Some((head, revision)))
    }

    /// Checks a head revision's pinned bytes against its manifest.
    pub(crate) fn verify_head_bytes(
        &self,
        revision: &ResourceRevision,
    ) -> Result<(), LibraryError> {
        super::revisions::verify_pinned_revision_cached(&self.data_root, &self.connection, revision)
    }

    pub(crate) fn materialize_revision(
        &self,
        resource_id: &str,
        revision_id: &str,
    ) -> Result<ResourceRevision, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let revision_id = RevisionId::try_new(revision_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        super::revisions::validate_revision_id(&revision_id)?;
        self.ensure_library_ready()?;
        let revision = self.resource_revision(&revision_id)?;
        if revision.resource_id != resource_id {
            return Err(LibraryError::Invalid(format!(
                "revision {revision_id} does not belong to resource {resource_id}"
            )));
        }
        if !revision.content_available {
            return Err(LibraryError::Invalid(format!(
                "revision {revision_id} was published without immutable content"
            )));
        }
        super::revisions::verify_pinned_revision(&self.data_root, &revision)?;
        Ok(revision)
    }

    /// Returns the app-owned local byte root for a pinned revision.
    ///
    /// The returned path must not be treated as available until the associated revision reports
    /// `content_available = true` and its bytes pass verification.
    pub fn revision_files_root(
        &self,
        resource_id: &str,
        revision_id: &str,
    ) -> Result<PathBuf, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let revision_id = RevisionId::try_new(revision_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let directory = super::revisions::revision_directory_name(&revision_id)?;
        Ok(self
            .data_root
            .join(super::REVISIONS_DIR)
            .join(resource_id.as_str())
            .join(directory)
            .join(super::REVISION_FILES_DIR))
    }

    fn read_revision_resource_id(
        &self,
        revision_id: &RevisionId,
    ) -> Result<ResourceId, LibraryError> {
        let resource_id = self
            .connection
            .prepare_cached("SELECT resource_id FROM resource_revisions WHERE revision_id = ?1")
            .and_then(|mut statement| {
                statement
                    .query_row(params![revision_id.as_str()], |row| row.get::<_, String>(0))
                    .optional()
            })
            .context("read revision Resource identity")?
            .ok_or_else(|| {
                LibraryError::Invalid(format!("resource revision {revision_id} was not found"))
            })?;
        ResourceId::try_new(resource_id).map_err(|error| LibraryError::Validation(Box::new(error)))
    }

    fn decode_revision(&self, payload: &str) -> Result<ResourceRevision, LibraryError> {
        let mut record = decode_revision_payload_without_parents(payload)?;
        // Normalized parent edges are authoritative.
        record.content.parents = self.revision_parents(&record.revision_id)?;
        verify_revision_record(record)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryScope {
    PublishedOnly,
    WithUnpublished,
    FullHistory,
}

impl HistoryScope {
    const fn includes_unpublished(self) -> bool {
        matches!(self, Self::WithUnpublished | Self::FullHistory)
    }

    const fn includes_saved_copies(self) -> bool {
        matches!(self, Self::FullHistory)
    }
}

fn revision_origin(
    origin: Option<&str>,
    unpublished: bool,
) -> Result<Option<RevisionOrigin>, LibraryError> {
    let origin = decode_revision_origin(origin)?;
    Ok(if unpublished {
        origin
    } else {
        origin.map(RevisionOrigin::published)
    })
}

/// Decodes the display-only origin stored beside a revision; legacy rows have none.
fn decode_revision_origin(origin: Option<&str>) -> Result<Option<RevisionOrigin>, LibraryError> {
    origin
        .map(|origin| {
            serde_json::from_str::<RevisionOrigin>(origin).map_err(|source| {
                LibraryError::Invalid(format!("indexed revision origin is invalid: {source}"))
            })
        })
        .transpose()
}

fn decode_revision_payload_without_parents(payload: &str) -> Result<RevisionRecord, LibraryError> {
    serde_json::from_str::<RevisionRecord>(payload).map_err(|source| {
        LibraryError::Invalid(format!("indexed resource revision is invalid: {source}"))
    })
}

/// Verifies a decoded record whose parents have been hydrated from normalized storage.
///
/// The identity is recomputed from content, so a stored payload whose metadata no longer
/// matches its identity is rejected instead of being trusted.
fn verify_revision_record(record: RevisionRecord) -> Result<ResourceRevision, LibraryError> {
    record
        .content
        .parents
        .validate_for_revision(record.content.tombstone)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    record
        .verify()
        .map_err(|error| LibraryError::Validation(Box::new(error)))
}

fn hydrate_revision_page_parents(
    connection: &rusqlite::Connection,
    resource_id: &ResourceId,
    mut records: Vec<RevisionRecord>,
) -> Result<Vec<ResourceRevision>, LibraryError> {
    let revision_ids = records
        .iter()
        .map(|record| record.revision_id.as_str())
        .collect::<Vec<_>>();
    if revision_ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = std::iter::repeat_n("?", revision_ids.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT parent.child_revision_id, parent.parent_revision_id, child.resource_id,
                parent_resource.resource_id
         FROM revision_parents AS parent
         JOIN resource_revisions AS child
           ON child.revision_id = parent.child_revision_id
         JOIN resource_revisions AS parent_resource
           ON parent_resource.revision_id = parent.parent_revision_id
         WHERE child.resource_id = ? AND child.revision_id IN ({placeholders})
         ORDER BY parent.child_revision_id, parent.ordinal"
    );
    let mut values = Vec::with_capacity(revision_ids.len() + 1);
    values.push(resource_id.as_str().to_owned());
    values.extend(
        revision_ids
            .iter()
            .map(|revision_id| (*revision_id).to_owned()),
    );
    let rows = super::query_vec(
        connection,
        &sql,
        rusqlite::params_from_iter(values),
        "query resource revision parent page",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        },
    )?;
    let mut parents_by_revision = BTreeMap::<String, Vec<RevisionId>>::new();
    for (child_id, parent_id, child_resource_id, parent_resource_id) in rows {
        if child_resource_id != parent_resource_id {
            return Err(LibraryError::Invalid(format!(
                "revision {child_id} has a parent from another Resource"
            )));
        }
        parents_by_revision.entry(child_id).or_default().push(
            RevisionId::try_new(parent_id)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?,
        );
    }
    for record in &mut records {
        record.content.parents = RevisionParents::try_new(
            parents_by_revision
                .remove(record.revision_id.as_str())
                .unwrap_or_default(),
        )
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    }
    records.into_iter().map(verify_revision_record).collect()
}
