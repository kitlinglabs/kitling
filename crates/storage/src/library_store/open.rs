//! Opening authoritative and projection connections, connection policy, and library readiness checks.

use super::SqliteResultExt as _;
use super::index_validation::validate_index_contents;
use super::migrations::{UPGRADE_BACKUP_FILE, is_upgradable_schema_marker, upgrade_library};
use super::schema::{
    DATABASE_SCHEMA_VERSION, ensure_current_schema_marker, initialize_current_schema,
    is_current_schema_marker, read_existing_schema_version, validate_current_schema_connection,
};
use super::{
    DATABASE_FILE, DEVICE_ID_KEY, HARNESS_HOME_KEY, LIBRARY_UUID_KEY, LibraryStore, PortablePaths,
    REVISIONS_DIR,
};
use crate::LibraryError;
use crate::authoring::RESOURCES_DIR;
use domain::identifiers::DeviceId;
use domain::library::Project;
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, TransactionBehavior};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

impl LibraryStore {
    #[must_use]
    pub fn database_path(data_root: impl AsRef<Path>) -> PathBuf {
        data_root.as_ref().join(DATABASE_FILE)
    }

    /// Opens or creates the library metadata database. Refuses a Library in which a row names a
    /// missing parent, such as one edited with foreign keys off. Usage history is left to daily
    /// maintenance: it can hold a million rows, and one astray only miscounts.
    pub fn open(data_root: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        Self::open_checking(data_root.into(), ForeignKeyCheck::Always)
    }

    /// The foreign-key check runs on the Library's first open in this process, not on each
    /// write: every connection this process opens enforces foreign keys, so only an edit made
    /// outside the app could add a violation, and the next launch's first open refuses it.
    pub(crate) fn open_for_write_session(
        data_root: impl Into<PathBuf>,
    ) -> Result<Self, LibraryError> {
        Self::open_checking(data_root.into(), ForeignKeyCheck::OncePerProcess)
    }

    /// As [`Self::open_for_write_session`], the foreign-key check runs once per process.
    pub fn open_for_lane(data_root: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        Self::open_checking(data_root.into(), ForeignKeyCheck::OncePerProcess)
    }

