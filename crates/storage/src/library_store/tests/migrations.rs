//! Upgrading a Library from an earlier release, and the release fixtures.

use super::super::migrations::{
    FIRST_RELEASED_SCHEMA_VERSION, MigrationStep, UPGRADE_BACKUP_FILE, is_upgradable_schema_marker,
    upgrade_library, upgrade_schema,
};
use super::*;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn current_library(root: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    drop(LibraryStore::open(root)?);
    Ok(Connection::open(root.join(DATABASE_FILE))?)
}

fn stored_version(connection: &Connection) -> rusqlite::Result<String> {
    connection.query_row(
        "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
        [],
        |row| row.get(0),
    )
}

fn table_exists(connection: &Connection, table: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![table],
        |row| row.get(0),
    )
}

fn foreign_keys_enabled(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row("PRAGMA foreign_keys", [], |row| row.get(0))
}

fn create_probe(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch("CREATE TABLE upgrade_probe (step INTEGER NOT NULL) STRICT;")
        .context("test step")
}

fn record_second_step(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch("INSERT INTO upgrade_probe (step) VALUES (2);")
        .context("test step")
}

fn failing_step(_: &Connection) -> Result<(), LibraryError> {
    Err(LibraryError::Invalid("test step failed".into()))
}

fn orphan_trust(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "INSERT INTO project_trust (project_id, trusted_at_ms) VALUES ('missing', 1);",
        )
        .context("test step")
}

fn rebuild_projects(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute_batch(
            "CREATE TABLE projects_rebuilt (
                 id TEXT PRIMARY KEY NOT NULL CHECK (length(CAST(id AS BLOB)) BETWEEN 1 AND 128),
                 name TEXT NOT NULL CHECK (length(CAST(name AS BLOB)) BETWEEN 1 AND 512),
                 path TEXT NOT NULL UNIQUE CHECK (length(CAST(path AS BLOB)) BETWEEN 1 AND 4096),
                 position INTEGER NOT NULL UNIQUE CHECK (position >= 0)
             ) STRICT, WITHOUT ROWID;
             INSERT INTO projects_rebuilt SELECT id, name, path, position FROM projects;
             DROP TABLE projects;
             ALTER TABLE projects_rebuilt RENAME TO projects;",
        )
        .context("test step")
}

#[test]
fn only_released_versions_older_than_this_build_are_upgradable() {
    let current = DATABASE_SCHEMA_VERSION.to_string();
    let pre_release = (FIRST_RELEASED_SCHEMA_VERSION - 1).to_string();
    let newer = (DATABASE_SCHEMA_VERSION + 1).to_string();
    for marker in [
        current.as_str(),
        pre_release.as_str(),
        newer.as_str(),
        "corrupt",
        "",
    ] {
        assert!(
            !is_upgradable_schema_marker(marker),
            "{marker} must not be upgradable"
        );
    }
}

#[test]
fn upgrade_runs_every_step_in_order_and_records_each_version() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;
    let backup = root.path().join(UPGRADE_BACKUP_FILE);
    let steps: [MigrationStep; 2] = [create_probe, record_second_step];

    upgrade_schema(&mut connection, &backup, DATABASE_SCHEMA_VERSION, &steps)?;

    assert_eq!(
        stored_version(&connection)?,
        (DATABASE_SCHEMA_VERSION + 2).to_string()
    );
    let recorded: i64 =
        connection.query_row("SELECT step FROM upgrade_probe", [], |row| row.get(0))?;
    assert_eq!(recorded, 2);
    assert!(foreign_keys_enabled(&connection)?);

    let backup_connection = Connection::open(&backup)?;
    assert_eq!(
        stored_version(&backup_connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    assert!(!table_exists(&backup_connection, "upgrade_probe")?);
    Ok(())
}

#[test]
fn upgrade_resumes_from_the_stored_version() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;
    create_probe(&connection).map_err(|error| error.to_string())?;
    connection.execute(
        "UPDATE workspace_meta SET value = ?1 WHERE key = 'schema_version'",
        params![(DATABASE_SCHEMA_VERSION + 1).to_string()],
    )?;
    let steps: [MigrationStep; 2] = [create_probe, record_second_step];

    upgrade_schema(
        &mut connection,
        &root.path().join(UPGRADE_BACKUP_FILE),
        DATABASE_SCHEMA_VERSION,
        &steps,
    )?;

    assert_eq!(
        stored_version(&connection)?,
        (DATABASE_SCHEMA_VERSION + 2).to_string()
    );
    Ok(())
}

