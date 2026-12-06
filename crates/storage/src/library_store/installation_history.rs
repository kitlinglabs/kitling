//! Installation history: the append-only `installation_history` log.
//!
//! Entries are only ever appended; the newest has the largest `seq`. At most
//! [`MAX_HISTORY_ROWS`] are kept, and only that cap deletes. Entries outlive their Resource and
//! Target, so the table has no foreign keys.

use super::timestamps::{timestamp_ms, timestamp_text};
use super::{LibraryStore, MAX_HISTORY_ROWS, SqliteResultExt as _, query_vec, sqlite_integer};
use crate::LibraryError;
use domain::{installation::ChangeKind, library::HistoryEntry};
use rusqlite::{Connection, Transaction, params};
use std::collections::HashSet;

impl LibraryStore {
    pub fn history(&self) -> Result<Vec<HistoryEntry>, LibraryError> {
        read_history(&self.connection)
    }
}

pub(super) fn read_history(connection: &Connection) -> Result<Vec<HistoryEntry>, LibraryError> {
    let limit = sqlite_integer(MAX_HISTORY_ROWS, "history limit")?;
    query_vec(
        connection,
        "SELECT id, resource_id, target_id, action, path, recorded_at_ms, summary
         FROM installation_history
         ORDER BY seq DESC
         LIMIT ?1",
        params![limit],
        "query history read",
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        },
    )?
    .into_iter()
    .map(
        |(id, resource_id, target_id, action, path, recorded_at_ms, summary)| {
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
        },
    )
    .collect()
}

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
    Ok(query_vec(
        connection,
        "SELECT id FROM installation_history",
        [],
        "query stored history ids",
        |row| row.get::<_, String>(0),
    )?
    .into_iter()
    .collect())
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
        .context("append installation history")?;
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
        .context("cap installation history")?;
    Ok(())
}