    fn open_checking(
        data_root: PathBuf,
        foreign_key_check: ForeignKeyCheck,
    ) -> Result<Self, LibraryError> {
        let database_path = Self::database_path(&data_root);
        let database_existed = match fs::symlink_metadata(&database_path) {
            Ok(metadata) => {
                if !metadata.is_file() {
                    return Err(LibraryError::Invalid(format!(
                        "library database path is not a regular file: {}",
                        database_path.display()
                    )));
                }
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(source) => {
                return Err(LibraryError::Read {
                    path: database_path,
                    source,
                });
            }
        };
        let mut connection = Connection::open(&database_path).context("open library database")?;
        configure_connection(&connection, ConnectionRole::Authoritative)?;
        // The common current-schema open needs no write lock. Initialization re-reads the marker
        // inside one IMMEDIATE transaction so concurrent openers serialize on the SQLite writer
        // lock and exactly one of them creates the schema.
        // A Library from an earlier release is upgraded in its own IMMEDIATE transaction
        // (`migrations`), which also re-reads the marker.
        let stored_version = read_existing_schema_version(&connection)?;
        let current = is_current_schema_marker(stored_version.as_deref());
        if !current
            && stored_version
                .as_deref()
                .is_some_and(is_upgradable_schema_marker)
        {
            upgrade_library(&mut connection, &data_root.join(UPGRADE_BACKUP_FILE))?;
        } else if !current {
            let transaction = connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .context("begin library schema admission")?;
            let existing_schema_version = read_existing_schema_version(&transaction)?;
            match (database_existed, existing_schema_version.as_deref()) {
                (false, None) => initialize_current_schema(&transaction)?,
                // The database file is created before its schema commits, so a first launch
                // stopped in between leaves a file with nothing in it.
                (true, None) if holds_nothing(&transaction, &data_root)? => {
                    initialize_current_schema(&transaction)?;
                }
                (true, None) => {
                    return Err(LibraryError::Invalid(
                        "existing library database has no current schema marker; refusing to initialize a partial database".into(),
                    ));
                }
                (_, Some(version)) if is_current_schema_marker(Some(version)) => {}
                (_, Some(version)) => return Err(unsupported_schema_version(version)),
            }
            transaction
                .commit()
                .context("commit library schema admission")?;
        }

        validate_physical_schema(&connection, &database_path)?;
        // The file's identity too: a Library restored or imported over the same path is a new
        // database and is checked again.
        let checked_key = fs::canonicalize(&database_path).ok().and_then(|path| {
            use std::os::unix::fs::MetadataExt as _;
            let metadata = fs::metadata(&path).ok()?;
            Some((path, metadata.dev(), metadata.ino()))
        });
        let already_checked = foreign_key_check == ForeignKeyCheck::OncePerProcess
            && checked_key.as_ref().is_some_and(|key| {
                FOREIGN_KEYS_CHECKED
                    .lock()
                    .is_ok_and(|checked_databases| checked_databases.contains(key))
            });
        if !already_checked {
            check_foreign_keys(&connection)?;
            // The check reads every referencing table once; its pages are no use to this
            // connection's later queries, so they are not kept in its cache.
            connection
                .execute_batch("PRAGMA shrink_memory;")
                .context("release the foreign-key check's pages")?;
            if let (Some(key), Ok(mut checked_databases)) =
                (checked_key, FOREIGN_KEYS_CHECKED.lock())
            {
                checked_databases.insert(key);
            }
        }
        read_device_identity(&connection)?;
        read_library_uuid(&connection)?;
        limit_page_cache(&connection)?;

        Ok(Self::from_connection(data_root, connection))
    }

    /// Never initializes or migrates a database.
    pub fn open_projection(data_root: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        let data_root = data_root.into();
        let database_path = Self::database_path(&data_root);
        match fs::symlink_metadata(&database_path) {
            Ok(metadata) if metadata.is_file() => {}
            Ok(_) => {
                return Err(LibraryError::Invalid(format!(
                    "library database path is not a regular file: {}",
                    database_path.display()
                )));
            }
            Err(source) => {
                return Err(LibraryError::Read {
                    path: database_path,
                    source,
                });
            }
        }
        let connection =
            Connection::open_with_flags(&database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .context("open library projection database")?;
        configure_connection(&connection, ConnectionRole::Projection)?;
        match read_existing_schema_version(&connection)?.as_deref() {
            Some(version) if is_current_schema_marker(Some(version)) => {}
            Some(version) => return Err(unsupported_schema_version(version)),
            None => {
                return Err(LibraryError::Invalid(
                    "existing library database has no current schema marker; refusing to read a partial database".into(),
                ));
            }
        }
        validate_physical_schema(&connection, &database_path)?;
        read_device_identity(&connection)?;
        read_library_uuid(&connection)?;
        limit_page_cache(&connection)?;
        Ok(Self::from_connection(data_root, connection))
    }

    /// Executes a compound projection read against one deferred `SQLite` snapshot.
    pub fn with_projection_snapshot<T>(
        &self,
        operation: impl FnOnce(&Self) -> Result<T, LibraryError>,
    ) -> Result<T, LibraryError> {
        self.connection
            .execute_batch("BEGIN DEFERRED TRANSACTION;")
            .context("begin library projection snapshot")?;
        // Rolls back on every exit that does not commit, a panic in `operation` included, so no
        // read transaction outlives the snapshot and blocks WAL checkpoints.
        let snapshot = OpenSnapshot {
            connection: &self.connection,
            committed: false,
        };
        let value = operation(self)?;
        snapshot
            .commit()
            .context("commit library projection snapshot")?;
        Ok(value)
    }

    pub(crate) fn device_id(&self) -> Result<DeviceId, LibraryError> {
        read_device_identity(&self.connection)
    }

    pub fn record_harness_home(&self, home_dir: Option<&Path>) -> Result<(), LibraryError> {
        let recorded = super::meta_get(&self.connection, HARNESS_HOME_KEY)
            .context("read the recorded Harness home")?;
        let home_dir = home_dir.map(|home| home.to_string_lossy().into_owned());
        if recorded == home_dir {
            return Ok(());
        }
        home_dir
            .map_or_else(
                || {
                    self.connection
                        .execute(
                            "DELETE FROM workspace_meta WHERE key = ?1",
                            [HARNESS_HOME_KEY],
                        )
                        .map(|_| ())
                },
                |home_dir| super::meta_set(&self.connection, HARNESS_HOME_KEY, &home_dir),
            )
            .context("record the Harness home")
    }

    pub(super) fn portable_paths(
        &self,
        projects: &[Project],
    ) -> Result<PortablePaths, LibraryError> {
        let home_dir = super::meta_get(&self.connection, HARNESS_HOME_KEY)
            .context("read the recorded Harness home")?;
        Ok(PortablePaths::new(home_dir.map(PathBuf::from), projects))
    }

    pub fn library_id(&self) -> Result<engine::ids::LibraryId, LibraryError> {
        engine::ids::LibraryId::parse(&read_library_uuid(&self.connection)?)
            .map_err(|error| LibraryError::Invalid(error.to_string()))
    }

    pub fn is_uninitialized(&self) -> Result<bool, LibraryError> {
        let populated = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM resources)
                    OR EXISTS(SELECT 1 FROM resource_revisions)
                    OR EXISTS(SELECT 1 FROM context_collections)
                    OR EXISTS(SELECT 1 FROM prompts)
                    OR EXISTS(SELECT 1 FROM installation_history)
                    OR EXISTS(SELECT 1 FROM projects)
                    OR EXISTS(SELECT 1 FROM targets)",
                [],
                |row| row.get::<_, i64>(0),
            )
            .context("inspect uninitialized library")?;
        Ok(populated == 0)
    }