#[test]
fn a_library_already_at_the_target_version_is_left_alone() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;
    let backup = root.path().join(UPGRADE_BACKUP_FILE);

    upgrade_schema(&mut connection, &backup, DATABASE_SCHEMA_VERSION, &[])?;

    assert_eq!(
        stored_version(&connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    assert!(!backup.exists());
    Ok(())
}

#[test]
fn a_failing_step_leaves_the_library_as_it_was() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;
    let steps: [MigrationStep; 2] = [create_probe, failing_step];

    let Err(error) = upgrade_schema(
        &mut connection,
        &root.path().join(UPGRADE_BACKUP_FILE),
        DATABASE_SCHEMA_VERSION,
        &steps,
    ) else {
        return Err("a failing step must fail the upgrade".into());
    };

    assert!(matches!(error, LibraryError::Invalid(message) if message == "test step failed"));
    assert_eq!(
        stored_version(&connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    assert!(!table_exists(&connection, "upgrade_probe")?);
    assert!(foreign_keys_enabled(&connection)?);
    LibraryStore::open(root.path())?;
    Ok(())
}

#[test]
fn an_upgrade_that_breaks_a_foreign_key_is_rolled_back() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;

    let Err(error) = upgrade_schema(
        &mut connection,
        &root.path().join(UPGRADE_BACKUP_FILE),
        DATABASE_SCHEMA_VERSION,
        &[orphan_trust],
    ) else {
        return Err("a foreign-key violation must fail the upgrade".into());
    };

    assert!(matches!(
        error,
        LibraryError::Invalid(message)
            if message.contains("project_trust") && message.contains("projects")
    ));
    assert_eq!(
        stored_version(&connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    let rows: i64 =
        connection.query_row("SELECT COUNT(*) FROM project_trust", [], |row| row.get(0))?;
    assert_eq!(rows, 0);
    Ok(())
}

/// SQLite's create-copy-drop-rename rebuild of a parent table keeps its children's rows, because
/// the upgrade runs with foreign keys off; with them on, dropping `projects` would cascade.
#[test]
fn a_step_can_rebuild_a_parent_table_without_cascading() -> TestResult {
    let root = tempdir()?;
    let mut connection = current_library(root.path())?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;
         INSERT INTO projects (id, name, path, position) VALUES ('p1', 'Project', '/p1', 0);
         INSERT INTO project_trust (project_id, trusted_at_ms) VALUES ('p1', 1);",
    )?;

    upgrade_schema(
        &mut connection,
        &root.path().join(UPGRADE_BACKUP_FILE),
        DATABASE_SCHEMA_VERSION,
        &[rebuild_projects],
    )?;

    let trusted: i64 =
        connection.query_row("SELECT COUNT(*) FROM project_trust", [], |row| row.get(0))?;
    assert_eq!(trusted, 1);
    let new_root = tempdir()?;
    assert_eq!(
        schema_shape(&connection)?,
        schema_shape(&current_library(new_root.path())?)?
    );
    Ok(())
}

/// The structure of a Library's schema, compared between an upgraded Library and a new one.
///
/// It reads SQLite's own descriptions (`pragma_table_list`, `pragma_table_xinfo`,
/// `pragma_index_list`, `pragma_foreign_key_list`) rather than `CREATE TABLE` text, which
/// `ALTER TABLE` rewrites. Column order is ignored, since `ADD COLUMN` appends. Index and
/// trigger text is compared with whitespace collapsed. CHECK constraints are not compared.
fn schema_shape(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    let collect = |sql: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = connection.prepare(sql)?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect()
    };
    let mut shape = collect(
        "SELECT 'table ' || name || ' strict=' || strict || ' without_rowid=' || wr
         FROM pragma_table_list
         WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )?;
    shape.extend(collect(
        "SELECT 'column ' || list.name || '.' || col.name || ' ' || col.type
                || ' notnull=' || col.\"notnull\" || ' default=' || ifnull(col.dflt_value, '-')
                || ' pk=' || col.pk || ' hidden=' || col.hidden
         FROM pragma_table_list AS list, pragma_table_xinfo(list.name) AS col
         WHERE list.schema = 'main' AND list.type IN ('table', 'virtual')
           AND list.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )?);
    shape.extend(collect(
        "SELECT 'index ' || list.name || ' on ' || idx.name || ' unique=' || idx.\"unique\"
                || ' origin=' || idx.origin || ' partial=' || idx.partial
                || ' columns=' || (SELECT group_concat(ifnull(info.name, '<expr>'), ',')
                                   FROM pragma_index_info(idx.name) AS info)
         FROM pragma_table_list AS list, pragma_index_list(list.name) AS idx
         WHERE list.schema = 'main' AND list.type = 'table'
           AND list.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )?);
    shape.extend(collect(
        "SELECT 'foreign key ' || list.name || '.' || fk.\"from\" || ' -> ' || fk.\"table\"
                || '.' || ifnull(fk.\"to\", '-') || ' update=' || fk.on_update
                || ' delete=' || fk.on_delete
         FROM pragma_table_list AS list, pragma_foreign_key_list(list.name) AS fk
         WHERE list.schema = 'main' AND list.type = 'table'
           AND list.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )?);
    shape.extend(
        collect(
            "SELECT type || ' ' || name || ' ' || sql FROM sqlite_master
             WHERE type IN ('index', 'trigger', 'view') AND sql IS NOT NULL",
        )?
        .into_iter()
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" ")),
    );
    shape.sort();
    Ok(shape)
}

