//! Stat-keyed records of files whose bytes were hashed and matched their manifest digest.
//!
//! A record lets an unchanged file skip rehashing: it is trusted only while the file's
//! `(path, size, mtime_ns, inode)` tuple is identical to the one observed when its bytes were
//! verified. Any change to that tuple forces a full read and hash. Materialization paths never
//! consult these records.

use super::{LibraryError, sqlite_error};
use domain::digest::sha256_hex;
use rusqlite::{Connection, MAIN_DB, OptionalExtension as _, params};
use std::fs::Metadata;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};

/// Files modified this recently on a filesystem with whole-second timestamps are not recorded,
/// because a same-size rewrite within the same second would keep an identical stat tuple.
const COARSE_MTIME_SETTLE_NS: i128 = 1_000_000_000;

/// The stat identity of one file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StatKey {
    size: i64,
    mtime_ns: i64,
    inode: i64,
}

#[cfg(unix)]
fn stat_key(metadata: &Metadata) -> Option<StatKey> {
    use std::os::unix::fs::MetadataExt as _;
    let mtime_ns = i128::from(metadata.mtime())
        .checked_mul(1_000_000_000)?
        .checked_add(i128::from(metadata.mtime_nsec()))?;
    Some(StatKey {
        size: i64::try_from(metadata.len()).ok()?,
        mtime_ns: i64::try_from(mtime_ns).ok()?,
        inode: i64::try_from(metadata.ino()).ok()?,
    })
}

#[cfg(not(unix))]
const fn stat_key(_metadata: &Metadata) -> Option<StatKey> {
    None
}

/// Reports whether `path` was already verified against `digest` with its current stat tuple.
///
/// # Errors
///
/// Returns a storage error when the record table cannot be read.
pub(crate) fn is_verified(
    connection: &Connection,
    path: &Path,
    metadata: &Metadata,
    digest: &str,
) -> Result<bool, LibraryError> {
    let Some(key) = stat_key(metadata) else {
        return Ok(false);
    };
    let recorded = connection
        .prepare_cached(
            "SELECT size, mtime_ns, inode, digest FROM file_verifications WHERE path = ?1",
        )
        .and_then(|mut statement| {
            statement
                .query_row(params![path.to_string_lossy()], |row| {
                    Ok((
                        StatKey {
                            size: row.get(0)?,
                            mtime_ns: row.get(1)?,
                            inode: row.get(2)?,
                        },
                        row.get::<_, String>(3)?,
                    ))
                })
                .optional()
        })
        .map_err(|source| sqlite_error("read file verification record", source))?;
    Ok(recorded
        .is_some_and(|(recorded, recorded_digest)| recorded == key && recorded_digest == digest))
}

/// A file whose bytes matched their manifest digest, waiting to be recorded by [`record`].
#[derive(Debug)]
pub(crate) struct VerifiedFile {
    path: String,
    key: StatKey,
    digest: String,
    verified_at_ms: i64,
}

/// Hashes `bytes` and compares them with `digest`; a match is returned as the record a later
/// stat-only check can trust.
///
/// No record is returned for a file without a stat identity, or whose coarse timestamp may not
/// yet distinguish a same-second rewrite.
///
/// # Errors
///
/// Returns [`LibraryError::DigestMismatch`] when the bytes differ.
pub(crate) fn verify(
    path: &Path,
    metadata: &Metadata,
    bytes: &[u8],
    digest: &str,
) -> Result<Option<VerifiedFile>, LibraryError> {
    if sha256_hex(bytes) != digest {
        return Err(LibraryError::DigestMismatch {
            path: path.to_path_buf(),
        });
    }
    let Some(key) = stat_key(metadata) else {
        return Ok(None);
    };
    let now = chrono::Utc::now();
    let now_ns =
        i128::from(now.timestamp()) * 1_000_000_000 + i128::from(now.timestamp_subsec_nanos());
    let coarse = key.mtime_ns % 1_000_000_000 == 0;
    if coarse && now_ns - i128::from(key.mtime_ns) < COARSE_MTIME_SETTLE_NS {
        return Ok(None);
    }
    Ok(Some(VerifiedFile {
        path: path.to_string_lossy().into_owned(),
        key,
        digest: digest.to_owned(),
        verified_at_ms: now.timestamp_millis(),
    }))
}

