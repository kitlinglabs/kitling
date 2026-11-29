//! Upgrading a Library created by an earlier release to [`DATABASE_SCHEMA_VERSION`].
//!
//! `schema.sql` creates a new Library at the current version. Each released version after
//! [`FIRST_RELEASED_SCHEMA_VERSION`] adds one step to [`MIGRATIONS`] that upgrades a Library from
//! the version before it, so an existing Library reaches the same schema a new one is created
//! with. Steps are never edited after they ship.
//!
//! A step runs on a connection with foreign keys off, so it can rebuild a table with SQLite's
//! create-copy-drop-rename procedure. It must:
//! - drop and recreate any trigger that would block its own writes (the immutable-history
//!   triggers on `resource_revisions`, `revision_parents` and `installation_history`);
//! - end with `INSERT INTO resource_search(resource_search) VALUES ('rebuild')` if it changes
//!   `resources`.
//!
//! Foreign keys are checked before the upgrade commits, and the schema is validated against a
//! new Library when the store opens.

use super::schema::DATABASE_SCHEMA_VERSION;
use super::{LibraryError, sqlite_error};
use rusqlite::backup::Progress;
use rusqlite::{Connection, MAIN_DB, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::Path;

/// The schema version of the first public release. A Library from before it was made by a
/// development build and is never upgraded.
pub(super) const FIRST_RELEASED_SCHEMA_VERSION: u32 = 31;

/// Upgrades a Library by one version inside the upgrade's transaction.
pub(super) type MigrationStep = fn(&Connection) -> Result<(), LibraryError>;

/// `MIGRATIONS[i]` upgrades a Library from `FIRST_RELEASED_SCHEMA_VERSION + i` to the next
/// version.
pub(super) const MIGRATIONS: &[MigrationStep] = &[add_eval_efforts_drop_session_models];

/// 31 → 32: the reasoning effort a run asked for (`eval_arm_runs.asked_effort`) and each trial
/// ran at (`eval_trials.effort`), `NULL` (the harness's default) for every earlier result; and
/// no more `usage_session_models`, since model menus list each harness's own catalog.
fn add_eval_efforts_drop_session_models(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "ALTER TABLE eval_arm_runs ADD COLUMN asked_effort TEXT CHECK (asked_effort IS NULL OR length(CAST(asked_effort AS BLOB)) BETWEEN 1 AND 32);
             ALTER TABLE eval_trials ADD COLUMN effort TEXT CHECK (effort IS NULL OR length(CAST(effort AS BLOB)) BETWEEN 1 AND 32);
             DROP TABLE usage_session_models;",
        )
        .map_err(|source| sqlite_error("add eval efforts and drop session models", source))
}

const _: () = assert!(
    MIGRATIONS.len() == (DATABASE_SCHEMA_VERSION - FIRST_RELEASED_SCHEMA_VERSION) as usize,
    "add one migration step for every schema version after the first release"
);

/// The copy of the database taken before an upgrade, next to it in the data root. Each upgrade
/// replaces the previous copy.
pub(super) const UPGRADE_BACKUP_FILE: &str = "workspace.before-upgrade.db";

/// Reports whether a stored schema marker names a released version this build can upgrade.
pub(super) fn is_upgradable_schema_marker(marker: &str) -> bool {
    marker.parse::<u32>().is_ok_and(|version| {
        (FIRST_RELEASED_SCHEMA_VERSION..DATABASE_SCHEMA_VERSION).contains(&version)
    })
}

/// Upgrades the Library to [`DATABASE_SCHEMA_VERSION`] with this build's [`MIGRATIONS`].
pub(super) fn upgrade_library(
    connection: &mut Connection,
    backup_path: &Path,
) -> Result<(), LibraryError> {
    upgrade_schema(
        connection,
        backup_path,
        FIRST_RELEASED_SCHEMA_VERSION,
        MIGRATIONS,
    )
}

