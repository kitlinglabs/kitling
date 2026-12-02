//! Resource authority and immutable revision persistence.
//!
//! This module owns the resource-shaped `SQLite` queries, payload decoding, parent validation, and
//! canonical/pinned-byte verification used by [`super::LibraryStore`]. The parent store remains
//! the sole owner of the `SQLite` connection and transaction lifecycle.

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

pub(super) fn read_resource_with_files(
    store: &LibraryStore,
    resource_id: &str,
) -> Result<Option<(Resource, engine::canonical_bundle::CanonicalBundle)>, LibraryError> {
    let Some(mut resource) = read_resource_metadata(store, resource_id)? else {
        return Ok(None);
    };
    let (files, content) = load_resource_files_with_entrypoint(&store.data_root, &resource)?;
    resource
        .hydrate_entrypoint_content(content)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    Ok(Some((resource, files)))
}

pub(super) fn read_resource_metadata(
    store: &LibraryStore,
    resource_id: &str,
) -> Result<Option<Resource>, LibraryError> {
    crate::validate_resource_id_shape(resource_id)?;
    let payload = store
        .connection
        .query_row(
            "SELECT payload_json FROM resources WHERE id = ?1",
            params![resource_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|source| super::sqlite_error("read durable resource detail", source))?
        .flatten();
    decode_resource_payload(resource_id, payload.as_deref())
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

pub(super) fn read_authoritative_resources(
    store: &LibraryStore,
    hydrate: bool,
) -> Result<Vec<Resource>, LibraryError> {
    let query = "SELECT id, payload_json FROM resources ORDER BY display_order, id";
    let mut statement = store.connection.prepare(query).map_err(|source| {
        super::sqlite_error(
            if hydrate {
                "prepare authoritative resource list"
            } else {
                "prepare authoritative resource metadata"
            },
            source,
        )
    })?;
    let rows = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })
        .map_err(|source| {
            super::sqlite_error(
                if hydrate {
                    "query authoritative resource list"
                } else {
                    "query authoritative resource metadata"
                },
                source,
            )
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| {
            super::sqlite_error(
                if hydrate {
                    "decode authoritative resource list"
                } else {
                    "decode authoritative resource metadata"
                },
                source,
            )
        })?;

    rows.into_iter()
        .map(|(resource_id, payload)| {
            let Some(mut resource) = decode_resource_payload(&resource_id, payload.as_deref())?
            else {
                return Err(LibraryError::Invalid(format!(
                    "authoritative resource {resource_id} is missing its durable payload"
                )));
            };
            if hydrate {
                let (_, content) =
                    load_resource_files_with_entrypoint(&store.data_root, &resource)?;
                resource
                    .hydrate_entrypoint_content(content)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            }
            Ok(resource)
        })
        .collect()
}

/// Which non-head revisions a history read includes alongside published versions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HistoryScope {
    /// Published revisions only: what every "newest version" read means.
    PublishedOnly,
    /// Published revisions and unpublished attempts, each marked unpublished.
    WithUnpublished,
    /// Full version history: published revisions, unpublished attempts, and saved copies.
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

pub(super) fn read_revision_page(
    store: &LibraryStore,
    resource_id: &ResourceId,
    offset: usize,
    limit: usize,
    scope: HistoryScope,
) -> Result<Vec<ResourceRevision>, LibraryError> {
    store.ensure_library_ready()?;
    let limit = limit.clamp(1, MAX_PAGE_SIZE);
    let mut statement = store
        .connection
        .prepare(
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
        )
        .map_err(|source| super::sqlite_error("prepare resource revision list", source))?;
    let rows = statement
        .query_map(
            params![
                resource_id.as_str(),
                i64::try_from(limit).unwrap_or(i64::MAX),
                i64::try_from(offset).unwrap_or(i64::MAX),
                scope.includes_unpublished(),
                scope.includes_saved_copies(),
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .map_err(|source| super::sqlite_error("query resource revision list", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| super::sqlite_error("decode resource revision row", source))?;
    drop(statement);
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
        hydrate_revision_page_parents(&store.connection, resource_id, records)?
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

pub(super) fn read_revision(
    store: &LibraryStore,
    revision_id: &RevisionId,
) -> Result<ResourceRevision, LibraryError> {
    let (payload, origin, unpublished, saved_copy) = store
        .connection
        .query_row(
            "SELECT revision.payload_json, revision.origin_json,
                    EXISTS(SELECT 1 FROM unpublished_revisions AS attempt
                           WHERE attempt.revision_id = revision.revision_id),
                    EXISTS(SELECT 1 FROM saved_copy_revisions AS saved
                           WHERE saved.revision_id = revision.revision_id)
             FROM resource_revisions AS revision WHERE revision.revision_id = ?1",
            params![revision_id.as_str()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, bool>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()
        .map_err(|source| super::sqlite_error("read resource revision", source))?
        .ok_or_else(|| {
            LibraryError::Invalid(format!("resource revision {revision_id} was not found"))
        })?;
    Ok(decode_revision(store, &payload)?
        .with_origin(revision_origin(origin.as_deref(), unpublished)?)
        .with_unpublished(unpublished)
        .with_saved_copy(saved_copy))
}

/// The origin of `revision_id` as history shows it, without reading its payload.
pub(super) fn read_revision_origin(
    store: &LibraryStore,
    revision_id: &RevisionId,
) -> Result<Option<RevisionOrigin>, LibraryError> {
    let (origin, unpublished) = store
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
        .map_err(|source| super::sqlite_error("read resource revision origin", source))?
        .ok_or_else(|| {
            LibraryError::NotFound(format!("resource revision {revision_id} was not found"))
        })?;
    revision_origin(origin.as_deref(), unpublished)
}

/// The origin history shows: the stored one, except that a published attempt reads as the
/// agent's change (`RevisionOrigin::published`).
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

pub(super) fn read_revision_parents(
    store: &LibraryStore,
    revision_id: &RevisionId,
) -> Result<RevisionParents, LibraryError> {
    let child_resource = read_revision_resource_id(store, revision_id)?;
    let mut statement = store
        .connection
        .prepare(
            "SELECT parent.parent_revision_id, revision.resource_id
             FROM revision_parents AS parent
             JOIN resource_revisions AS revision
               ON revision.revision_id = parent.parent_revision_id
             WHERE parent.child_revision_id = ?1
             ORDER BY parent.ordinal",
        )
        .map_err(|source| super::sqlite_error("prepare revision parents", source))?;
    let rows = statement
        .query_map(params![revision_id.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|source| super::sqlite_error("query revision parents", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| super::sqlite_error("decode revision parents", source))?;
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

pub(super) fn read_head(
    store: &LibraryStore,
    resource_id: &ResourceId,
) -> Result<Option<ResourceHead>, LibraryError> {
    let revision_id = store
        .connection
        .query_row(
            "SELECT revision_id FROM resource_heads WHERE resource_id = ?1",
            params![resource_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| super::sqlite_error("read Resource head", source))?;
    let head = revision_id
        .map(|revision_id| {
            RevisionId::try_new(revision_id)
                .map(|revision_id| ResourceHead::new(resource_id.clone(), revision_id))
                .map_err(|error| LibraryError::Validation(Box::new(error)))
        })
        .transpose()?;
    if let Some(head) = &head {
        let revision = read_revision(store, &head.revision_id)?;
        if !revision.content_available {
            return Err(LibraryError::Invalid(format!(
                "selected Resource head {} does not have durable bytes",
                head.revision_id
            )));
        }
        super::revisions::verify_pinned_revision_cached(
            &store.data_root,
            &store.connection,
            &revision,
        )?;
    }
    Ok(head)
}

pub(super) fn materialize_revision(
    store: &LibraryStore,
    resource_id: &str,
    revision_id: &str,
) -> Result<ResourceRevision, LibraryError> {
    let resource_id = ResourceId::try_new(resource_id.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let revision_id = RevisionId::try_new(revision_id.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    super::revisions::validate_revision_id(&revision_id)?;
    store.ensure_library_ready()?;
    let revision = read_revision(store, &revision_id)?;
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
    super::revisions::verify_pinned_revision(&store.data_root, &revision)?;
    Ok(revision)
}

pub(super) fn revision_files_root(
    store: &LibraryStore,
    resource_id: &str,
    revision_id: &str,
) -> Result<PathBuf, LibraryError> {
    let resource_id = ResourceId::try_new(resource_id.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let revision_id = RevisionId::try_new(revision_id.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let directory = super::revisions::revision_directory_name(&revision_id)?;
    Ok(store
        .data_root
        .join(super::REVISIONS_DIR)
        .join(resource_id.as_str())
        .join(directory)
        .join(super::REVISION_FILES_DIR))
}

pub(super) fn read_revision_resource_id(
    store: &LibraryStore,
    revision_id: &RevisionId,
) -> Result<ResourceId, LibraryError> {
    let resource_id = store
        .connection
        .query_row(
            "SELECT resource_id FROM resource_revisions WHERE revision_id = ?1",
            params![revision_id.as_str()],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| super::sqlite_error("read revision Resource identity", source))?
        .ok_or_else(|| {
            LibraryError::Invalid(format!("resource revision {revision_id} was not found"))
        })?;
    ResourceId::try_new(resource_id).map_err(|error| LibraryError::Validation(Box::new(error)))
}

/// Decodes a stored revision payload into an unverified record.
///
/// Parent edges live in normalized storage, which is authoritative, so callers hydrate
/// `content.parents` and then verify the identity.
fn decode_revision_payload_without_parents(payload: &str) -> Result<RevisionRecord, LibraryError> {
    serde_json::from_str::<RevisionRecord>(payload).map_err(|source| {
        LibraryError::Invalid(format!("indexed resource revision is invalid: {source}"))
    })
}

pub(super) fn decode_revision(
    store: &LibraryStore,
    payload: &str,
) -> Result<ResourceRevision, LibraryError> {
    let mut record = decode_revision_payload_without_parents(payload)?;
    // Normalized parent edges are authoritative.
    record.content.parents = read_revision_parents(store, &record.revision_id)?;
    verify_revision_record(record)
}

/// Verifies a decoded record whose parents have been hydrated from normalized storage.
///
/// The identity is recomputed from content, so a stored payload whose metadata no longer
/// matches its identity is rejected instead of being trusted.
pub(super) fn verify_revision_record(
    record: RevisionRecord,
) -> Result<ResourceRevision, LibraryError> {
    record
        .content
        .parents
        .validate_for_revision(record.content.tombstone)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    record
        .verify()
        .map_err(|error| LibraryError::Validation(Box::new(error)))
}

/// Hydrates and validates the parents of one Resource's revisions.
///
/// All parent edges are read in one batched statement.
pub(super) fn hydrate_revision_page_parents(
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
    let mut statement = connection
        .prepare(&sql)
        .map_err(|source| super::sqlite_error("prepare resource revision parent page", source))?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|source| super::sqlite_error("query resource revision parent page", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| super::sqlite_error("decode resource revision parent page", source))?;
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
