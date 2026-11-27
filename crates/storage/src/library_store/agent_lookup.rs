//! Agent-facing lookups: selector resolution, draft listings, and create idempotency keys.
//!
//! Idempotency keys live in `workspace_meta` under [`CREATE_IDEMPOTENCY_PREFIX`], so the feature
//! needs no schema change. Each value records the created Resource and a digest of the request
//! payload, so a reused key with a different payload is detectable.

use super::drafts::{decode_resource_draft_row, resource_draft_row};
use super::{LibraryStore, sqlite_error};
use crate::LibraryError;
use domain::{
    draft::ResourceDraft, identifiers::ResourceId, lineage::AuthoredDigest, resource::ResourceKind,
};
use rusqlite::params;

/// `workspace_meta` key prefix for create idempotency records.
const CREATE_IDEMPOTENCY_PREFIX: &str = "create-idempotency:";

/// One indexed Resource matched by a selector, with its selected head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedResourceRow {
    pub resource_id: String,
    pub name: String,
    pub slug: String,
    pub bundle_digest: String,
    pub updated_at: String,
    pub head_revision_id: String,
    /// What the head's authored fields hash to, the state an agent's etag names.
    pub authored_digest: AuthoredDigest,
}

/// A previously recorded create for one idempotency key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateIdempotencyRecord {
    pub resource_id: String,
    pub request_digest: String,
}

impl LibraryStore {
    /// Resolves `value` against one kind: exact id first, then exact slug, then a
    /// case-insensitive name. Returns every match of the first tier that matches, at most `limit`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the index cannot be queried.
    pub fn resolve_resources(
        &self,
        kind: ResourceKind,
        value: &str,
        limit: usize,
    ) -> Result<Vec<ResolvedResourceRow>, LibraryError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        for predicate in [
            "resource.id = ?2",
            "json_extract(resource.payload_json, '$.slug') = ?2",
            "lower(resource.name) = lower(?2)",
        ] {
            let sql = format!(
                "SELECT resource.id, resource.name,
                        json_extract(resource.payload_json, '$.slug'),
                        json_extract(resource.payload_json, '$.bundleDigest'),
                        json_extract(resource.payload_json, '$.updatedAt'),
                        head.revision_id, resource.payload_json
                 FROM resources AS resource
                 JOIN resource_heads AS head ON head.resource_id = resource.id
                 WHERE resource.kind = ?1 AND {predicate}
                 ORDER BY resource.id
                 LIMIT ?3"
            );
            let mut statement = self
                .connection
                .prepare(&sql)
                .map_err(|source| sqlite_error("prepare resource resolution", source))?;
            let rows = statement
                .query_map(params![kind.wire_value(), value, limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                    ))
                })
                .map_err(|source| sqlite_error("query resource resolution", source))?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|source| sqlite_error("decode resource resolution", source))?
                .into_iter()
                .map(
                    |(
                        resource_id,
                        name,
                        slug,
                        bundle_digest,
                        updated_at,
                        head_revision_id,
                        payload,
                    )| {
                        let resource =
                            Self::decode_resource_payload(&resource_id, payload.as_deref())?
                                .ok_or_else(|| {
                                    LibraryError::Invalid(format!(
                                        "indexed resource {resource_id} has no payload"
                                    ))
                                })?;
                        Ok(ResolvedResourceRow {
                            authored_digest: AuthoredDigest::of(&resource),
                            resource_id,
                            name,
                            slug,
                            bundle_digest,
                            updated_at,
                            head_revision_id,
                        })
                    },
                )
                .collect::<Result<Vec<_>, LibraryError>>()?;
            if !rows.is_empty() {
                return Ok(rows);
            }
        }
        Ok(Vec::new())
    }

    /// Lists recoverable drafts newest first, optionally for one Resource.
    ///
    /// # Errors
    ///
    /// Returns a storage or validation error when rows cannot be queried or decoded safely.
    pub fn resource_drafts(
        &self,
        resource_id: Option<&ResourceId>,
        limit: usize,
    ) -> Result<Vec<ResourceDraft>, LibraryError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut statement = self
            .connection
            .prepare(
                "SELECT draft_id, resource_id, base_revision_id, base_bundle_digest, kind,
                        name, description, tags_json, content, generation, updated_at,
                        invocation_policy_json
                 FROM resource_drafts
                 WHERE ?1 IS NULL OR resource_id = ?1
                 ORDER BY updated_at DESC, generation DESC, draft_id DESC
                 LIMIT ?2",
            )
            .map_err(|source| sqlite_error("prepare Resource draft listing", source))?;
        let rows = statement
            .query_map(
                params![resource_id.map(ResourceId::as_str), limit],
                resource_draft_row,
            )
            .map_err(|source| sqlite_error("query Resource draft listing", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode Resource draft listing", source))?;
        rows.into_iter().map(decode_resource_draft_row).collect()
    }

    /// Reads the create recorded for one idempotency key.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the record cannot be read or decoded.
    pub fn create_idempotency_record(
        &self,
        key: &str,
    ) -> Result<Option<CreateIdempotencyRecord>, LibraryError> {
        let value = super::meta_get(
            &self.connection,
            &format!("{CREATE_IDEMPOTENCY_PREFIX}{key}"),
        )
        .map_err(|source| sqlite_error("read create idempotency key", source))?;
        value
            .map(|value| {
                let decoded: serde_json::Value = serde_json::from_str(&value).map_err(|_| {
                    LibraryError::Invalid("create idempotency record is not valid JSON".into())
                })?;
                let field = |name: &str| {
                    decoded
                        .get(name)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            LibraryError::Invalid(format!(
                                "create idempotency record is missing {name}"
                            ))
                        })
                };
                Ok(CreateIdempotencyRecord {
                    resource_id: field("resourceId")?,
                    request_digest: field("requestDigest")?,
                })
            })
            .transpose()
    }
}

/// The `workspace_meta` row recording the Resource created for one idempotency key, written in
/// the create's own publication transaction so a committed create always has its key.
pub(crate) fn create_idempotency_meta(
    key: &str,
    record: &CreateIdempotencyRecord,
) -> (String, String) {
    let value = serde_json::json!({
        "resourceId": record.resource_id,
        "requestDigest": record.request_digest,
    })
    .to_string();
    (format!("{CREATE_IDEMPOTENCY_PREFIX}{key}"), value)
}