/// Records `files` for later stat-only checks, with one prepared statement; run it inside a
/// transaction to commit them together.
///
/// Recording is best-effort: it is skipped on read-only connections, and a failed write only
/// costs a later rehash.
pub(crate) fn record(connection: &Connection, files: &[VerifiedFile]) {
    if files.is_empty() || connection.is_readonly(MAIN_DB).unwrap_or(true) {
        return;
    }
    let mut statement = match connection.prepare_cached(
        "INSERT INTO file_verifications (path, size, mtime_ns, inode, digest, verified_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(path) DO UPDATE SET
             size = excluded.size,
             mtime_ns = excluded.mtime_ns,
             inode = excluded.inode,
             digest = excluded.digest,
             verified_at_ms = excluded.verified_at_ms",
    ) {
        Ok(statement) => statement,
        Err(error) => {
            tracing::debug!(%error, "file verifications were not recorded");
            return;
        }
    };
    for file in files {
        if let Err(error) = statement.execute(params![
            file.path,
            file.key.size,
            file.key.mtime_ns,
            file.key.inode,
            file.digest,
            file.verified_at_ms,
        ]) {
            tracing::debug!(path = %file.path, %error, "file verification was not recorded");
        }
    }
}

/// Hashes `bytes`, compares them with `digest`, and records a match for later stat-only checks;
/// see [`verify`] and [`record`].
///
/// # Errors
///
/// Returns [`LibraryError::DigestMismatch`] when the bytes differ.
pub(crate) fn verify_and_record(
    connection: &Connection,
    path: &Path,
    metadata: &Metadata,
    bytes: &[u8],
    digest: &str,
) -> Result<(), LibraryError> {
    if let Some(verified) = verify(path, metadata, bytes, digest)? {
        record(connection, std::slice::from_ref(&verified));
    }
    Ok(())
}

/// The folders whose file records a Resource's removal forgets, resolved once before the
/// publication transaction begins: the lexical and the canonicalized Resources and revisions
/// roots (records are keyed by the canonicalized path).
pub(crate) struct RecordRoots {
    resources: Vec<PathBuf>,
    revisions: Vec<PathBuf>,
}

impl RecordRoots {
    pub(crate) fn of(data_root: &Path) -> Self {
        let with_resolved = |lexical: PathBuf| {
            let resolved = lexical.canonicalize().ok();
            std::iter::once(lexical).chain(resolved).collect()
        };
        Self {
            resources: with_resolved(data_root.join(crate::authoring::RESOURCES_DIR)),
            revisions: with_resolved(data_root.join(super::REVISIONS_DIR)),
        }
    }
}

