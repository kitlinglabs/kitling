//! Requests waiting for the user to accept or dismiss them: permissions an agent's change asked
//! for, proposed sources, and command-line trust grants.

use super::timestamps::{row_timestamp, timestamp_ms};
use super::{LibraryError, LibraryStore, sqlite_error};
use chrono::Utc;
use domain::content_proposal::{ContentProposal, ProposedChange, ProposedPermissions};
use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior, params};
use uuid::Uuid;

impl LibraryStore {
    /// Stores a command-line trust grant as a `trust` proposal for the user to decide in the app.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the request is malformed or cannot be stored.
    pub fn propose_trust(
        &self,
        title: &str,
        request: &str,
        actor: &str,
    ) -> Result<ContentProposal, LibraryError> {
        let mut end = title.len().min(512);
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        self.persist_proposal(
            title[..end].to_owned(),
            actor,
            ProposedChange::Trust(domain::content_proposal::ProposedTrust {
                request: request.to_owned(),
            }),
        )
    }

    /// Stores an upstream source an agent or the command line proposed as a `source` proposal:
    /// its URL, reference, path, and `actor`. Nothing is fetched; the title is the source's
    /// owner/repository, never a self-declared name.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the proposal cannot be stored.
    pub fn propose_source(
        &self,
        source: &domain::upstream::ProposedSource,
        actor: &str,
    ) -> Result<ContentProposal, LibraryError> {
        self.persist_proposal(
            source.kind().short_name().chars().take(256).collect(),
            actor,
            ProposedChange::Source(source.clone()),
        )
    }

    /// Stores the permissions an agent's change to `resource_id` asked for as a `permissions`
    /// request waiting on that Resource, in place of any earlier one: one request per Resource,
    /// its newest.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the request is malformed or cannot be stored.
    pub fn request_permissions(
        &mut self,
        resource_id: &str,
        title: &str,
        actor: &str,
        permissions: ProposedPermissions,
    ) -> Result<ContentProposal, LibraryError> {
        let now = crate::utc_timestamp(Utc::now());
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin permission request", source))?;
        transaction
            .execute(
                "DELETE FROM content_proposals WHERE kind = 'permissions' AND target_id = ?1",
                params![resource_id],
            )
            .map_err(|source| sqlite_error("replace permission request", source))?;
        let request = write_proposal(
            &transaction,
            &ContentProposal {
                id: format!("proposal-{}", Uuid::new_v4()),
                target_id: Some(resource_id.to_owned()),
                base_etag: None,
                title: title.chars().take(256).collect(),
                actor: actor.to_owned(),
                change: ProposedChange::Permissions(permissions),
                created_at: now.clone(),
                updated_at: now,
            },
        )?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit permission request", source))?;
        Ok(request)
    }

    /// Removes the `permissions` requests waiting on `resource_id`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when they cannot be removed.
    pub fn drop_permission_requests(&self, resource_id: &str) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "DELETE FROM content_proposals WHERE kind = 'permissions' AND target_id = ?1",
                params![resource_id],
            )
            .map_err(|source| sqlite_error("drop permission requests", source))?;
        Ok(())
    }

    /// Stores a new proposal about no existing item.
    fn persist_proposal(
        &self,
        title: String,
        actor: &str,
        change: ProposedChange,
    ) -> Result<ContentProposal, LibraryError> {
        let now = crate::utc_timestamp(Utc::now());
        write_proposal(
            &self.connection,
            &ContentProposal {
                id: format!("proposal-{}", Uuid::new_v4()),
                target_id: None,
                base_etag: None,
                title,
                actor: actor.to_owned(),
                change,
                created_at: now.clone(),
                updated_at: now,
            },
        )
    }

    /// Lists the waiting requests, newest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the proposals cannot be read or decoded.
    pub fn content_proposals(&self, limit: usize) -> Result<Vec<ContentProposal>, LibraryError> {
        let limit = i64::try_from(limit.clamp(1, 512)).unwrap_or(512);
        self.connection
            .prepare(
                "SELECT id, target_id, base_etag, title, actor, change_json, created_at_ms,
                        updated_at_ms
                 FROM content_proposals ORDER BY updated_at_ms DESC, id LIMIT ?1",
            )
            .map_err(|source| sqlite_error("prepare content proposals", source))?
            .query_map(params![limit], proposal_from_row)
            .map_err(|source| sqlite_error("read content proposals", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode content proposals", source))
    }

    /// Reads one proposal.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the proposal does not exist or cannot be decoded.
    pub fn read_content_proposal(&self, id: &str) -> Result<ContentProposal, LibraryError> {
        read_proposal(&self.connection, id)
    }

    /// Removes a proposal without applying it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the proposal does not exist or cannot be removed.
    pub fn delete_content_proposal(&self, id: &str) -> Result<(), LibraryError> {
        let removed = self
            .connection
            .execute("DELETE FROM content_proposals WHERE id = ?1", params![id])
            .map_err(|source| sqlite_error("remove content proposal", source))?;
        if removed == 0 {
            return Err(LibraryError::NotFound(format!(
                "proposal {id} was not found"
            )));
        }
        Ok(())
    }
}

fn read_proposal(connection: &Connection, id: &str) -> Result<ContentProposal, LibraryError> {
    connection
        .query_row(
            "SELECT id, target_id, base_etag, title, actor, change_json, created_at_ms, updated_at_ms
             FROM content_proposals WHERE id = ?1",
            params![id],
            proposal_from_row,
        )
        .optional()
        .map_err(|source| sqlite_error("read content proposal", source))?
        .ok_or_else(|| LibraryError::NotFound(format!("proposal {id} was not found")))
}

/// Stores a proposal, replacing an earlier one with the same id.
fn write_proposal(
    connection: &Connection,
    proposal: &ContentProposal,
) -> Result<ContentProposal, LibraryError> {
    proposal
        .validate()
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let change = serde_json::to_string(&proposal.change)
        .map_err(|error| LibraryError::Invalid(format!("encode proposal: {error}")))?;
    connection
        .execute(
            "INSERT INTO content_proposals
                (id, kind, target_id, base_etag, title, actor, change_json, created_at_ms,
                 updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind, target_id = excluded.target_id,
                base_etag = excluded.base_etag, title = excluded.title,
                actor = excluded.actor, change_json = excluded.change_json,
                updated_at_ms = excluded.updated_at_ms",
            params![
                proposal.id,
                proposal.change.kind(),
                proposal.target_id,
                proposal.base_etag,
                proposal.title,
                proposal.actor,
                change,
                timestamp_ms(&proposal.created_at, "proposal createdAt")?,
                timestamp_ms(&proposal.updated_at, "proposal updatedAt")?
            ],
        )
        .map_err(|source| sqlite_error("store content proposal", source))?;
    read_proposal(connection, &proposal.id)
}

fn proposal_from_row(row: &Row<'_>) -> rusqlite::Result<ContentProposal> {
    let change = serde_json::from_str::<ProposedChange>(&row.get::<_, String>(5)?)
        .map_err(|error| rusqlite::Error::InvalidParameterName(error.to_string()))?;
    Ok(ContentProposal {
        id: row.get(0)?,
        target_id: row.get(1)?,
        base_etag: row.get(2)?,
        title: row.get(3)?,
        actor: row.get(4)?,
        change,
        created_at: row_timestamp(row, 6)?,
        updated_at: row_timestamp(row, 7)?,
    })
}
