//! Retention for the tables that grow without limit (and attempts no one published), and
//! reclaiming the space pruning frees.
//!
//! [`LibraryStore::maintain`] runs at most once per [`MAINTENANCE_INTERVAL_MS`], under the write
//! session (`LibraryWriteSession::maintain_storage`). It checks the file with
//! `PRAGMA quick_check`, prunes in one transaction, removes revision files left without a
//! Resource, and rebuilds the file with `VACUUM` only when more than [`RECLAIM_THRESHOLD_BYTES`]
//! are free and the check found nothing.

use super::{
    LibraryError, LibraryStore, OperationLedgerState,
    attempts::{prune_abandoned_attempts, remove_attempt_files},
    meta_get, meta_set,
    revisions::sweep_orphan_revision_files,
    sqlite_error,
};
use rusqlite::{Connection, TransactionBehavior, params};
use std::path::Path;

const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// How long Usage history is kept: activity events, usage sessions (their offers cascade with
/// them), context snapshots, and the scan state of transcript files not read for this long.
///
/// The Usage page's longest period is 90 days (`ActivityWindow::Days90`). The Library's "All
/// time" view, the "last used" line and the 366 day buckets (`MAX_ACTIVITY_DAY_BUCKETS`) read
/// further back, so 400 days keeps a full year of days plus a month of margin; "All time" means
/// the last 400 days.
pub const USAGE_HISTORY_RETENTION_MS: i64 = 400 * DAY_MS;

/// How long a finished (complete, failed or cancelled) operation stays in the ledger.
///
/// Open states are never pruned. Recovery reads finished rows as evidence
/// (`other_operations_naming_resource`), so none is pruned while any operation awaits recovery.
pub const FINISHED_OPERATION_RETENTION_MS: i64 = 90 * DAY_MS;

/// How long an attempt no one published is kept (docs/mcp-agent-ux-plan.md, 5.1).
///
/// Long enough for the user to look at what an agent tried; then it goes with its files. An
/// attempt with a child revision or named by a kept eval result stays.
pub const UNPUBLISHED_ATTEMPT_RETENTION_MS: i64 = 7 * DAY_MS;

/// The least time between two maintenance passes.
pub const MAINTENANCE_INTERVAL_MS: i64 = DAY_MS;

/// Free space in the database file above which maintenance runs `VACUUM`.
pub const RECLAIM_THRESHOLD_BYTES: i64 = 10 * 1024 * 1024;

/// The most problems one `PRAGMA quick_check` reports; one is enough to know the file is damaged.
const MAX_INTEGRITY_PROBLEMS: usize = 16;

/// When maintenance last pruned, in milliseconds since the Unix epoch.
const MAINTAINED_AT_KEY: &str = "storage_maintained_at_ms";

/// Every external-content FTS5 index. `VACUUM` may renumber the rowids these indexes point at
/// (their tables have no `INTEGER PRIMARY KEY`), so each is rebuilt after one.
const EXTERNAL_CONTENT_SEARCH_INDEXES: [&str; 4] = [
    "resource_search",
    "prompt_search",
    "context_search",
    "context_collection_search",
];

/// What one call to [`LibraryStore::maintain`] did.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StorageMaintenance {
    /// The last pass was less than [`MAINTENANCE_INTERVAL_MS`] ago.
    NotDue,
    /// An operation is running; maintenance waits for a later idle point.
    OperationsLive,
    Ran(MaintenanceReport),
}

/// The work one maintenance pass did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MaintenanceReport {
    /// Rows deleted across every pruned table, not counting cascaded offers or the rows of
    /// pruned attempts.
    pub pruned_rows: usize,
    /// Resource folders under the revisions directory removed for having no Resource.
    pub revision_folders_removed: usize,
    /// Whether the file was rebuilt with `VACUUM`.
    pub reclaimed: bool,
    /// Problems `PRAGMA quick_check` reported (each is logged); zero for a sound file.
    pub integrity_problems: usize,
}