/// Removes the records of every canonical and pinned revision file of the Resources that
/// `retained_ids` omits, and returns those Resources' ids.
///
/// Called inside the publication transaction that removes those Resources, so a record never
/// outlives the index row of the bundle it describes. Both the lexical and the resolved roots
/// in `roots` are pruned.
///
/// # Errors
///
/// Returns a storage error when the removed Resources or their records cannot be read or
/// deleted.
pub(crate) fn forget_removed_resources(
    connection: &Connection,
    roots: &RecordRoots,
    retained_ids: &[&str],
) -> Result<Vec<String>, LibraryError> {
    let retained_ids = serde_json::to_string(retained_ids).map_err(|source| {
        LibraryError::Invalid(format!("could not encode retained resource ids: {source}"))
    })?;
    let removed = connection
        .prepare_cached(
            "SELECT id FROM resources WHERE id NOT IN (SELECT value FROM json_each(?1))",
        )
        .and_then(|mut statement| {
            statement
                .query_map(params![retained_ids], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read removed Resources", source))?;
    if removed.is_empty() {
        return Ok(removed);
    }
    // A range over the primary key: every path under a root (the root and its separator) sorts
    // at or after that prefix and before the root followed by the character after the separator.
    let mut statement = connection
        .prepare_cached("DELETE FROM file_verifications WHERE path >= ?1 AND path < ?2")
        .map_err(|source| sqlite_error("remove file verification records", source))?;
    let after_separator = char::from_u32(u32::from(MAIN_SEPARATOR) + 1).ok_or_else(|| {
        LibraryError::Invalid("the path separator has no successor character".into())
    })?;
    for resource_id in &removed {
        let canonical_roots = roots.resources.iter().map(|resources_root| {
            resources_root
                .join(resource_id)
                .join(crate::authoring::CANONICAL_DIR)
        });
        let revision_roots = roots
            .revisions
            .iter()
            .map(|revisions_root| revisions_root.join(resource_id));
        for root in canonical_roots.chain(revision_roots) {
            let root = root.to_string_lossy();
            let start = format!("{root}{MAIN_SEPARATOR}");
            let end = format!("{root}{after_separator}");
            statement
                .execute(params![start, end])
                .map_err(|source| sqlite_error("remove file verification records", source))?;
        }
    }
    Ok(removed)
}

impl super::LibraryStore {
    /// Verifies every canonical file of `resources` without keeping their bytes, rehashing only
    /// files whose stat tuple changed since they last matched, and records the files it hashed
    /// in one transaction (best-effort, like [`record`]).
    ///
    /// # Errors
    ///
    /// Returns what `verify_resource_files_cached` returns for any file that does not verify.
    pub(crate) fn verify_resource_files_cached<'a>(
        &self,
        resources: impl IntoIterator<Item = &'a domain::resource::Resource>,
    ) -> Result<(), LibraryError> {
        let mut verified = Vec::new();
        for resource in resources {
            crate::verify_resource_files_cached(
                &self.data_root,
                resource,
                &self.connection,
                &mut verified,
            )?;
        }
        if verified.is_empty() {
            return Ok(());
        }
        match rusqlite::Transaction::new_unchecked(
            &self.connection,
            rusqlite::TransactionBehavior::Immediate,
        ) {
            Ok(transaction) => {
                record(&transaction, &verified);
                if let Err(error) = transaction.commit() {
                    tracing::debug!(%error, "file verifications were not recorded");
                }
            }
            Err(error) => tracing::debug!(%error, "file verifications were not recorded"),
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::library_store::LibraryStore;
    use rusqlite::OpenFlags;
    use std::fs::{self, File};
    use std::os::unix::fs::MetadataExt as _;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};
    use tempfile::tempdir;

    const CONTENT: &[u8] = b"verified bytes";

    fn record_count(connection: &Connection) -> rusqlite::Result<i64> {
        connection.query_row("SELECT COUNT(*) FROM file_verifications", [], |row| {
            row.get(0)
        })
    }

    fn write_with_mtime(path: &Path, bytes: &[u8], mtime: SystemTime) -> std::io::Result<()> {
        fs::write(path, bytes)?;
        File::options().write(true).open(path)?.set_modified(mtime)
    }

    #[test]
    fn an_inode_only_change_forces_a_rehash() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let store = LibraryStore::open(root.path())?;
        let path = root.path().join("file.md");
        let mtime = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
        write_with_mtime(&path, CONTENT, mtime)?;
        let digest = sha256_hex(CONTENT);
        let before = fs::metadata(&path)?;
        verify_and_record(&store.connection, &path, &before, CONTENT, &digest)?;
        assert!(is_verified(&store.connection, &path, &before, &digest)?);

        // An atomic replacement with the same size and mtime changes only the inode.
        let replacement = root.path().join("replacement.md");
        write_with_mtime(&replacement, b"forged!! bytes", mtime)?;
        fs::rename(&replacement, &path)?;
        let after = fs::metadata(&path)?;
        assert_eq!(
            (after.len(), after.mtime(), after.mtime_nsec()),
            (before.len(), before.mtime(), before.mtime_nsec())
        );
        assert_ne!(after.ino(), before.ino());
        assert!(!is_verified(&store.connection, &path, &after, &digest)?);
        Ok(())
    }

    #[test]
    fn a_coarse_mtime_is_recorded_only_once_it_has_settled()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let store = LibraryStore::open(root.path())?;
        let digest = sha256_hex(CONTENT);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();

        let fresh = root.path().join("fresh.md");
        write_with_mtime(&fresh, CONTENT, UNIX_EPOCH + Duration::from_secs(now))?;
        let metadata = fs::metadata(&fresh)?;
        verify_and_record(&store.connection, &fresh, &metadata, CONTENT, &digest)?;
        assert!(!is_verified(&store.connection, &fresh, &metadata, &digest)?);

        let settled = root.path().join("settled.md");
        write_with_mtime(&settled, CONTENT, UNIX_EPOCH + Duration::from_secs(now - 2))?;
        let metadata = fs::metadata(&settled)?;
        verify_and_record(&store.connection, &settled, &metadata, CONTENT, &digest)?;
        assert!(is_verified(
            &store.connection,
            &settled,
            &metadata,
            &digest
        )?);
        Ok(())
    }

    #[test]
    fn a_read_only_connection_verifies_without_recording() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = tempdir()?;
        let store = LibraryStore::open(root.path())?;
        let reader = Connection::open_with_flags(
            LibraryStore::database_path(root.path()),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let path = root.path().join("file.md");
        write_with_mtime(&path, CONTENT, UNIX_EPOCH + Duration::new(1_700_000_000, 1))?;
        let metadata = fs::metadata(&path)?;

        verify_and_record(&reader, &path, &metadata, CONTENT, &sha256_hex(CONTENT))?;
        assert_eq!(record_count(&store.connection)?, 0);
        assert!(matches!(
            verify_and_record(
                &reader,
                &path,
                &metadata,
                b"other bytes",
                &sha256_hex(CONTENT)
            ),
            Err(LibraryError::DigestMismatch { .. })
        ));
        Ok(())
    }
}
