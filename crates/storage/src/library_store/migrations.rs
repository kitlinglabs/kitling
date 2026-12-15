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
use super::{LibraryError, SqliteResultExt as _, sqlite_error};
use rusqlite::backup::Progress;
use rusqlite::{Connection, MAIN_DB, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::path::Path;

/// The schema version of the first public release. A Library from before it was made by a
/// development build and is never upgraded.
pub(super) const FIRST_RELEASED_SCHEMA_VERSION: u32 = 31;

pub(super) type MigrationStep = fn(&Connection) -> Result<(), LibraryError>;

pub(super) const MIGRATIONS: &[MigrationStep] = &[
    upgrade_31_to_32,
    upgrade_32_to_33,
    upgrade_33_to_34,
    upgrade_34_to_35,
    upgrade_35_to_36,
    upgrade_36_to_37,
    upgrade_37_to_38,
];

/// 31 → 32. Drops `usage_session_models` (model menus list each harness's own catalog; only
/// development builds had it). Discards old eval results: `eval_runs`, `eval_arm_runs` and
/// `eval_trials` are recreated empty, since 32 keys results on columns (`delivered_digest`,
/// `kind`, `case_digest`) older rows can't honestly fill, and results are machine-local and
/// disposable; their transcript files are removed by the next transcript sweep, which deletes
/// every file no trial names. Rebuilds `upstream_member_updates`, keeping its rows, for the new
/// `paused` values. Adds `resource_off`.
fn upgrade_31_to_32(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "DROP TABLE IF EXISTS usage_session_models;

             DROP TABLE eval_trials;
             DROP TABLE eval_arm_runs;
             DROP TABLE eval_runs;

             CREATE TABLE eval_runs (
                 run_id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(run_id AS BLOB)) BETWEEN 1 AND 64),
                 resource_id TEXT NOT NULL,
                 started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
                 finished_at_ms INTEGER NOT NULL CHECK (finished_at_ms >= started_at_ms),
                 trigger TEXT NOT NULL CHECK (trigger IN ('manual', 'on-save', 'before-update', 'agent')),
                 status TEXT NOT NULL CHECK (status IN ('running', 'done', 'cancelled', 'failed', 'interrupted')),
                 started_by TEXT CHECK (started_by IS NULL OR length(CAST(started_by AS BLOB)) BETWEEN 1 AND 256),
                 planned_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(planned_json AS BLOB)) <= 2097152),
                 reused_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(reused_json AS BLOB)) <= 2097152),
                 FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
             ) STRICT;

             CREATE INDEX eval_runs_resource_idx ON eval_runs (resource_id, started_at_ms);

             CREATE TABLE eval_arm_runs (
                 run_id TEXT NOT NULL,
                 arm TEXT NOT NULL CHECK (length(CAST(arm AS BLOB)) BETWEEN 1 AND 128),
                 harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
                 model TEXT NOT NULL CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
                 harness_version TEXT NOT NULL CHECK (length(CAST(harness_version AS BLOB)) BETWEEN 1 AND 64),
                 suite_digest TEXT NOT NULL CHECK (length(CAST(suite_digest AS BLOB)) = 71),
                 delivered_digest TEXT NOT NULL CHECK (length(CAST(delivered_digest AS BLOB)) = 71),
                 asked_model TEXT CHECK (asked_model IS NULL OR length(CAST(asked_model AS BLOB)) BETWEEN 1 AND 256),
                 asked_effort TEXT CHECK (asked_effort IS NULL OR length(CAST(asked_effort AS BLOB)) BETWEEN 1 AND 32),
                 PRIMARY KEY (run_id, arm, harness),
                 FOREIGN KEY (run_id) REFERENCES eval_runs(run_id) ON DELETE CASCADE
             ) STRICT, WITHOUT ROWID;

             CREATE INDEX eval_arm_runs_delivered_idx ON eval_arm_runs (harness, delivered_digest);

             CREATE TABLE eval_trials (
                 run_id TEXT NOT NULL,
                 arm TEXT NOT NULL,
                 harness TEXT NOT NULL,
                 case_id TEXT NOT NULL CHECK (length(CAST(case_id AS BLOB)) BETWEEN 1 AND 96),
                 trial_no INTEGER NOT NULL CHECK (trial_no >= 1),
                 outcome TEXT NOT NULL CHECK (outcome IN ('pass', 'fail', 'infrastructure')),
                 outcome_json TEXT NOT NULL CHECK (length(CAST(outcome_json AS BLOB)) <= 65536),
                 input_tokens INTEGER CHECK (input_tokens IS NULL OR input_tokens >= 0),
                 output_tokens INTEGER CHECK (output_tokens IS NULL OR output_tokens >= 0),
                 commands INTEGER NOT NULL CHECK (commands >= 0),
                 duration_ms INTEGER NOT NULL CHECK (duration_ms >= 0),
                 transcript_file TEXT CHECK (transcript_file IS NULL OR length(CAST(transcript_file AS BLOB)) BETWEEN 1 AND 256),
                 transcript_bytes INTEGER NOT NULL DEFAULT 0 CHECK (transcript_bytes >= 0),
                 steps_json TEXT NOT NULL DEFAULT '[]' CHECK (length(CAST(steps_json AS BLOB)) <= 65536),
                 kind TEXT NOT NULL CHECK (kind IN ('should-load', 'should-not-load', 'task')),
                 case_digest TEXT NOT NULL CHECK (length(CAST(case_digest AS BLOB)) = 71),
                 model TEXT CHECK (model IS NULL OR length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
                 judge_model TEXT CHECK (judge_model IS NULL OR length(CAST(judge_model AS BLOB)) BETWEEN 1 AND 256),
                 effort TEXT CHECK (effort IS NULL OR length(CAST(effort AS BLOB)) BETWEEN 1 AND 32),
                 PRIMARY KEY (run_id, arm, harness, case_id, trial_no),
                 FOREIGN KEY (run_id, arm, harness) REFERENCES eval_arm_runs(run_id, arm, harness)
                     ON DELETE CASCADE
             ) STRICT, WITHOUT ROWID;

             CREATE INDEX eval_trials_transcript_idx ON eval_trials (transcript_file)
                 WHERE transcript_file IS NOT NULL;

             CREATE INDEX eval_trials_case_idx ON eval_trials (harness, case_digest);

             ALTER TABLE upstream_member_updates RENAME TO upstream_member_updates_31;

             CREATE TABLE upstream_member_updates (
                 resource_id TEXT PRIMARY KEY NOT NULL,
                 paused TEXT CHECK (paused IS NULL OR paused IN ('went_back', 'chosen', 'checking', 'regressed', 'unfinished', 'too_close')),
                 held_digest TEXT CHECK (held_digest IS NULL OR length(CAST(held_digest AS BLOB)) BETWEEN 1 AND 128),
                 resumed_digest TEXT
                     CHECK (resumed_digest IS NULL OR length(CAST(resumed_digest AS BLOB)) BETWEEN 1 AND 128),
                 CHECK (paused IS NOT NULL OR held_digest IS NOT NULL OR resumed_digest IS NOT NULL),
                 FOREIGN KEY (resource_id) REFERENCES upstream_members(resource_id) ON DELETE CASCADE
             ) STRICT;

             INSERT INTO upstream_member_updates (resource_id, paused, held_digest, resumed_digest)
                 SELECT resource_id, paused, held_digest, resumed_digest FROM upstream_member_updates_31;

             DROP TABLE upstream_member_updates_31;

             CREATE TABLE resource_off (
                 resource_id TEXT PRIMARY KEY NOT NULL
                     CHECK (length(CAST(resource_id AS BLOB)) BETWEEN 1 AND 128),
                 FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
             ) STRICT, WITHOUT ROWID;",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 31 to 32", source))
}

