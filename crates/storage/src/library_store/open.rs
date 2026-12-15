//! Opening authoritative and projection connections, connection policy, and library readiness checks.

use super::SqliteResultExt as _;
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
};
use crate::LibraryError;
use domain::identifiers::DeviceId;
use domain::library::Project;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, OnceLock};

impl LibraryStore {
    #[must_use]
    pub fn database_path(data_root: impl AsRef<Path>) -> PathBuf {
        data_root.as_ref().join(DATABASE_FILE)
    }

    /// Opens or creates the library metadata database.
    ///
    /// The database is app-owned metadata. Canonical resource bundles remain ordinary files and
    /// are never copied into `SQLite`. Opening refuses a Library in which any row names a missing
    /// parent (`PRAGMA foreign_key_check`), such as one edited with foreign keys off.
    pub fn open(data_root: impl Into<PathBuf>) -> Result<Self, LibraryError> {
        Self::open_checking(data_root.into(), ForeignKeyCheck::Always)
    }

    /// [`Self::open`] for an authoring write session, which opens the Library again for every
    /// write: the full foreign-key check, a scan of every reference in the Library, runs on the
    /// first open of the Library in this process and not again on each write. Every connection
    /// this process opens enforces foreign keys, so only an edit made outside the app could add
    /// a violation, and the next launch's first open refuses it.
    pub(crate) fn open_for_write_session(
        data_root: impl Into<PathBuf>,
    ) -> Result<Self, LibraryError> {
        Self::open_checking(data_root.into(), ForeignKeyCheck::OncePerProcess)
    }

    /// [`Self::open`] for one of the app's long-lived lane connections: as
    /// [`Self::open_for_write_session`], the full foreign-key check runs on the Library's first
    /// open in this process, not once more for every lane.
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

    /// Opens an existing library database for projection reads.
    ///
    /// This path never initializes or migrates a database. It validates the current physical
    /// schema and leaves all mutation authority with [`Self::open`] callers operating under the
    /// library write session.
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

    /// Reports whether the database contains only its initialized schema and no library data.
    ///
    /// A new library has no durable resource, revision, or authority rows yet.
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

    /// Validates the rebuildable Resource, revision, and draft indexes in full.
    ///
    /// Opening a Library checks its schema and foreign keys, and the authority tables rest on
    /// their constraints; this deeper check of derived rows is for tests and diagnostics. An
    /// empty database is valid for the first authoring write.
    pub fn validate_current_schema(&mut self) -> Result<(), LibraryError> {
        self.ensure_library_ready()?;
        validate_index_contents(&self.connection)
    }

    /// Checks that the library still has the current schema marker.
    ///
    /// Reads and writes use this cheap guard; they do not re-validate the authority, which
    /// rests on the schema's constraints and foreign keys, checked when the store was opened.
    pub fn ensure_library_ready(&self) -> Result<(), LibraryError> {
        ensure_current_schema_marker(&self.connection)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ForeignKeyCheck {
    Always,
    OncePerProcess,
}

/// Databases whose full foreign-key check passed in this process.
static FOREIGN_KEYS_CHECKED: LazyLock<Mutex<HashSet<(PathBuf, u64, u64)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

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

/// The purpose of one storage-owned `SQLite` connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectionRole {
    Authoritative,
    Projection,
}

const STATEMENT_CACHE_CAPACITY: usize = 256;

/// Each connection's page cache bound, in KiB (SQLite's default is 2000).
const PAGE_CACHE_KIB: u32 = 1024;

/// Applies the one connection policy used by every connection storage opens.
///
/// Authoritative connections always run in WAL mode, where `synchronous = NORMAL` is
/// crash-consistent; publications additionally order their files with a barrier before commit.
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
                "PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = {JOURNAL_SIZE_LIMIT_BYTES};"
            ))
            .context("configure library write-ahead log")?;
    }
    Ok(())
}

/// Bounds an opened Library connection's page cache.
///
/// The app keeps several connections open for its lifetime, and each fills its page cache with
/// whatever its largest scan read. A query's working set (index interior pages and the rows of
/// one page of results) fits in 1 MiB; a miss is read from the system's file cache. Applied once
/// the database is known to be a Library, since setting it reads the file.
fn limit_page_cache(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(&format!("PRAGMA cache_size = -{PAGE_CACHE_KIB};"))
        .context("bound library page cache")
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
