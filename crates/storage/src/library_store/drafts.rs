//! Generation-gated resource draft persistence.

use super::{LibraryStore, sqlite_error};
use crate::LibraryError;
use domain::{
    draft::{ResourceDraft, ResourceDraftWriteOutcome},
    identifiers::{BundleDigest, DraftGeneration, DraftId, ResourceId, RevisionId},
    resource::ResourceKind,
};
use rusqlite::OptionalExtension as _;
use rusqlite::{Row, Transaction, TransactionBehavior, params};

impl LibraryStore {
    /// Reads the most recently updated recoverable draft for one Resource.
    ///
    /// Multiple editor identities may retain drafts for the same Resource. Recovery selects the
    /// newest timestamp deterministically, then uses generation and draft identity as tie-breaks.
    ///
    /// # Errors
    ///
    /// Returns a storage or validation error when the row cannot be queried or decoded safely.
    pub fn read_resource_draft(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<ResourceDraft>, LibraryError> {
        let row = self
            .connection
            .query_row(
                "SELECT draft_id, resource_id, base_revision_id, base_bundle_digest, kind,
                        name, description, tags_json, content, generation, updated_at, invocation_policy_json
                 FROM resource_drafts
                 WHERE resource_id = ?1
                 ORDER BY updated_at DESC, generation DESC, draft_id DESC
                 LIMIT 1",
                params![resource_id.as_str()],
                resource_draft_row,
            )
            .optional()
            .map_err(|source| sqlite_error("read Resource draft", source))?;
        row.map(decode_resource_draft_row).transpose()
    }

    /// Persists a generated Resource draft snapshot without allowing an older completion to
    /// replace newer bytes.
    ///
    /// Equal generations are idempotent: the durable snapshot is left unchanged and reported as
    /// already current. Only a strictly newer generation replaces an existing row.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Resource is missing or the transaction cannot commit.
    pub fn persist_resource_draft(
        &mut self,
        draft: &ResourceDraft,
    ) -> Result<ResourceDraftWriteOutcome, LibraryError> {
        let tags_json = serde_json::to_string(draft.tags()).map_err(|source| {
            LibraryError::Invalid(format!("could not encode Resource draft tags: {source}"))
        })?;
        let attempted_generation = draft.generation();
        let attempted_generation_i64 = i64::try_from(attempted_generation.value())
            .map_err(|_| LibraryError::Invalid("Resource draft generation is invalid".into()))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin Resource draft upsert", source))?;
        let persisted_identity = transaction
            .query_row(
                "SELECT resource_id, generation FROM resource_drafts WHERE draft_id = ?1",
                params![draft.draft_id().as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()
            .map_err(|source| sqlite_error("read persisted Resource draft generation", source))?
            .map(|(resource_id, generation)| {
                draft_generation_from_i64(generation).map(|generation| (resource_id, generation))
            })
            .transpose()?;
        if let Some((persisted_resource_id, persisted_generation)) = persisted_identity {
            if persisted_resource_id != draft.resource_id().as_str() {
                return Err(LibraryError::Invalid(format!(
                    "Resource draft {} cannot change its Resource identity",
                    draft.draft_id()
                )));
            }
            if attempted_generation < persisted_generation {
                transaction.commit().map_err(|source| {
                    sqlite_error("commit stale Resource draft observation", source)
                })?;
                return Ok(ResourceDraftWriteOutcome::IgnoredStale {
                    attempted_generation,
                    persisted_generation,
                });
            }
            if attempted_generation == persisted_generation {
                transaction.commit().map_err(|source| {
                    sqlite_error("commit current Resource draft observation", source)
                })?;
                return Ok(ResourceDraftWriteOutcome::AlreadyCurrent {
                    generation: persisted_generation,
                });
            }
            let changed =
                replace_resource_draft(&transaction, draft, &tags_json, attempted_generation_i64)?;
            if changed != 1 {
                return Err(LibraryError::Invalid(format!(
                    "Resource draft {} disappeared during its transaction",
                    draft.draft_id()
                )));
            }
        } else {
            insert_resource_draft(&transaction, draft, &tags_json, attempted_generation_i64)?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit Resource draft upsert", source))?;
        Ok(ResourceDraftWriteOutcome::Persisted {
            generation: attempted_generation,
        })
    }

    /// Idempotently clears one editor draft by its stable identity.
    ///
    /// # Errors
    ///
    /// Returns a storage error when `SQLite` cannot execute the deletion.
    pub fn clear_resource_draft(&mut self, draft_id: &DraftId) -> Result<bool, LibraryError> {
        self.connection
            .execute(
                "DELETE FROM resource_drafts WHERE draft_id = ?1",
                params![draft_id.as_str()],
            )
            .map(|deleted| deleted != 0)
            .map_err(|source| sqlite_error("clear Resource draft", source))
    }
}

pub(super) struct ResourceDraftRow {
    draft_id: String,
    resource_id: String,
    base_revision_id: Option<String>,
    base_bundle_digest: String,
    kind: String,
    name: String,
    description: String,
    tags_json: String,
    content: String,
    invocation_policy_json: Option<String>,
    generation: i64,
    updated_at: String,
}

pub(super) fn resource_draft_row(row: &Row<'_>) -> rusqlite::Result<ResourceDraftRow> {
    Ok(ResourceDraftRow {
        draft_id: row.get(0)?,
        resource_id: row.get(1)?,
        base_revision_id: row.get(2)?,
        base_bundle_digest: row.get(3)?,
        kind: row.get(4)?,
        name: row.get(5)?,
        description: row.get(6)?,
        tags_json: row.get(7)?,
        content: row.get(8)?,
        generation: row.get(9)?,
        updated_at: row.get(10)?,
        invocation_policy_json: row.get(11)?,
    })
}

pub(super) fn decode_resource_draft_row(
    row: ResourceDraftRow,
) -> Result<ResourceDraft, LibraryError> {
    let draft_id = DraftId::try_new(row.draft_id)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let resource_id = ResourceId::try_new(row.resource_id)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let base_revision_id = row
        .base_revision_id
        .map(RevisionId::try_new)
        .transpose()
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let base_bundle_digest = BundleDigest::try_new(row.base_bundle_digest)
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let kind = ResourceKind::from_wire(&row.kind).ok_or_else(|| {
        LibraryError::Invalid(format!("Resource draft kind {} is invalid", row.kind))
    })?;
    let tags = serde_json::from_str::<Vec<String>>(&row.tags_json).map_err(|source| {
        LibraryError::Invalid(format!("Resource draft tags are invalid: {source}"))
    })?;
    let draft = ResourceDraft::try_new(
        draft_id,
        resource_id,
        base_revision_id,
        base_bundle_digest,
        kind,
        row.name,
        row.description,
        tags,
        row.content,
        draft_generation_from_i64(row.generation)?,
        row.updated_at,
    )
    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    match row.invocation_policy_json {
        Some(policy) => serde_json::from_str(&policy)
            .map(|policy| draft.with_invocation_policy(policy))
            .map_err(|source| {
                LibraryError::Invalid(format!(
                    "Resource draft invocation policy is invalid: {source}"
                ))
            }),
        None => Ok(draft),
    }
}

fn draft_invocation_policy_json(draft: &ResourceDraft) -> Result<Option<String>, LibraryError> {
    draft
        .invocation_policy()
        .map(|policy| serde_json::to_string(&policy))
        .transpose()
        .map_err(|source| {
            LibraryError::Invalid(format!(
                "Resource draft invocation policy is invalid: {source}"
            ))
        })
}

fn replace_resource_draft(
    transaction: &Transaction<'_>,
    draft: &ResourceDraft,
    tags_json: &str,
    generation: i64,
) -> Result<usize, LibraryError> {
    transaction
        .execute(
            "UPDATE resource_drafts
             SET resource_id = ?1, base_revision_id = ?2, base_bundle_digest = ?3,
                 kind = ?4, name = ?5, description = ?6, tags_json = ?7, content = ?8,
                 generation = ?9, updated_at = ?10, invocation_policy_json = ?12
             WHERE draft_id = ?11",
            params![
                draft.resource_id().as_str(),
                draft.base_revision_id().map(RevisionId::as_str),
                draft.base_bundle_digest().as_str(),
                draft.kind().wire_value(),
                draft.name(),
                draft.description(),
                tags_json,
                draft.content(),
                generation,
                draft.updated_at(),
                draft.draft_id().as_str(),
                draft_invocation_policy_json(draft)?,
            ],
        )
        .map_err(|source| sqlite_error("replace Resource draft", source))
}

fn insert_resource_draft(
    transaction: &Transaction<'_>,
    draft: &ResourceDraft,
    tags_json: &str,
    generation: i64,
) -> Result<(), LibraryError> {
    transaction
        .execute(
            "INSERT INTO resource_drafts
             (draft_id, resource_id, base_revision_id, base_bundle_digest, kind, name,
              description, tags_json, content, generation, updated_at, invocation_policy_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                draft.draft_id().as_str(),
                draft.resource_id().as_str(),
                draft.base_revision_id().map(RevisionId::as_str),
                draft.base_bundle_digest().as_str(),
                draft.kind().wire_value(),
                draft.name(),
                draft.description(),
                tags_json,
                draft.content(),
                generation,
                draft.updated_at(),
                draft_invocation_policy_json(draft)?,
            ],
        )
        .map(|_| ())
        .map_err(|source| sqlite_error("insert Resource draft", source))
}

fn draft_generation_from_i64(value: i64) -> Result<DraftGeneration, LibraryError> {
    let value = u64::try_from(value)
        .map_err(|_| LibraryError::Invalid("Resource draft generation is negative".into()))?;
    DraftGeneration::try_new(value).map_err(|error| LibraryError::Validation(Box::new(error)))
}
