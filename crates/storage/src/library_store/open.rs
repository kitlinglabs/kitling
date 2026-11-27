//! Opening authoritative and projection connections, connection policy, and library readiness checks.

use super::index_validation::validate_index_contents;
use super::migrations::{
    UPGRADE_BACKUP_FILE, foreign_key_violation, is_upgradable_schema_marker, upgrade_library,
};
use super::schema::{
    DATABASE_SCHEMA_VERSION, ensure_current_schema_marker, initialize_current_schema,
    is_current_schema_marker, read_existing_schema_version, validate_current_schema_connection,
};
use super::{
    DATABASE_FILE, DEVICE_ID_KEY, HARNESS_HOME_KEY, LIBRARY_UUID_KEY, LibraryStore, PortablePaths,
    sqlite_error,
};
use crate::LibraryError;
use domain::identifiers::DeviceId;
use domain::library::Project;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

impl LibraryStore {
    /// Returns the database file of the library rooted at `data_root`.
    #[must_use]
    pub fn database_path(data_root: impl AsRef<Path>) -> PathBuf {
        data_root.as_ref().join(DATABASE_FILE)
    }

    /// Opens or creates the library metadata database.
    ///
    /// The database is app-owned metadata. Canonical resource bundles remain ordinary files and
    /// are never copied into `SQLite`. Opening refuses a Library in which any row names a missing
    /// parent (`PRAGMA foreign_key_check`), such as one edited with foreign keys off.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::Sqlite`] when the database cannot be opened or initialized, and
    /// [`LibraryError::Invalid`] when its schema is unsupported or a foreign key is violated.
    pub fn open(data_root: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        let data_root = data_root.into();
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
        let mut connection = Connection::open(&database_path)
            .map_err(|source| sqlite_error("open library database", source))?;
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
                .map_err(|source| sqlite_error("begin library schema admission", source))?;
            let existing_schema_version = read_existing_schema_version(&transaction)?;
            match (database_existed, existing_schema_version.as_deref()) {
                (false, None) => initialize_current_schema(&transaction)?,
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
                .map_err(|source| sqlite_error("commit library schema admission", source))?;
        }

        validate_physical_schema(&connection, &database_path)?;
        check_foreign_keys(&connection)?;
        read_device_identity(&connection)?;
        read_library_uuid(&connection)?;

        Ok(Self::from_connection(data_root, connection))
    }

    /// Opens an existing library database for projection reads.
    ///
    /// This path never initializes or migrates a database. It validates the current physical
    /// schema and leaves all mutation authority with [`Self::open`] callers operating under the
    /// library write session.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the database is missing, is not a regular file, or does not
    /// use the current schema.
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
                .map_err(|source| sqlite_error("open library projection database", source))?;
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
        Ok(Self::from_connection(data_root, connection))
    }

    /// Executes a compound projection read against one deferred `SQLite` snapshot.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the transaction cannot begin or commit, or the projection
    /// operation fails.
    pub fn with_projection_snapshot<T>(
        &self,
        operation: impl FnOnce(&Self) -> Result<T, LibraryError>,
    ) -> Result<T, LibraryError> {
        self.connection
            .execute_batch("BEGIN DEFERRED TRANSACTION;")
            .map_err(|source| sqlite_error("begin library projection snapshot", source))?;
        // Rolls back on every exit that does not commit, a panic in `operation` included, so no
        // read transaction outlives the snapshot and blocks WAL checkpoints.
        let snapshot = OpenSnapshot {
            connection: &self.connection,
            committed: false,
        };
        let value = operation(self)?;
        snapshot
            .commit()
            .map_err(|source| sqlite_error("commit library projection snapshot", source))?;
        Ok(value)
    }

    /// Returns the stable local device identity used by newly authored revisions.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the persisted identity is missing or invalid.
    pub(crate) fn device_id(&self) -> Result<DeviceId, LibraryError> {
        read_device_identity(&self.connection)
    }

    /// Records this device's Harness home so revisions made portable by any writer on this
    /// device resolve User-scope paths against it. A missing home clears the record.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the record cannot be read or written.
    pub fn record_harness_home(&self, home_dir: Option<&Path>) -> Result<(), LibraryError> {
        let recorded = super::meta_get(&self.connection, HARNESS_HOME_KEY)
            .map_err(|source| sqlite_error("read the recorded Harness home", source))?;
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
            .map_err(|source| sqlite_error("record the Harness home", source))
    }

    /// The roots new revisions make native paths portable against: the recorded Harness home
    /// and the roots of `projects`.
    pub(super) fn portable_paths(
        &self,
        projects: &[Project],
    ) -> Result<PortablePaths, LibraryError> {
        let home_dir = super::meta_get(&self.connection, HARNESS_HOME_KEY)
            .map_err(|source| sqlite_error("read the recorded Harness home", source))?;
        Ok(PortablePaths::new(home_dir.map(PathBuf::from), projects))
    }

    /// Returns the stable engine identity of this library, which survives moving its directory.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the persisted identity is missing or not a UUID.
    pub fn library_id(&self) -> Result<engine::ids::LibraryId, LibraryError> {
        engine::ids::LibraryId::parse(&read_library_uuid(&self.connection)?)
            .map_err(|error| LibraryError::Invalid(error.to_string()))
    }

    /// Reports whether the database contains only its initialized schema and no library data.
    ///
    /// A new library has no durable resource, revision, or authority rows yet.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the library tables cannot be inspected.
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
            .map_err(|source| sqlite_error("inspect uninitialized library", source))?;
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
            .map_err(|source| sqlite_error("inspect Resource authority", source))
    }

    /// Validates the rebuildable Resource, revision, and draft indexes in full.
    ///
    /// Opening a Library checks its schema and foreign keys, and the authority tables rest on
    /// their constraints; this deeper check of derived rows is for tests and diagnostics. An
    /// empty database is valid for the first authoring write.
    ///
    /// # Errors
    ///
    /// Returns a storage or metadata validation error when an index is invalid.
    pub fn validate_current_schema(&mut self) -> Result<(), LibraryError> {
        self.ensure_library_ready()?;
        validate_index_contents(&self.connection)
    }

    /// Checks that the library still has the current schema marker.
    ///
    /// Reads and writes use this cheap guard; they do not re-validate the authority, which
    /// rests on the schema's constraints and foreign keys, checked when the store was opened.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the schema is not current.
    pub fn ensure_library_ready(&self) -> Result<(), LibraryError> {
        ensure_current_schema_marker(&self.connection)
    }
}