impl LibraryStore {
    /// Checks the file's integrity, prunes history past its retention, removes revision files
    /// left without a Resource, and reclaims free space, unless the last pass was less than
    /// [`MAINTENANCE_INTERVAL_MS`] ago.
    ///
    /// Integrity problems are logged and reported, never fixed; a damaged file is not rebuilt
    /// with `VACUUM`. The caller holds the write session and has checked that no operation is
    /// live.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the check, pruning, the sweep or `VACUUM` fails; a failed
    /// prune changes nothing.
    pub(crate) fn maintain(&mut self, now_ms: i64) -> Result<StorageMaintenance, LibraryError> {
        let last = meta_get(&self.connection, MAINTAINED_AT_KEY)
            .map_err(|source| sqlite_error("read storage maintenance time", source))?
            .and_then(|value| value.parse::<i64>().ok());
        // A clock set back past the last pass makes it due rather than stalling it.
        if last.is_some_and(|last| {
            (last..last.saturating_add(MAINTENANCE_INTERVAL_MS)).contains(&now_ms)
        }) {
            return Ok(StorageMaintenance::NotDue);
        }
        let integrity_problems = integrity_problems(&self.connection)?;
        for problem in &integrity_problems {
            tracing::error!(problem = %problem, "library database failed its integrity check");
        }
        let pruned_rows = self.prune_retained_history(now_ms)?;
        let revision_folders_removed =
            sweep_orphan_revision_files(&self.data_root, &self.connection)?;
        let reclaimed =
            if integrity_problems.is_empty() && reclaim_due(free_bytes(&self.connection)?) {
                self.reclaim_space()?;
                true
            } else {
                false
            };
        Ok(StorageMaintenance::Ran(MaintenanceReport {
            pruned_rows,
            revision_folders_removed,
            reclaimed,
            integrity_problems: integrity_problems.len(),
        }))
    }