fn upgrade_32_to_33(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "CREATE TABLE harness_plugin_adoptions (
                 harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
                 plugin_id TEXT NOT NULL CHECK (length(CAST(plugin_id AS BLOB)) BETWEEN 3 AND 257),
                 repository TEXT NOT NULL CHECK (length(CAST(repository AS BLOB)) BETWEEN 1 AND 1024),
                 source_id TEXT,
                 harness_commit TEXT
                     CHECK (harness_commit IS NULL OR length(CAST(harness_commit AS BLOB)) IN (40, 64)),
                 present INTEGER NOT NULL CHECK (present IN (0, 1)),
                 PRIMARY KEY (harness, plugin_id),
                 FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE SET NULL
             ) STRICT, WITHOUT ROWID;

             CREATE INDEX harness_plugin_adoptions_source_idx
                 ON harness_plugin_adoptions (source_id);",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 32 to 33", source))
}

fn upgrade_33_to_34(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "CREATE TABLE saved_copy_revisions (
                 revision_id TEXT PRIMARY KEY NOT NULL,
                 resource_id TEXT NOT NULL,
                 harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
                 created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
                 FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE,
                 FOREIGN KEY (revision_id, resource_id)
                     REFERENCES resource_revisions(revision_id, resource_id) ON DELETE CASCADE
             ) STRICT, WITHOUT ROWID;

             CREATE INDEX saved_copy_revisions_resource_idx
                 ON saved_copy_revisions (resource_id, created_at_ms);

             CREATE TRIGGER resource_heads_saved_copy_insert
                 BEFORE INSERT ON resource_heads
                 WHEN EXISTS (SELECT 1 FROM saved_copy_revisions WHERE revision_id = NEW.revision_id)
                 BEGIN SELECT RAISE(ABORT, 'a saved copy revision cannot be the head'); END;

             CREATE TRIGGER resource_heads_saved_copy_update
                 BEFORE UPDATE ON resource_heads
                 WHEN EXISTS (SELECT 1 FROM saved_copy_revisions WHERE revision_id = NEW.revision_id)
                 BEGIN SELECT RAISE(ABORT, 'a saved copy revision cannot be the head'); END;",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 33 to 34", source))
}