/// Fails closed when any row names a missing parent.
///
/// The connection enforces foreign keys on every write, so a violation means the file was
/// changed by a connection that had them off, such as the `sqlite3` CLI by default.
fn check_foreign_keys(connection: &Connection) -> Result<(), LibraryError> {
    match foreign_key_violation(connection)? {
        None => Ok(()),
        Some((table, parent)) => Err(LibraryError::Invalid(format!(
            "library table {table} has a row that references a missing {parent} row; recreate the library"
        ))),
    }
}

fn read_device_identity(connection: &Connection) -> Result<DeviceId, LibraryError> {
    let value = super::meta_get(connection, DEVICE_ID_KEY)
        .map_err(|source| sqlite_error("read local device identity", source))?
        .ok_or_else(|| LibraryError::Invalid("local device identity is missing".into()))?;
    DeviceId::try_new(value).map_err(|error| LibraryError::Validation(Box::new(error)))
}

fn read_library_uuid(connection: &Connection) -> Result<String, LibraryError> {
    let value = super::meta_get(connection, LIBRARY_UUID_KEY)
        .map_err(|source| sqlite_error("read library uuid", source))?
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

/// The purpose of one storage-owned `SQLite` connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectionRole {
    /// Read-write connection to the live library database.
    Authoritative,
    /// Read-only snapshot connection to the live library database.
    Projection,
}

/// Prepared statements each connection keeps: more than the distinct `prepare_cached` SQL
/// storage runs (resource pages build several variants per filter shape).
const STATEMENT_CACHE_CAPACITY: usize = 256;

/// Applies the one connection policy used by every connection storage opens.
///
/// Authoritative connections always run in WAL mode, where `synchronous = NORMAL` is
/// crash-consistent; publications additionally issue a full device barrier before commit.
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
        .map_err(|source| sqlite_error("configure library busy timeout", source))?;
    // Storage keeps far more `prepare_cached` statements in rotation than rusqlite's default
    // cache of 16 holds, and connections live long: size the cache to keep them all prepared.
    connection.set_prepared_statement_cache_capacity(STATEMENT_CACHE_CAPACITY);
    connection
        .execute_batch("PRAGMA foreign_keys = ON; PRAGMA temp_store = MEMORY;")
        .map_err(|source| sqlite_error("configure library connection", source))?;
    if role == ConnectionRole::Authoritative {
        let journal_mode = enable_write_ahead_log(connection, busy_timeout)?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(LibraryError::Invalid(format!(
                "library database could not enter WAL mode (journal mode {journal_mode})"
            )));
        }
        connection
            .execute_batch(&format!(
                "PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = {JOURNAL_SIZE_LIMIT_BYTES};"
            ))
            .map_err(|source| sqlite_error("configure library write-ahead log", source))?;
    }
    Ok(())
}

/// Switches the connection to WAL, retrying while another connection holds the database.
///
/// SQLite answers a journal-mode change with `SQLITE_BUSY` at once rather than calling the busy
/// handler, so a concurrent open (one migrating the schema, say) is waited out here, for at
/// most the connection's own busy timeout.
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
                return result
                    .map_err(|source| sqlite_error("enable library write-ahead log", source));
            }
        }
    }
}

/// Distinguishes a library written by a newer Kitling from an unknown or corrupt marker.
fn unsupported_schema_version(version: &str) -> LibraryError {
    match version.parse::<u32>() {
        Ok(found) if found > DATABASE_SCHEMA_VERSION => LibraryError::Invalid(format!(
            "library index schema version {version} was created by a newer version of Kitling; update Kitling to open this library"
        )),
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

/// Physical schemas validated by this process.
///
/// Every write session, projection, and backend lane opens its own store; the table, column,
/// index, trigger, and foreign-key checks only need to run once per library and schema per
/// process.
static VALIDATED_SCHEMAS: OnceLock<Mutex<HashSet<ValidatedSchema>>> = OnceLock::new();

/// Runs full physical schema validation unless this process already validated the same schema.
///
/// The schema marker is still checked on every open. A key that cannot be derived, or a
/// poisoned cache, falls back to validating.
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
        .map_err(|source| sqlite_error("read library schema cookie", source))?;
    Ok(Some(ValidatedSchema {
        database,
        marker: DATABASE_SCHEMA_VERSION,
        cookie,
    }))
}

/// A projection snapshot's read transaction, rolled back when dropped before it commits.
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