    /// Deletes every row past its retention rule in one transaction and records the pass, and
    /// returns how many rows went.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the transaction cannot be written; nothing changes then.
    pub(crate) fn prune_retained_history(&mut self, now_ms: i64) -> Result<usize, LibraryError> {
        let usage_cutoff = now_ms.saturating_sub(USAGE_HISTORY_RETENTION_MS);
        let operation_cutoff = now_ms.saturating_sub(FINISHED_OPERATION_RETENTION_MS);
        let attempt_cutoff = now_ms.saturating_sub(UNPUBLISHED_ATTEMPT_RETENTION_MS);
        let missing_paths = serde_json::to_string(&missing_verified_paths(&self.connection)?)
            .map_err(|error| LibraryError::Invalid(format!("encode missing paths: {error}")))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin retention prune", source))?;
        let mut pruned = 0_usize;
        for (context, sql) in [
            (
                "prune activity events",
                "DELETE FROM resource_activity_events WHERE observed_at_ms < ?1",
            ),
            (
                "prune usage sessions",
                "DELETE FROM usage_sessions WHERE started_at_ms < ?1",
            ),
            (
                "prune context snapshots",
                "DELETE FROM usage_context_snapshots WHERE day_start_ms < ?1",
            ),
            (
                "prune activity file scans",
                "DELETE FROM activity_observer_file_scans WHERE last_scanned_at_ms < ?1",
            ),
        ] {
            pruned += transaction
                .execute(sql, params![usage_cutoff])
                .map_err(|source| sqlite_error(context, source))?;
        }
        pruned += transaction
            .execute(
                "DELETE FROM file_verifications WHERE path IN (SELECT value FROM json_each(?1))",
                params![missing_paths],
            )
            .map_err(|source| sqlite_error("prune file verifications", source))?;
        pruned += transaction
            .execute(
                "DELETE FROM operations
                 WHERE state IN (?2, ?3, ?4) AND updated_at_ms < ?1
                   AND NOT EXISTS (SELECT 1 FROM operations WHERE state = ?5)",
                params![
                    operation_cutoff,
                    OperationLedgerState::Complete.as_wire(),
                    OperationLedgerState::Failed.as_wire(),
                    OperationLedgerState::Cancelled.as_wire(),
                    OperationLedgerState::RecoveryRequired.as_wire(),
                ],
            )
            .map_err(|source| sqlite_error("prune finished operations", source))?;
        let abandoned = prune_abandoned_attempts(&transaction, attempt_cutoff)?;
        pruned += abandoned.len();
        meta_set(&transaction, MAINTAINED_AT_KEY, &now_ms.to_string())
            .map_err(|source| sqlite_error("record storage maintenance time", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit retention prune", source))?;
        remove_attempt_files(&self.data_root, &abandoned);
        Ok(pruned)
    }

    /// Rebuilds the database file with `VACUUM`, rebuilds every external-content search index
    /// whose rowids it may have renumbered, and truncates the WAL.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::Invalid`] while a transaction is open on this connection, or a
    /// storage error when a step fails.
    pub(crate) fn reclaim_space(&mut self) -> Result<(), LibraryError> {
        if !self.connection.is_autocommit() {
            return Err(LibraryError::Invalid(
                "space is reclaimed only with no transaction open".into(),
            ));
        }
        self.connection
            .execute_batch("VACUUM")
            .map_err(|source| sqlite_error("vacuum library database", source))?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin search index rebuild", source))?;
        for index in EXTERNAL_CONTENT_SEARCH_INDEXES {
            transaction
                .execute(
                    &format!("INSERT INTO {index} ({index}) VALUES ('rebuild')"),
                    [],
                )
                .map_err(|source| sqlite_error("rebuild search index", source))?;
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit search index rebuild", source))?;
        // A reader still on an old snapshot keeps part of the WAL; the next checkpoint gets it.
        let busy: i64 = self
            .connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
            .map_err(|source| sqlite_error("checkpoint library database", source))?;
        if busy != 0 {
            tracing::debug!("WAL checkpoint after VACUUM was partial: a reader was active");
        }
        Ok(())
    }
}

/// What `PRAGMA quick_check` reports wrong with the file: nothing for a sound file.
///
/// `quick_check` scans the whole file, so it runs here rather than on every open.
fn integrity_problems(connection: &Connection) -> Result<Vec<String>, LibraryError> {
    let mut statement = connection
        .prepare(&format!("PRAGMA quick_check({MAX_INTEGRITY_PROBLEMS})"))
        .map_err(|source| sqlite_error("prepare library integrity check", source))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|source| sqlite_error("run library integrity check", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error("read library integrity check", source))?;
    Ok(rows.into_iter().filter(|row| row != "ok").collect())
}

/// Whether `free_bytes` of free pages are worth a `VACUUM`.
const fn reclaim_due(free_bytes: i64) -> bool {
    free_bytes > RECLAIM_THRESHOLD_BYTES
}

/// The bytes of the database file's free pages.
fn free_bytes(connection: &Connection) -> Result<i64, LibraryError> {
    connection
        .query_row(
            "SELECT freelist.freelist_count * size.page_size
             FROM pragma_freelist_count() AS freelist, pragma_page_size() AS size",
            [],
            |row| row.get(0),
        )
        .map_err(|source| sqlite_error("read free database pages", source))
}

/// Every verified path that no longer exists. A path that cannot be checked is kept: dropping
/// a record only costs a later rehash, but keeping one costs nothing either.
fn missing_verified_paths(connection: &Connection) -> Result<Vec<String>, LibraryError> {
    let paths = connection
        .prepare("SELECT path FROM file_verifications")
        .and_then(|mut statement| {
            statement
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read verified paths", source))?;
    Ok(paths
        .into_iter()
        .filter(|path| {
            std::fs::symlink_metadata(Path::new(path))
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_is_reclaimed_only_above_ten_megabytes_free() {
        assert!(!reclaim_due(0));
        assert!(!reclaim_due(RECLAIM_THRESHOLD_BYTES));
        assert!(reclaim_due(RECLAIM_THRESHOLD_BYTES + 1));
        assert_eq!(RECLAIM_THRESHOLD_BYTES, 10 * 1024 * 1024);
    }
}