fn upgrade_34_to_35(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "INSERT OR IGNORE INTO file_approvals
                 (resource_id, path, file_digest, kind, approved_at_ms)
             SELECT d.resource_id, d.path, d.file_digest, d.kind, d.declined_at_ms
             FROM file_declines AS d
             JOIN upstream_members AS m ON m.resource_id = d.resource_id
             JOIN upstream_sources AS s ON s.source_id = m.source_id
             JOIN harness_plugin_adoptions AS a
               ON a.source_id = m.source_id AND a.present = 1
             WHERE d.kind = 'permissions'
               AND d.declined_at_ms <= MAX(
                   s.added_at_ms,
                   COALESCE(
                       (SELECT MAX(r.created_at_ms)
                        FROM resource_revisions AS r
                        WHERE r.resource_id = d.resource_id),
                       s.added_at_ms
                   )
               ) + 5000;

             DELETE FROM file_declines
             WHERE kind = 'permissions'
               AND EXISTS (
                   SELECT 1
                   FROM upstream_members AS m
                   JOIN upstream_sources AS s ON s.source_id = m.source_id
                   JOIN harness_plugin_adoptions AS a
                     ON a.source_id = m.source_id AND a.present = 1
                   WHERE m.resource_id = file_declines.resource_id
                     AND file_declines.declined_at_ms <= MAX(
                         s.added_at_ms,
                         COALESCE(
                             (SELECT MAX(r.created_at_ms)
                              FROM resource_revisions AS r
                              WHERE r.resource_id = file_declines.resource_id),
                             s.added_at_ms
                         )
                     ) + 5000
               );",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 34 to 35", source))
}

fn upgrade_35_to_36(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "CREATE TABLE project_plugin_adoptions (
                 harness TEXT NOT NULL CHECK (length(CAST(harness AS BLOB)) BETWEEN 1 AND 512),
                 plugin_id TEXT NOT NULL CHECK (length(CAST(plugin_id AS BLOB)) BETWEEN 3 AND 257),
                 project_id TEXT NOT NULL CHECK (length(CAST(project_id AS BLOB)) BETWEEN 1 AND 128),
                 repository TEXT NOT NULL CHECK (length(CAST(repository AS BLOB)) BETWEEN 1 AND 1024),
                 source_id TEXT,
                 harness_commit TEXT
                     CHECK (harness_commit IS NULL OR length(CAST(harness_commit AS BLOB)) IN (40, 64)),
                 present INTEGER NOT NULL CHECK (present IN (0, 1)),
                 PRIMARY KEY (harness, plugin_id, project_id),
                 FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE,
                 FOREIGN KEY (source_id) REFERENCES upstream_sources(source_id) ON DELETE SET NULL
             ) STRICT, WITHOUT ROWID;

             CREATE INDEX project_plugin_adoptions_source_idx
                 ON project_plugin_adoptions (source_id);
             CREATE INDEX project_plugin_adoptions_project_idx
                 ON project_plugin_adoptions (project_id);",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 35 to 36", source))
}