/// Runs every step from the stored version to `first_version + steps.len()` in one IMMEDIATE
/// transaction, so the Library is either fully upgraded or left as it was.
///
/// The stored version is read again inside the transaction: when another process upgraded the
/// Library first, nothing runs. Before the first step, the database is copied to `backup_path`,
/// because a transaction protects against a crash, not against a step that commits the wrong
/// data.
pub(super) fn upgrade_schema(
    connection: &mut Connection,
    backup_path: &Path,
    first_version: u32,
    steps: &[MigrationStep],
) -> Result<(), LibraryError> {
    // `PRAGMA foreign_keys` is a no-op inside a transaction, so it is switched off before the
    // transaction begins and back on whatever the outcome.
    set_foreign_keys(connection, false)?;
    let outcome = run_steps(connection, backup_path, first_version, steps);
    set_foreign_keys(connection, true)?;
    outcome
}

fn run_steps(
    connection: &mut Connection,
    backup_path: &Path,
    first_version: u32,
    steps: &[MigrationStep],
) -> Result<(), LibraryError> {
    let target_version = first_version + u32::try_from(steps.len()).unwrap_or(u32::MAX);
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|source| sqlite_error("begin library upgrade", source))?;
    let stored = transaction
        .query_row(
            "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| sqlite_error("read library schema version", source))?;
    let Some(from_version) = stored
        .as_deref()
        .and_then(|value| value.parse::<u32>().ok())
    else {
        return Err(LibraryError::Invalid(format!(
            "library schema version {} cannot be upgraded",
            stored.as_deref().unwrap_or("missing")
        )));
    };
    if from_version == target_version {
        return Ok(());
    }
    if !(first_version..target_version).contains(&from_version) {
        return Err(LibraryError::Invalid(format!(
            "library schema version {from_version} cannot be upgraded to {target_version}"
        )));
    }

    back_up(&transaction, backup_path)?;

    for version in from_version..target_version {
        let index = usize::try_from(version - first_version)
            .map_err(|_| LibraryError::Invalid("library upgrade step is out of range".into()))?;
        steps[index](&transaction)?;
        transaction
            .execute(
                "UPDATE workspace_meta SET value = ?1 WHERE key = 'schema_version'",
                params![(version + 1).to_string()],
            )
            .map_err(|source| sqlite_error("record upgraded library schema version", source))?;
    }
    if let Some((table, parent)) = foreign_key_violation(&transaction)? {
        return Err(LibraryError::Invalid(format!(
            "library upgrade left a {table} row that references a missing {parent} row"
        )));
    }
    transaction
        .commit()
        .map_err(|source| sqlite_error("commit library upgrade", source))
}

/// Copies the committed database to `backup_path`.
///
/// SQLite refuses a backup from a connection with an open write transaction, so the copy is read
/// through a second, read-only connection. The upgrade's IMMEDIATE transaction has written
/// nothing yet and keeps every other writer out, so that connection sees the Library as it was
/// before the upgrade.
fn back_up(connection: &Connection, backup_path: &Path) -> Result<(), LibraryError> {
    let database_path = connection
        .path()
        .filter(|path| !path.is_empty())
        .ok_or_else(|| LibraryError::Invalid("an in-memory library cannot be upgraded".into()))?;
    Connection::open_with_flags(database_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|reader| reader.backup(MAIN_DB, backup_path, None::<fn(Progress)>))
        .map_err(|source| sqlite_error("back up library before upgrade", source))
}

fn set_foreign_keys(connection: &Connection, enabled: bool) -> Result<(), LibraryError> {
    let pragma = if enabled {
        "PRAGMA foreign_keys = ON;"
    } else {
        "PRAGMA foreign_keys = OFF;"
    };
    connection
        .execute_batch(pragma)
        .map_err(|source| sqlite_error("set library foreign keys for upgrade", source))
}

/// Returns the first row that names a missing parent, as `(table, parent table)`.
pub(super) fn foreign_key_violation(
    connection: &Connection,
) -> Result<Option<(String, String)>, LibraryError> {
    connection
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(2)?))
        })
        .optional()
        .map_err(|source| sqlite_error("check library foreign keys", source))
}