#[test]
fn schema_shape_detects_a_difference_from_a_new_library() -> TestResult {
    let (new_root, changed_root) = (tempdir()?, tempdir()?);
    let new = current_library(new_root.path())?;
    let changed = current_library(changed_root.path())?;
    assert_eq!(schema_shape(&new)?, schema_shape(&changed)?);
    changed.execute_batch("ALTER TABLE projects ADD COLUMN note TEXT;")?;
    assert_ne!(schema_shape(&new)?, schema_shape(&changed)?);
    Ok(())
}

fn release_fixtures() -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/libraries");
    let mut fixtures = fs::read_dir(directory)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()?;
    fixtures.retain(|path| path.extension().is_some_and(|extension| extension == "db"));
    fixtures.sort();
    Ok(fixtures)
}

/// Every Library a release created opens with this build, keeps its Resources and Revisions,
/// and ends with the same schema as a new Library.
#[test]
fn every_release_fixture_opens_with_its_contents_and_the_current_schema() -> TestResult {
    let reference_root = tempdir()?;
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    for fixture in release_fixtures()? {
        let root = tempdir()?;
        fs::copy(&fixture, root.path().join(DATABASE_FILE))?;
        let counts = |connection: &Connection| -> rusqlite::Result<(i64, i64)> {
            connection.query_row(
                "SELECT (SELECT COUNT(*) FROM resources), (SELECT COUNT(*) FROM resource_revisions)",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
        };
        let before = counts(&Connection::open(root.path().join(DATABASE_FILE))?)?;

        let mut store = LibraryStore::open(root.path())
            .map_err(|error| format!("{}: {error}", fixture.display()))?;
        store
            .validate_current_schema()
            .map_err(|error| format!("{}: {error}", fixture.display()))?;

        assert_eq!(counts(&store.connection)?, before, "{}", fixture.display());
        assert_eq!(
            schema_shape(&store.connection)?,
            reference,
            "{}",
            fixture.display()
        );
    }
    Ok(())
}

/// The version 31 schema as it was frozen; see the file's header.
const VERSION_31_SCHEMA: &str = include_str!("../../../tests/fixtures/schemas/v31.sql");

/// Creates a version 31 Library at `root` from the frozen schema, with a new Library's identity.
fn version_31_library(root: &Path) -> Result<Connection, Box<dyn std::error::Error>> {
    let identity = tempdir()?;
    drop(current_library(identity.path())?);
    let old = Connection::open(root.join(DATABASE_FILE))?;
    old.execute_batch(VERSION_31_SCHEMA)?;
    old.execute(
        "ATTACH DATABASE ?1 AS identity",
        params![identity.path().join(DATABASE_FILE).to_string_lossy()],
    )?;
    old.execute_batch(
        "INSERT INTO workspace_meta SELECT * FROM identity.workspace_meta;
         UPDATE workspace_meta SET value = '31' WHERE key = 'schema_version';
         DETACH DATABASE identity;",
    )?;
    Ok(old)
}

/// The Library on a Mac that ran a version 31 build opens with this build and ends with a new
/// Library's schema.
#[test]
fn a_version_31_library_opens_with_the_current_schema() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    drop(version_31_library(root.path())?);

    let mut store = LibraryStore::open(root.path())?;
    store.validate_current_schema()?;
    assert_eq!(schema_shape(&store.connection)?, reference);
    assert_eq!(
        stored_version(&store.connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    Ok(())
}

/// Upgrading a version 31 Library keeps the rows of the tables it rebuilds, and the rebuilt
/// tables take the values this build writes, which `schema_shape` can't show because it skips
/// CHECK constraints.
#[test]
fn a_version_31_upgrade_keeps_rows_and_takes_new_values() -> TestResult {
    let root = tempdir()?;
    let mut old = version_31_library(root.path())?;
    old.execute_batch(
        "INSERT INTO resources (id, name, description, kind, tags_json, file_count, source_count)
             VALUES ('skill-1', 'review', 'Reviews code', 'skill', '[]', 0, 0);
         INSERT INTO upstream_sources
             (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
             VALUES ('source-1', 'git', '{}', '0123456789abcdef0123456789abcdef01234567',
                     'sha256:pin', 0);
         INSERT INTO upstream_members (resource_id, source_id, upstream_path, baseline_digest)
             VALUES ('skill-1', 'source-1', 'skills/review', 'sha256:baseline');
         INSERT INTO upstream_member_updates (resource_id, paused, held_digest)
             VALUES ('skill-1', 'regressed', 'sha256:held');",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    let kept: (String, String) = old.query_row(
        "SELECT paused, held_digest FROM upstream_member_updates WHERE resource_id = 'skill-1'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(kept, ("regressed".to_owned(), "sha256:held".to_owned()));
    old.execute_batch(
        "UPDATE upstream_member_updates SET paused = 'unfinished' WHERE resource_id = 'skill-1';
         INSERT INTO eval_runs (run_id, resource_id, started_at_ms, finished_at_ms, trigger, status)
             VALUES ('run-1', 'skill-1', 0, 0, 'manual', 'running');
         INSERT INTO resource_off (resource_id) VALUES ('skill-1');",
    )?;
    let taken: (String, String, i64) = old.query_row(
        "SELECT updates.paused, runs.status,
                (SELECT COUNT(*) FROM resource_off WHERE resource_id = 'skill-1')
             FROM upstream_member_updates AS updates, eval_runs AS runs
             WHERE updates.resource_id = 'skill-1' AND runs.run_id = 'run-1'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(
        taken,
        ("unfinished".to_owned(), "running".to_owned(), 1),
        "the rebuilt tables hold the new values"
    );
    Ok(())
}

#[test]
fn a_version_31_library_from_a_development_build_upgrades() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let old = current_library(root.path())?;
    old.execute_batch(
        "ALTER TABLE eval_arm_runs DROP COLUMN asked_effort;
         ALTER TABLE eval_trials DROP COLUMN effort;
         DROP TABLE resource_off;
         DROP TABLE harness_plugin_adoptions;
         DROP TRIGGER resource_heads_saved_copy_insert;
         DROP TRIGGER resource_heads_saved_copy_update;
         DROP TABLE saved_copy_revisions;
         DROP TABLE project_plugin_adoptions;
         CREATE TABLE usage_session_models (
             session_key TEXT NOT NULL CHECK (length(CAST(session_key AS BLOB)) = 64),
             model TEXT NOT NULL CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 256),
             PRIMARY KEY (session_key, model),
             FOREIGN KEY (session_key) REFERENCES usage_sessions(session_key) ON DELETE CASCADE
         ) STRICT, WITHOUT ROWID;
         DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '31' WHERE key = 'schema_version';",
    )?;
    assert_ne!(schema_shape(&old)?, reference);
    drop(old);

    let mut store = LibraryStore::open(root.path())?;
    store.validate_current_schema()?;
    assert_eq!(schema_shape(&store.connection)?, reference);
    assert_eq!(
        stored_version(&store.connection)?,
        DATABASE_SCHEMA_VERSION.to_string()
    );
    Ok(())
}

#[test]
fn a_version_32_upgrade_adds_harness_plugin_adoptions() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TABLE harness_plugin_adoptions;
         DROP TRIGGER resource_heads_saved_copy_insert;
         DROP TRIGGER resource_heads_saved_copy_update;
         DROP TABLE saved_copy_revisions;
         DROP TABLE project_plugin_adoptions;
         DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '32' WHERE key = 'schema_version';",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);
    old.execute_batch(
        "INSERT INTO upstream_sources
             (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
             VALUES ('source-1', 'marketplace', '{}', '0123456789abcdef0123456789abcdef01234567',
                     'sha256:pin', 0);
         INSERT INTO harness_plugin_adoptions
             (harness, plugin_id, repository, source_id, harness_commit, present)
             VALUES ('claude-code', 'release-tools@acme', 'github.com/acme/tools', 'source-1',
                     '0123456789abcdef0123456789abcdef01234567', 1);
         DELETE FROM upstream_sources WHERE source_id = 'source-1';",
    )?;
    let source: Option<String> = old.query_row(
        "SELECT source_id FROM harness_plugin_adoptions WHERE plugin_id = 'release-tools@acme'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(source, None);
    Ok(())
}

/// A version 33 Library gains `saved_copy_revisions` and its head-guard triggers; a saved copy
/// cannot become the head and cascades away when its Resource is deleted.
#[test]
fn a_version_33_upgrade_adds_saved_copy_revisions() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TRIGGER resource_heads_saved_copy_insert;
         DROP TRIGGER resource_heads_saved_copy_update;
         DROP TABLE saved_copy_revisions;
         DROP TABLE project_plugin_adoptions;
         DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '33' WHERE key = 'schema_version';",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);
    old.execute_batch(
        "INSERT INTO resources (id, name, description, kind, tags_json, file_count, source_count)
             VALUES ('skill-1', 'review', 'Reviews code', 'skill', '[]', 0, 0);
         INSERT INTO resource_revisions
             (revision_id, resource_id, bundle_digest, payload_json, created_at_ms,
              publication_order, content_available)
             VALUES ('rev-head', 'skill-1', 'sha256:head', '{}', 1, 0, 1),
                    ('rev-saved', 'skill-1', 'sha256:saved', '{}', 2, 1, 1);
         INSERT INTO saved_copy_revisions (revision_id, resource_id, harness, created_at_ms)
             VALUES ('rev-saved', 'skill-1', 'cursor', 2);",
    )?;
    let insert_head = old.execute(
        "INSERT INTO resource_heads (resource_id, revision_id) VALUES ('skill-1', 'rev-saved')",
        [],
    );
    let saved_copy_head = Some("a saved copy revision cannot be the head");
    assert_eq!(
        insert_head.as_ref().err().and_then(constraint_message),
        saved_copy_head,
        "trigger must reject saved copy head"
    );
    old.execute(
        "INSERT INTO resource_heads (resource_id, revision_id) VALUES ('skill-1', 'rev-head')",
        [],
    )?;
    let update_head = old.execute(
        "UPDATE resource_heads SET revision_id = 'rev-saved' WHERE resource_id = 'skill-1'",
        [],
    );
    assert_eq!(
        update_head.as_ref().err().and_then(constraint_message),
        saved_copy_head,
        "trigger must reject updating head to a saved copy"
    );
    old.execute("DELETE FROM resources WHERE id = 'skill-1'", [])?;
    let remaining: i64 = old.query_row(
        "SELECT COUNT(*) FROM saved_copy_revisions WHERE resource_id = 'skill-1'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 0);
    Ok(())
}

#[test]
fn a_version_34_upgrade_promotes_local_plugin_auto_declines() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TABLE project_plugin_adoptions;
         DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '34' WHERE key = 'schema_version';

         INSERT INTO resources (id, name, description, kind, tags_json, file_count, source_count)
             VALUES ('local-auto', 'local-auto', 'd', 'skill', '[]', 0, 0),
                    ('local-updated', 'local-updated', 'd', 'skill', '[]', 0, 0),
                    ('local-manual', 'local-manual', 'd', 'skill', '[]', 0, 0),
                    ('local-gone', 'local-gone', 'd', 'skill', '[]', 0, 0),
                    ('remote-skill', 'remote-skill', 'd', 'skill', '[]', 0, 0);

         INSERT INTO upstream_sources
             (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
             VALUES ('src-present', 'marketplace', '{}',
                     '0123456789abcdef0123456789abcdef01234567', 'sha256:p1', 100000),
                    ('src-gone', 'marketplace', '{}',
                     '0123456789abcdef0123456789abcdef01234567', 'sha256:p2', 100000),
                    ('src-remote', 'kitling-catalog', '{}',
                     '0123456789abcdef0123456789abcdef01234567', 'sha256:p3', 100000);

         INSERT INTO upstream_members (resource_id, source_id, upstream_path, baseline_digest)
             VALUES ('local-auto', 'src-present', 'skills/a', 'sha256:b1'),
                    ('local-updated', 'src-present', 'skills/b', 'sha256:b2'),
                    ('local-manual', 'src-present', 'skills/c', 'sha256:b3'),
                    ('local-gone', 'src-gone', 'skills/d', 'sha256:b4'),
                    ('remote-skill', 'src-remote', '', 'sha256:b5');

         INSERT INTO resource_revisions
             (revision_id, resource_id, bundle_digest, payload_json, created_at_ms,
              publication_order, content_available)
             VALUES ('rev-auto', 'local-auto', 'sha256:b1', '{}', 100000, 0, 1),
                    ('rev-upd-1', 'local-updated', 'sha256:b2', '{}', 100000, 0, 1),
                    ('rev-upd-2', 'local-updated', 'sha256:b2b', '{}', 200000, 1, 1),
                    ('rev-man', 'local-manual', 'sha256:b3', '{}', 100000, 0, 1);

         INSERT INTO harness_plugin_adoptions
             (harness, plugin_id, repository, source_id, harness_commit, present)
             VALUES ('claude-code', 'rust-skills@acme', 'github.com/acme/rust', 'src-present',
                     '0123456789abcdef0123456789abcdef01234567', 1),
                    ('claude-code', 'old-plugin@acme', 'github.com/acme/old', 'src-gone',
                     '0123456789abcdef0123456789abcdef01234567', 0);

         INSERT INTO file_declines (resource_id, path, file_digest, kind, declined_at_ms)
             VALUES ('local-auto', 'SKILL.md', 'sha256:d1', 'permissions', 99950),
                    ('local-updated', 'SKILL.md', 'sha256:d2', 'permissions', 199990),
                    ('local-manual', 'SKILL.md', 'sha256:d3', 'permissions', 160000),
                    ('local-gone', 'SKILL.md', 'sha256:d4', 'permissions', 99950),
                    ('remote-skill', 'SKILL.md', 'sha256:d5', 'permissions', 99950);",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);

    let approved: Vec<String> = old
        .prepare("SELECT resource_id FROM file_approvals ORDER BY resource_id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let declined: Vec<String> = old
        .prepare("SELECT resource_id FROM file_declines ORDER BY resource_id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(approved, ["local-auto", "local-updated"]);
    assert_eq!(declined, ["local-gone", "local-manual", "remote-skill"]);
    Ok(())
}

#[test]
fn a_version_35_upgrade_adds_project_plugin_adoptions() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TABLE project_plugin_adoptions;
         DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '35' WHERE key = 'schema_version';",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);

    old.execute_batch(
        "INSERT INTO projects (id, name, path, position)
             VALUES ('proj-1', 'one', '/tmp/one', 0);
         INSERT INTO upstream_sources
             (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
             VALUES ('source-1', 'marketplace', '{}',
                     '0123456789abcdef0123456789abcdef01234567', 'sha256:pin', 0);
         INSERT INTO project_plugin_adoptions
             (harness, plugin_id, project_id, repository, source_id, harness_commit, present)
             VALUES ('claude-code', 'release-tools@acme', 'proj-1', 'github.com/acme/tools',
                     'source-1', '0123456789abcdef0123456789abcdef01234567', 1);",
    )?;
    let source: Option<String> = old.query_row(
        "SELECT source_id FROM project_plugin_adoptions WHERE project_id = 'proj-1'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(source.as_deref(), Some("source-1"));
    Ok(())
}

/// A version 36 Library gains `resources.slug`, filled from the payloads it already holds and
/// kept by the triggers as rows are written.
#[test]
fn a_version_36_upgrade_fills_resource_slugs() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TRIGGER resources_slug_insert;
         DROP TRIGGER resources_slug_update;
         ALTER TABLE resources DROP COLUMN slug;
         DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '36' WHERE key = 'schema_version';
         INSERT INTO resources
             (id, name, description, kind, tags_json, file_count, source_count, payload_json)
             VALUES ('skill-1', 'Review', 'd', 'skill', '[]', 0, 0, '{\"slug\":\"review\"}'),
                    ('skill-2', 'Bare', 'd', 'skill', '[]', 0, 0, NULL);",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);
    old.execute_batch(
        "INSERT INTO resources
             (id, name, description, kind, tags_json, file_count, source_count, payload_json)
             VALUES ('skill-3', 'Lint', 'd', 'skill', '[]', 0, 0, '{\"slug\":\"lint\"}');
         UPDATE resources SET payload_json = '{\"slug\":\"careful-review\"}' WHERE id = 'skill-1';",
    )?;
    let slugs: Vec<(String, Option<String>)> = old
        .prepare("SELECT id, slug FROM resources ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        slugs,
        [
            ("skill-1".to_owned(), Some("careful-review".to_owned())),
            ("skill-2".to_owned(), None),
            ("skill-3".to_owned(), Some("lint".to_owned())),
        ]
    );
    Ok(())
}

/// A version 37 Library gains the empty `delivery_in_sync` cache, which cascades with its
/// Resource.
#[test]
fn a_version_37_upgrade_adds_the_delivery_in_sync_cache() -> TestResult {
    let (reference_root, root) = (tempdir()?, tempdir()?);
    let reference = schema_shape(&current_library(reference_root.path())?)?;
    let mut old = current_library(root.path())?;
    old.execute_batch(
        "DROP TABLE delivery_in_sync;
         UPDATE workspace_meta SET value = '37' WHERE key = 'schema_version';",
    )?;

    upgrade_library(&mut old, &root.path().join(UPGRADE_BACKUP_FILE))?;

    assert_eq!(stored_version(&old)?, DATABASE_SCHEMA_VERSION.to_string());
    assert_eq!(schema_shape(&old)?, reference);
    old.execute_batch(&format!(
        "INSERT INTO resources (id, name, description, kind, tags_json, file_count, source_count)
             VALUES ('skill-1', 'review', 'd', 'skill', '[]', 0, 0);
         INSERT INTO delivery_in_sync (resource_id, target_id, inputs_digest)
             VALUES ('skill-1', 'cursor-user', '{}');
         DELETE FROM resources WHERE id = 'skill-1';",
        "0".repeat(64)
    ))?;
    let remaining: i64 = old.query_row("SELECT COUNT(*) FROM delivery_in_sync", [], |row| {
        row.get(0)
    })?;
    assert_eq!(remaining, 0);
    Ok(())
}
