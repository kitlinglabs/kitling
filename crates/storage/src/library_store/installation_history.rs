//! Installation history: the append-only `installation_history` log.
//!
//! Entries are only ever appended; the newest has the largest `seq`. At most
//! [`MAX_HISTORY_ROWS`] are kept, and only that cap deletes. Entries outlive their Resource and
//! Target, so the table has no foreign keys.

use super::timestamps::{timestamp_ms, timestamp_text};
use super::{LibraryStore, MAX_HISTORY_ROWS, sqlite_error, sqlite_integer};
use crate::LibraryError;
use domain::{installation::ChangeKind, library::HistoryEntry};
use rusqlite::{Connection, Transaction, params};
use std::collections::HashSet;

impl LibraryStore {
    /// The bounded installation history, newest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the history rows cannot be read or decoded.
    pub fn history(&self) -> Result<Vec<HistoryEntry>, LibraryError> {
        read_history(&self.connection)
    }
}

pub(super) fn read_history(connection: &Connection) -> Result<Vec<HistoryEntry>, LibraryError> {
    let limit = sqlite_integer(MAX_HISTORY_ROWS, "history limit")?;
    let mut statement = connection
        .prepare_cached(
            "SELECT id, resource_id, target_id, action, path, recorded_at_ms, summary
             FROM installation_history
             ORDER BY seq DESC
             LIMIT ?1",
        )
        .map_err(|source| sqlite_error("prepare history read", source))?;
    let rows = statement
        .query_map(params![limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        })
        .map_err(|source| sqlite_error("query history read", source))?;
    rows.map(|row| {
        let (id, resource_id, target_id, action, path, recorded_at_ms, summary) =
            row.map_err(|source| sqlite_error("read history row", source))?;
        let action = ChangeKind::from_wire(&action).ok_or_else(|| {
            LibraryError::Invalid(format!("history entry {id} has unknown action {action}"))
        })?;
        Ok(HistoryEntry {
            id,
            resource_id,
            target_id,
            action,
            path,
            timestamp: timestamp_text(recorded_at_ms)?,
            summary,
        })
    })
    .collect()
}

/// Appends `entry` as the newest entry and drops what falls past the cap.
pub(super) fn append_history(
    transaction: &Transaction<'_>,
    entry: &HistoryEntry,
) -> Result<(), LibraryError> {
    insert_entry(transaction, entry)?;
    apply_cap(transaction)
}

/// Appends the entries of a snapshot's newest-first `history` that are not stored yet.
///
/// New entries must all come before the stored ones: history is appended to, never edited, so a
/// snapshot that puts a new entry after a stored one is refused. Stored entries the snapshot
/// leaves out are kept; only the cap deletes.
pub(super) fn publish_history(
    transaction: &Transaction<'_>,
    history: &[HistoryEntry],
) -> Result<(), LibraryError> {
    let stored = stored_ids(transaction)?;
    let new_count = history
        .iter()
        .take_while(|entry| !stored.contains(&entry.id))
        .count();
    if let Some(misplaced) = history[new_count..]
        .iter()
        .find(|entry| !stored.contains(&entry.id))
    {
        return Err(LibraryError::Invalid(format!(
            "history entry {} is not newer than the stored history",
            misplaced.id
        )));
    }
    if new_count == 0 {
        return Ok(());
    }
    // Oldest first, so the newest entry gets the largest `seq`.
    for entry in history[..new_count].iter().rev() {
        insert_entry(transaction, entry)?;
    }
    apply_cap(transaction)
}

fn stored_ids(connection: &Connection) -> Result<HashSet<String>, LibraryError> {
    let mut statement = connection
        .prepare_cached("SELECT id FROM installation_history")
        .map_err(|source| sqlite_error("prepare stored history ids", source))?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|source| sqlite_error("query stored history ids", source))?
        .collect::<Result<HashSet<_>, _>>()
        .map_err(|source| sqlite_error("read stored history ids", source))?;
    Ok(ids)
}

fn insert_entry(transaction: &Transaction<'_>, entry: &HistoryEntry) -> Result<(), LibraryError> {
    let recorded_at_ms = timestamp_ms(&entry.timestamp, "history timestamp")?;
    transaction
        .prepare_cached(
            "INSERT INTO installation_history
             (id, resource_id, target_id, action, path, recorded_at_ms, summary)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .and_then(|mut statement| {
            statement.execute(params![
                entry.id,
                entry.resource_id,
                entry.target_id,
                entry.action.wire_value(),
                entry.path,
                recorded_at_ms,
                entry.summary,
            ])
        })
        .map_err(|source| sqlite_error("append installation history", source))?;
    Ok(())
}

fn apply_cap(transaction: &Transaction<'_>) -> Result<(), LibraryError> {
    let kept = sqlite_integer(MAX_HISTORY_ROWS, "history cap")?;
    transaction
        .prepare_cached(
            "DELETE FROM installation_history
             WHERE seq <= (SELECT seq FROM installation_history
                           ORDER BY seq DESC LIMIT 1 OFFSET ?1)",
        )
        .and_then(|mut statement| statement.execute(params![kept]))
        .map_err(|source| sqlite_error("cap installation history", source))?;
    Ok(())
}