/// 36 → 37. Adds `resources.slug`, filled from each row's payload and kept by two triggers, so
/// Library pages stop parsing every payload for it.
fn upgrade_36_to_37(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "ALTER TABLE resources ADD COLUMN slug TEXT;
             UPDATE resources SET slug = json_extract(payload_json, '$.slug');

             CREATE TRIGGER resources_slug_insert
                 AFTER INSERT ON resources
                 BEGIN
                     UPDATE resources SET slug = json_extract(NEW.payload_json, '$.slug') WHERE id = NEW.id;
             END;

             CREATE TRIGGER resources_slug_update
                 AFTER UPDATE OF payload_json ON resources
                 WHEN OLD.payload_json IS NOT NEW.payload_json
                 BEGIN
                     UPDATE resources SET slug = json_extract(NEW.payload_json, '$.slug') WHERE id = NEW.id;
             END;

             INSERT INTO resource_search(resource_search) VALUES ('rebuild');",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 36 to 37", source))
}

/// 37 → 38. Adds `delivery_in_sync`, empty: the next automatic delivery pass plans every Target
/// once and fills it.
fn upgrade_37_to_38(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "CREATE TABLE delivery_in_sync (
                 resource_id TEXT NOT NULL,
                 target_id TEXT NOT NULL CHECK (length(CAST(target_id AS BLOB)) BETWEEN 1 AND 512),
                 inputs_digest TEXT NOT NULL CHECK (length(CAST(inputs_digest AS BLOB)) = 64),
                 PRIMARY KEY (resource_id, target_id),
                 FOREIGN KEY (resource_id) REFERENCES resources(id) ON DELETE CASCADE
             ) STRICT, WITHOUT ROWID;",
        )
        .map_err(|source| sqlite_error("upgrade the Library from version 37 to 38", source))
}

const _: () = assert!(
    MIGRATIONS.len() == (DATABASE_SCHEMA_VERSION - FIRST_RELEASED_SCHEMA_VERSION) as usize,
    "add one migration step for every schema version after the first release"
);

pub(super) const UPGRADE_BACKUP_FILE: &str = "workspace.before-upgrade.db";

/// Reports whether a stored schema marker names a released version this build can upgrade.
pub(super) fn is_upgradable_schema_marker(marker: &str) -> bool {
    marker.parse::<u32>().is_ok_and(|version| {
        (FIRST_RELEASED_SCHEMA_VERSION..DATABASE_SCHEMA_VERSION).contains(&version)
    })
}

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
        .context("begin library upgrade")?;
    let stored = transaction
        .query_row(
            "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .context("read library schema version")?;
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
            .context("record upgraded library schema version")?;
    }
    if let Some((table, parent)) = foreign_key_violation(&transaction)? {
        return Err(LibraryError::Invalid(format!(
            "library upgrade left a {table} row that references a missing {parent} row"
        )));
    }
    transaction.commit().context("commit library upgrade")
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
        .context("back up library before upgrade")
}

fn set_foreign_keys(connection: &Connection, enabled: bool) -> Result<(), LibraryError> {
    let pragma = if enabled {
        "PRAGMA foreign_keys = ON;"
    } else {
        "PRAGMA foreign_keys = OFF;"
    };
    connection
        .execute_batch(pragma)
        .context("set library foreign keys for upgrade")
}

pub(super) fn foreign_key_violation(
    connection: &Connection,
) -> Result<Option<(String, String)>, LibraryError> {
    connection
        .query_row("PRAGMA foreign_key_check", [], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(2)?))
        })
        .optional()
        .context("check library foreign keys")
}
