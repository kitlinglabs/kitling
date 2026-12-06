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
};
use crate::library_store::SqliteResultExt as _;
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
        .context("read upstream pin")?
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
    .context("record known members")
}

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

pub(super) fn offered(
    connection: &Connection,
    source_id: &str,
) -> Result<Vec<Option<UpstreamPath>>, LibraryError> {
    let paths = crate::library_store::query_vec(
        connection,
        "SELECT n.upstream_path FROM upstream_check_new_members n
         WHERE n.source_id = ?1
           AND NOT EXISTS (SELECT 1 FROM upstream_known_members k
                           WHERE k.source_id = n.source_id
                             AND k.upstream_path = n.upstream_path)
           AND NOT EXISTS (SELECT 1 FROM upstream_members m
                           WHERE m.source_id = n.source_id
                             AND m.upstream_path = n.upstream_path)
         ORDER BY n.upstream_path",
        params![source_id],
        "read new members",
        |row| row.get::<_, String>(0),
    )?;
    paths.iter().map(|path| decode_path(path)).collect()
}

impl LibraryStore {
    /// Marks the member folders `paths` of `source_id` known (an install's members, installed
    /// or skipped), so they are never offered as new. A source removed since is left alone.
    pub fn record_known_members(
        &self,
        source_id: &str,
        paths: &[Option<UpstreamPath>],
    ) -> Result<(), LibraryError> {
        let transaction =
            Transaction::new_unchecked(&self.connection, rusqlite::TransactionBehavior::Immediate)
                .context("record known members")?;
        let exists = transaction
            .query_row(
                "SELECT 1 FROM upstream_sources WHERE source_id = ?1",
                params![source_id],
                |_| Ok(()),
            )
            .optional()
            .context("read upstream source")?
            .is_some();
        if !exists {
            return Ok(());
        }
        mark_known(&transaction, source_id, paths)
            .and_then(|()| transaction.commit())
            .context("record known members")
    }

    pub fn known_members(
        &self,
        source_id: &str,
    ) -> Result<BTreeSet<Option<UpstreamPath>>, LibraryError> {
        let paths = crate::library_store::query_vec(
            &self.connection,
            "SELECT upstream_path FROM upstream_known_members WHERE source_id = ?1",
            params![source_id],
            "read known members",
            |row| row.get::<_, String>(0),
        )?;
        paths.iter().map(|path| decode_path(path)).collect()
    }
}
