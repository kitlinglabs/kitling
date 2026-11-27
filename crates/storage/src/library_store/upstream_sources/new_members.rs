//! New members of a source: member folders a snapshot holds that the source does not follow.
//!
//! An update check records the ones it found (`upstream_check_new_members`), and the app offers
//! them with Add and Skip. Every folder this machine has answered is known
//! (`upstream_known_members`): installed or skipped at install, added, skipped when offered, or
//! already at the pin of a source imported from a Library file (recorded by its first check).
//! A known folder is never offered again, so a member the user deleted or stopped following
//! does not come back as new. Both tables are machine-local: never authority, export, or sync.

use super::{
    LibraryError, LibraryStore, UpstreamMemberRow, decode_path, encode_path, insert_members,
    sqlite_error,
};
use domain::upstream::{UpstreamPath, UpstreamPin};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use std::collections::BTreeSet;

/// Marks `paths` of `source_id` known, so they are never offered as new.
pub(super) fn mark_known<'a>(
    connection: &Connection,
    source_id: &str,
    paths: impl IntoIterator<Item = &'a Option<UpstreamPath>>,
) -> rusqlite::Result<()> {
    let mut known = connection.prepare_cached(
        "INSERT OR IGNORE INTO upstream_known_members (source_id, upstream_path)
         VALUES (?1, ?2)",
    )?;
    let mut offered = connection.prepare_cached(
        "DELETE FROM upstream_check_new_members WHERE source_id = ?1 AND upstream_path = ?2",
    )?;
    for path in paths {
        let path = encode_path(path.as_ref());
        known.execute(params![source_id, path])?;
        offered.execute(params![source_id, path])?;
    }
    Ok(())
}

/// Adds `members` to `source_id`, which must still be at `expected`, inside the publication
/// transaction: their rows, and their folders known.
pub(super) fn join(
    transaction: &Transaction<'_>,
    source_id: &str,
    expected: &UpstreamPin,
    members: &[UpstreamMemberRow],
) -> Result<(), LibraryError> {
    let unchanged = transaction
        .query_row(
            "SELECT 1 FROM upstream_sources
             WHERE source_id = ?1 AND pin_commit = ?2 AND pin_upstream_digest = ?3",
            params![
                source_id,
                expected.commit.as_str(),
                expected.upstream_digest.as_str()
            ],
            |_| Ok(()),
        )
        .optional()
        .map_err(|source| sqlite_error("read upstream pin", source))?
        .is_some();
    if !unchanged {
        return Err(LibraryError::Conflict(
            "the source changed since it was reviewed; review it again".into(),
        ));
    }
    insert_members(transaction, source_id, members)?;
    mark_known(
        transaction,
        source_id,
        members.iter().map(|member| &member.upstream_path),
    )
    .map_err(|source| sqlite_error("record known members", source))
}

/// Replaces the new members a check found for `source_id` with `paths`, leaving out the known
/// ones and those already members.
pub(super) fn write_found(
    transaction: &Transaction<'_>,
    source_id: &str,
    paths: &[Option<UpstreamPath>],
) -> rusqlite::Result<()> {
    transaction.execute(
        "DELETE FROM upstream_check_new_members WHERE source_id = ?1",
        params![source_id],
    )?;
    for path in paths {
        transaction.execute(
            "INSERT OR IGNORE INTO upstream_check_new_members (source_id, upstream_path)
             SELECT ?1, ?2 WHERE
                 NOT EXISTS (SELECT 1 FROM upstream_known_members
                             WHERE source_id = ?1 AND upstream_path = ?2)
                 AND NOT EXISTS (SELECT 1 FROM upstream_members
                                 WHERE source_id = ?1 AND upstream_path = ?2)",
            params![source_id, encode_path(path.as_ref())],
        )?;
    }
    Ok(())
}

/// The new members the last check of `source_id` found that are still unanswered, in path order.
pub(super) fn offered(
    connection: &Connection,
    source_id: &str,
) -> Result<Vec<Option<UpstreamPath>>, LibraryError> {
    let mut statement = connection
        .prepare(
            "SELECT n.upstream_path FROM upstream_check_new_members n
             WHERE n.source_id = ?1
               AND NOT EXISTS (SELECT 1 FROM upstream_known_members k
                               WHERE k.source_id = n.source_id
                                 AND k.upstream_path = n.upstream_path)
               AND NOT EXISTS (SELECT 1 FROM upstream_members m
                               WHERE m.source_id = n.source_id
                                 AND m.upstream_path = n.upstream_path)
             ORDER BY n.upstream_path",
        )
        .map_err(|source| sqlite_error("read new members", source))?;
    let paths = statement
        .query_map(params![source_id], |row| row.get::<_, String>(0))
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|source| sqlite_error("read new members", source))?;
    paths.iter().map(|path| decode_path(path)).collect()
}

impl LibraryStore {
    /// Marks the member folders `paths` of `source_id` known (an install's members, installed
    /// or skipped), so they are never offered as new. A source removed since is left alone.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn record_known_members(
        &self,
        source_id: &str,
        paths: &[Option<UpstreamPath>],
    ) -> Result<(), LibraryError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, rusqlite::TransactionBehavior::Immediate)
                .map_err(|source| sqlite_error("record known members", source))?;
        let exists = transaction
            .query_row(
                "SELECT 1 FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(|source| sqlite_error("read upstream source", source))?
            .is_some();
        if !exists {
            return Ok(());
        }
        mark_known(&transaction, source_id, paths)
            .and_then(|()| transaction.commit())
            .map_err(|source| sqlite_error("record known members", source))
    }

    /// The member folders of `source_id` this machine has answered.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error.
    pub fn known_members(
        &self,
        source_id: &str,
    ) -> Result<BTreeSet<Option<UpstreamPath>>, LibraryError> {
        let mut statement = self
            .connection
            .prepare("SELECT upstream_path FROM upstream_known_members WHERE source_id = ?1")
            .map_err(|source| sqlite_error("read known members", source))?;
        let paths = statement
            .query_map(params![source_id], |row| row.get::<_, String>(0))
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|source| sqlite_error("read known members", source))?;
        paths.iter().map(|path| decode_path(path)).collect()
    }
}