    pub(super) fn resource_authority_is_empty(&self) -> Result<bool, LibraryError> {
        self.connection
            .query_row(
                "SELECT NOT (EXISTS(SELECT 1 FROM resources)
                OR EXISTS(SELECT 1 FROM resource_revisions)
                OR EXISTS(SELECT 1 FROM installation_history)
                OR EXISTS(SELECT 1 FROM projects)
                OR EXISTS(SELECT 1 FROM targets))",
                [],
                |row| row.get(0),
            )
            .context("inspect Resource authority")
    }

    /// Validates the rebuildable Resource, revision, and draft indexes in full, for tests and
    /// diagnostics.
    pub fn validate_current_schema(&mut self) -> Result<(), LibraryError> {
        self.ensure_library_ready()?;
        validate_index_contents(&self.connection)
    }

    /// A cheap guard: the authority rests on the constraints checked when the store was opened.
    pub fn ensure_library_ready(&self) -> Result<(), LibraryError> {
        ensure_current_schema_marker(&self.connection)
    }
}

/// Whether the database has no table and the Library's folder no Resource or revision. An empty
/// database beside stored files has lost its rows, and starting over would orphan them.
fn holds_nothing(connection: &Connection, data_root: &Path) -> Result<bool, LibraryError> {
    let no_schema: bool = connection
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master)",
            [],
            |row| row.get(0),
        )
        .context("inspect library database tables")?;
    if !no_schema {
        return Ok(false);
    }
    for folder in [RESOURCES_DIR, REVISIONS_DIR] {
        let path = data_root.join(folder);
        match fs::read_dir(&path) {
            Ok(mut entries) => {
                if entries.next().is_some() {
                    return Ok(false);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => return Err(LibraryError::Read { path, source }),
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForeignKeyCheck {
    Always,
    OncePerProcess,
}

/// Databases whose foreign-key check passed in this process.
static FOREIGN_KEYS_CHECKED: LazyLock<Mutex<HashSet<(PathBuf, u64, u64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn check_foreign_keys(connection: &Connection) -> Result<(), LibraryError> {
    let violation = connection
        .query_row(
            "SELECT violation.\"table\", violation.parent
             FROM sqlite_master AS stored, pragma_foreign_key_check(stored.name) AS violation
             WHERE stored.type = 'table'
               AND stored.name NOT IN ('resource_activity_events', 'usage_session_offers')
             LIMIT 1",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .context("check library foreign keys")?;
    match violation {
        None => Ok(()),
        Some((table, parent)) => Err(LibraryError::Invalid(format!(
            "library table {table} has a row that references a missing {parent} row; recreate the library"
        ))),
    }
}

fn read_device_identity(connection: &Connection) -> Result<DeviceId, LibraryError> {
    let value = super::meta_get(connection, DEVICE_ID_KEY)
        .context("read local device identity")?
        .ok_or_else(|| LibraryError::Invalid("local device identity is missing".into()))?;
    DeviceId::try_new(value).map_err(|error| LibraryError::Validation(Box::new(error)))
}

fn read_library_uuid(connection: &Connection) -> Result<String, LibraryError> {
    let value = super::meta_get(connection, LIBRARY_UUID_KEY)
        .context("read library uuid")?
        .ok_or_else(|| LibraryError::Invalid("library uuid is missing".into()))?;
    uuid::Uuid::parse_str(&value)
        .map(|uuid| uuid.hyphenated().to_string())
        .map_err(|error| LibraryError::Invalid(format!("library uuid is invalid: {error}")))
}

/// How long an authoritative writer waits for another `SQLite` writer before failing.
const AUTHORITATIVE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Projection reads fail fast and retry once rather than stalling the UI behind a writer.
const PROJECTION_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(25);

/// The size, in bytes, an authoritative connection truncates the `-wal` file back to after a
/// checkpoint (about 6 MB). Without it the file stays at its largest size after a large
/// import or adoption.
const JOURNAL_SIZE_LIMIT_BYTES: u64 = 6_144_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectionRole {
    Authoritative,
    Projection,
}

const STATEMENT_CACHE_CAPACITY: usize = 256;

/// SQLite's default is 2000.
const PAGE_CACHE_KIB: u32 = 1024;

/// Authoritative connections always run in WAL mode with `synchronous = FULL`: a commit syncs
/// the write-ahead log, so the barrier a bundle transaction places after it also orders the
/// commit ahead of the removal of its recovery files. `NORMAL` leaves the log unsynced, and a
/// barrier only orders what was already synced.
///
/// A checkpoint overwrites database pages the log then stops protecting, so it empties the
/// drive's write cache between the two (`checkpoint_fullfsync`): a plain `fsync` lets the drive
/// reorder them.
pub(super) fn configure_connection(
    connection: &Connection,
    role: ConnectionRole,
) -> Result<(), LibraryError> {
    let busy_timeout = match role {
        ConnectionRole::Authoritative => AUTHORITATIVE_BUSY_TIMEOUT,
        ConnectionRole::Projection => PROJECTION_BUSY_TIMEOUT,
    };
    connection
        .busy_timeout(busy_timeout)
        .context("configure library busy timeout")?;
    // Storage keeps far more `prepare_cached` statements in rotation than rusqlite's default
    // cache of 16 holds, and connections live long: size the cache to keep them all prepared.
    connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    connection
        .set_db_config(
            rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG,
            true,
        )
        .context("configure library query planner")?;
    connection
        .execute_batch("PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY;")
        .context("configure library connection")?;
    if role == ConnectionRole::Authoritative {
        let journal_mode = enable_write_ahead_log(connection, busy_timeout)?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(LibraryError::Invalid(format!(
                "library database could not enter WAL mode (journal mode {journal_mode})"
            )));
        }
        connection
            .execute_batch(&format!(
                "PRAGMA synchronous = FULL; PRAGMA checkpoint_fullfsync = {}; \
                 PRAGMA journal_size_limit = {JOURNAL_SIZE_LIMIT_BYTES};",
                !crate::durability::relaxed_device_flush()
            ))
            .context("configure library write-ahead log")?;
    }
    Ok(())
}

/// Long-lived connections otherwise fill their cache with their largest scan. A query's working
/// set fits in 1 MiB; a miss is read from the system's file cache. Applied once the database is
/// known to be a Library, since setting it reads the file.
fn limit_page_cache(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(&format!("PRAGMA cache_size = -{PAGE_CACHE_KIB};"))
        .context("bound library page cache")
}

/// SQLite answers a journal-mode change with `SQLITE_BUSY` at once rather than calling the busy
/// handler, so a concurrent open is waited out here, for at most the connection's busy timeout.
fn enable_write_ahead_log(
    connection: &Connection,
    busy_timeout: std::time::Duration,
) -> Result<String, LibraryError> {
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(10);
    let started = std::time::Instant::now();
    loop {
        match connection.query_row("PRAGMA journal_mode = WAL", [], |row| {
            row.get::<_, String>(0)
        }) {
            Err(rusqlite::Error::SqliteFailure(error, _))
                if error.code == rusqlite::ErrorCode::DatabaseBusy
                    && started.elapsed() < busy_timeout =>
            {
                std::thread::sleep(RETRY_DELAY);
            }
            result => {
                return result.context("enable library write-ahead log");
            }
        }
    }
}

fn unsupported_schema_version(version: &str) -> LibraryError {
    match version.parse::<u32>() {
        Ok(found) if found > DATABASE_SCHEMA_VERSION => {
            LibraryError::NewerVersion { version: found }
        }
        _ => LibraryError::Invalid(format!(
            "library index schema version {version} is unsupported; recreate the library"
        )),
    }
}

/// Identifies one physical schema that this process has already validated.
///
/// `SQLite` increments the schema cookie on every DDL change, so a migration, a restore that
/// changes the schema, or external tampering produces a new key and forces revalidation.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct ValidatedSchema {
    database: PathBuf,
    marker: u32,
    cookie: i64,
}

/// Every write session, projection, and lane opens its own store; validation runs once per
/// library and schema per process.
static VALIDATED_SCHEMAS: OnceLock<Mutex<HashSet<ValidatedSchema>>> = OnceLock::new();

/// A key that cannot be derived, or a poisoned cache, falls back to validating.
fn validate_physical_schema(
    connection: &Connection,
    database_path: &Path,
) -> Result<(), LibraryError> {
    let key = validated_schema_key(connection, database_path)?;
    let cache = VALIDATED_SCHEMAS.get_or_init(|| Mutex::new(HashSet::new()));
    if let Some(key) = &key
        && cache.lock().is_ok_and(|validated| validated.contains(key))
    {
        return ensure_current_schema_marker(connection);
    }
    validate_current_schema_connection(connection)?;
    if let (Some(key), Ok(mut validated)) = (key, cache.lock()) {
        validated.insert(key);
    }
    Ok(())
}

fn validated_schema_key(
    connection: &Connection,
    database_path: &Path,
) -> Result<Option<ValidatedSchema>, LibraryError> {
    let Ok(database) = fs::canonicalize(database_path) else {
        return Ok(None);
    };
    let cookie = connection
        .query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0))
        .context("read library schema cookie")?;
    Ok(Some(ValidatedSchema {
        database,
        marker: DATABASE_SCHEMA_VERSION,
        cookie,
    }))
}

struct OpenSnapshot<'connection> {
    connection: &'connection Connection,
    committed: bool,
}

impl OpenSnapshot<'_> {
    fn commit(mut self) -> rusqlite::Result<()> {
        self.connection.execute_batch("COMMIT;")?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for OpenSnapshot<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = self.connection.execute_batch("ROLLBACK;");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_syncs_the_log_before_its_recovery_files_go()
    -> Result<(), Box<dyn std::error::Error>> {
        const FULL: i64 = 2;
        let folder = tempfile::tempdir()?;
        let connection = Connection::open(folder.path().join("library.db"))?;
        configure_connection(&connection, ConnectionRole::Authoritative)?;
        let synchronous: i64 = connection.query_row("PRAGMA synchronous", [], |row| row.get(0))?;
        assert_eq!(synchronous, FULL);
        let checkpoint_flushes: bool =
            connection.query_row("PRAGMA checkpoint_fullfsync", [], |row| row.get(0))?;
        assert_eq!(
            checkpoint_flushes,
            !crate::durability::relaxed_device_flush()
        );
        Ok(())
    }
}
