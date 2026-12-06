//! Full validation of the rebuildable Resource, revision, and draft indexes, for tests and
//! diagnostics.

use super::SqliteResultExt as _;
use super::authority_metadata::resource_summary_from_row;
use super::drafts::{decode_resource_draft_row, resource_draft_row};
use crate::LibraryError;
use domain::revision::RevisionRecord;
use rusqlite::{Connection, OptionalExtension as _};

#[allow(clippy::too_many_lines)]
pub(super) fn validate_index_contents(connection: &Connection) -> Result<(), LibraryError> {
    super::schema::validate_resource_search(connection)?;
    let _ = super::query_vec(
        connection,
        "SELECT id, name, description, kind, tags_json, file_count, source_count
         FROM resources",
        [],
        "query indexed resource validation",
        resource_summary_from_row,
    )?;

    let rows = super::query_vec(
        connection,
        "SELECT revision_id, resource_id, bundle_digest, payload_json, content_available
         FROM resource_revisions",
        [],
        "query indexed revision validation",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)? != 0,
            ))
        },
    )?;
    for (revision_id, resource_id, bundle_digest, payload_json, content_available) in rows {
        // Structural consistency only: identity verification happens where parents are hydrated
        // from normalized storage (`decode_revision`).
        let revision: RevisionRecord = serde_json::from_str(&payload_json).map_err(|source| {
            LibraryError::Invalid(format!(
                "indexed revision {revision_id} payload is invalid: {source}"
            ))
        })?;
        if revision.revision_id.as_str() != revision_id
            || revision.content.resource_id.as_str() != resource_id
            || revision.content.bundle_digest.as_str() != bundle_digest
            || revision.content.content_available != content_available
        {
            return Err(LibraryError::Invalid(format!(
                "indexed revision {revision_id} fields are inconsistent"
            )));
        }
    }

    let invalid_parent_shape = connection
        .query_row(
            "SELECT COUNT(*)
             FROM resource_revisions AS child
             LEFT JOIN revision_parents AS parent
               ON parent.child_revision_id = child.revision_id
             GROUP BY child.revision_id
             HAVING COUNT(parent.parent_revision_id) > 2
                OR (json_extract(child.payload_json, '$.tombstone') = 1
                    AND COUNT(parent.parent_revision_id) != 1)
             LIMIT 1",
            [],
            |_| Ok(1_i64),
        )
        .optional()
        .context("validate revision parent shapes")?;
    if invalid_parent_shape.is_some() {
        return Err(LibraryError::Invalid(
            "indexed Resource revision has an invalid parent shape".into(),
        ));
    }
    let invalid_parent_resource = connection
        .query_row(
            "SELECT COUNT(*)
             FROM revision_parents AS edge
             JOIN resource_revisions AS child ON child.revision_id = edge.child_revision_id
             JOIN resource_revisions AS parent ON parent.revision_id = edge.parent_revision_id
             WHERE child.resource_id != parent.resource_id",
            [],
            |row| row.get::<_, i64>(0),
        )
        .context("validate revision parent Resources")?;
    if invalid_parent_resource != 0 {
        return Err(LibraryError::Invalid(
            "indexed Resource revision has a cross-Resource parent".into(),
        ));
    }
    let invalid_heads = connection
        .query_row(
            "SELECT COUNT(*)
             FROM resource_heads AS head
             JOIN resource_revisions AS revision ON revision.revision_id = head.revision_id
             WHERE revision.resource_id != head.resource_id
                OR revision.content_available != 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .context("validate Resource heads")?;
    if invalid_heads != 0 {
        return Err(LibraryError::Invalid(
            "selected Resource head is inconsistent or lacks durable bytes".into(),
        ));
    }
    let missing_heads = connection
        .query_row(
            "SELECT COUNT(*) FROM resources AS resource
             WHERE NOT EXISTS (
                 SELECT 1 FROM resource_heads AS head WHERE head.resource_id = resource.id
             )",
            [],
            |row| row.get::<_, i64>(0),
        )
        .context("validate selected Resource heads")?;
    if missing_heads != 0 {
        return Err(LibraryError::Invalid(
            "current Resource is missing its selected revision head".into(),
        ));
    }

    for draft in super::query_vec(
        connection,
        "SELECT draft_id, resource_id, base_revision_id, base_bundle_digest, kind,
                name, description, tags_json, content, generation, updated_at, invocation_policy_json
         FROM resource_drafts",
        [],
        "query Resource draft validation",
        resource_draft_row,
    )? {
        decode_resource_draft_row(draft)?;
    }
    Ok(())
}
