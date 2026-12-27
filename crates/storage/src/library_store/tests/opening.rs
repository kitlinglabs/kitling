//! Opening, schema validation, and connection policy.

use super::*;

#[test]
fn opens_current_schema_and_pages_indexed_metadata() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut store = LibraryStore::open(root.path())?;
    let page = resource_page(&mut store, "", None, 0, 25)?;
    assert_eq!(page.total_count, 0);
    assert_eq!(page.kind_counts, [0, 0, 0, 0]);
    let database_version = store.connection.query_row(
        "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
        [],
        |row| row.get::<_, String>(0),
    )?;
    assert_eq!(database_version, DATABASE_SCHEMA_VERSION.to_string());
    assert!(root.path().join(DATABASE_FILE).exists());
    Ok(())
}

#[test]
fn authoritative_connections_cap_the_write_ahead_log() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    let limit = store
        .connection
        .query_row("PRAGMA journal_size_limit", [], |row| row.get::<_, i64>(0))?;
    assert_eq!(limit, 6_144_000);
    Ok(())
}

/// The `sqlite3` CLI writes with foreign keys off by default.
#[test]
fn opening_refuses_a_library_with_a_foreign_key_violation() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    create_test_resource(root.path(), skill_input("Valid Skill", "# Valid\n"))?;
    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
    connection.execute(
        "INSERT INTO project_resources (project_id, resource_id, position)
         VALUES ('project-1', 'missing-resource', 0)",
        [],
    )?;
    drop(connection);

    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("a foreign key violation must fail the authoritative open".into());
    };
    assert!(
        matches!(
            &error,
            LibraryError::Invalid(message)
                if message.contains("project_resources")
                    && message.contains("resources")
        ),
        "unexpected error: {error}"
    );
    Ok(())
}

#[test]
fn a_stray_usage_row_is_reported_by_maintenance_and_never_refuses_the_library()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::library_store::retention::{MaintenanceReport, StorageMaintenance};
    let root = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    connection.execute_batch("PRAGMA foreign_keys = OFF;")?;
    connection.execute(
        "INSERT INTO usage_session_offers (session_key, resource_id) VALUES (?1, 'missing')",
        ["a".repeat(64)],
    )?;
    drop(connection);

    let mut store = LibraryStore::open(root.path())?;
    assert_eq!(
        store.maintain(1)?,
        StorageMaintenance::Ran(MaintenanceReport {
            integrity_problems: 1,
            ..MaintenanceReport::default()
        })
    );
    Ok(())
}

#[test]
fn rejects_an_unsupported_index_schema_version() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    drop(store);
    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    connection.execute(
        "UPDATE workspace_meta SET value = '999' WHERE key = 'schema_version'",
        [],
    )?;
    drop(connection);

    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("unsupported schema must fail closed".into());
    };
    assert!(matches!(
        &error,
        LibraryError::NewerVersion { version: 999 }
    ));
    assert!(error.to_string().contains("newer version of Kitling"));
    let Err(projection_error) = LibraryStore::open_projection(root.path()) else {
        return Err("unsupported projection schema must fail closed".into());
    };
    assert!(matches!(
        &projection_error,
        LibraryError::NewerVersion { version: 999 }
    ));

    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    connection.execute(
        "UPDATE workspace_meta SET value = '30' WHERE key = 'schema_version'",
        [],
    )?;
    drop(connection);
    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("a v30 development Library must fail closed".into());
    };
    assert!(matches!(
        &error,
        LibraryError::Invalid(message) if message.contains("recreate the library")
    ));

    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    connection.execute(
        "UPDATE workspace_meta SET value = 'corrupt' WHERE key = 'schema_version'",
        [],
    )?;
    drop(connection);
    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("unknown schema must fail closed".into());
    };
    assert!(matches!(
        &error,
        LibraryError::Invalid(message) if message.contains("recreate the library")
    ));
    Ok(())
}

#[test]
fn concurrent_store_opens_fail_closed_during_sqlite_writer_contention()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut first = LibraryStore::open(root.path())?;
    first.validate_current_schema()?;
    let second = LibraryStore::open(root.path())?;
    second.connection.busy_timeout(Duration::from_millis(25))?;

    let transaction = first
        .connection
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Err(error) = second.begin_operation("op-contended", "update-resource", 1, "{}") else {
        return Err("a second SQLite writer must not bypass an immediate transaction".into());
    };
    let LibraryError::Sqlite { source, .. } = error else {
        return Err("writer contention must surface as a SQLite error".into());
    };
    assert!(matches!(
        source.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ));
    drop(transaction);

    assert_eq!(
        second
            .begin_operation("op-after-contention", "update-resource", 2, "{}")?
            .state,
        OperationLedgerState::Planned
    );
    Ok(())
}

#[test]
fn projection_snapshot_does_not_tear_across_a_concurrent_commit()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let projection = LibraryStore::open_projection(root.path())?;

    projection.with_projection_snapshot(|snapshot| {
        assert!(snapshot.is_uninitialized()?);
        let mut writer = LibraryStore::open(root.path())?;
        writer.create_prompt(CreatePromptInput {
            name: "Concurrent prompt".into(),
            description: String::new(),
            content: "Body".into(),
            content_format: ContentFormat::Markdown,
        })?;
        assert!(snapshot.is_uninitialized()?);
        Ok(())
    })?;

    assert!(!projection.is_uninitialized()?);
    Ok(())
}

#[test]
fn a_panic_inside_a_projection_snapshot_ends_its_transaction()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    drop(LibraryStore::open(root.path())?);
    let projection = LibraryStore::open_projection(root.path())?;

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        projection.with_projection_snapshot::<()>(|snapshot| {
            snapshot.is_uninitialized()?;
            panic!("panic inside the snapshot");
        })
    }));

    let message = panicked.err().and_then(|payload| {
        payload
            .downcast_ref::<&str>()
            .map(|message| (*message).to_owned())
    });
    assert_eq!(message.as_deref(), Some("panic inside the snapshot"));
    assert!(
        projection.connection.is_autocommit(),
        "the panicked snapshot left its read transaction open"
    );
    Ok(())
}

#[test]
fn a_database_being_created_cannot_be_read_until_it_commits()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let mut creating = Connection::open(root.path().join(DATABASE_FILE))?;
    creating.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    let transaction = creating.transaction_with_behavior(TransactionBehavior::Immediate)?;
    super::super::schema::initialize_current_schema(&transaction)?;
    let opened = LibraryStore::open_projection(root.path()).map(drop);
    assert!(
        matches!(&opened, Err(LibraryError::Invalid(message)) if message
            == "existing library database has no current schema marker; refusing to read a partial database"),
        "{opened:?}"
    );

    transaction.commit()?;
    LibraryStore::open_projection(root.path())?;
    Ok(())
}

#[test]
fn a_first_launch_stopped_before_its_schema_opens_as_a_new_library()
-> Result<(), Box<dyn std::error::Error>> {
    let interrupted = || -> Result<_, Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let connection = Connection::open(root.path().join(DATABASE_FILE))?;
        connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        Ok(root)
    };
    let root = interrupted()?;
    assert!(LibraryStore::open(root.path())?.is_uninitialized()?);

    // Stored files say the database lost its rows: it is not started over.
    let root = interrupted()?;
    fs::create_dir_all(root.path().join(REVISIONS_DIR).join("resource-1"))?;
    let refused = LibraryStore::open(root.path()).map(drop);
    assert!(
        matches!(&refused, Err(LibraryError::Invalid(message)) if message
            == "existing library database has no current schema marker; refusing to initialize a partial database"),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn unsupported_index_version_is_rejected_before_schema_creation()
-> Result<(), Box<dyn std::error::Error>> {
    for version in ["5", "6", "7", "8", "9", "999"] {
        let root = tempdir()?;
        let connection = Connection::open(root.path().join(DATABASE_FILE))?;
        connection.execute(
            "CREATE TABLE workspace_meta (key TEXT PRIMARY KEY NOT NULL, value TEXT NOT NULL)",
            [],
        )?;
        connection.execute(
            "INSERT INTO workspace_meta VALUES ('schema_version', ?1)",
            params![version],
        )?;
        drop(connection);

        let Err(error) = LibraryStore::open(root.path()) else {
            return Err(format!("schema {version} must fail").into());
        };
        assert!(
            error.to_string().contains(version),
            "schema {version} is named in {error}"
        );
        assert!(matches!(
            error,
            LibraryError::Invalid(_) | LibraryError::NewerVersion { .. }
        ));
        let connection = Connection::open(root.path().join(DATABASE_FILE))?;
        let marker = connection.query_row(
            "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )?;
        assert_eq!(marker, version);
        let table_count = connection.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'resources'",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        assert_eq!(table_count, 0);
    }
    Ok(())
}

#[test]
fn existing_unversioned_database_is_not_initialized() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let database_path = root.path().join(DATABASE_FILE);
    let connection = Connection::open(&database_path)?;
    connection.execute("CREATE TABLE user_table (value TEXT NOT NULL)", [])?;
    drop(connection);

    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("an existing unversioned database must fail closed".into());
    };
    assert!(
        matches!(error, LibraryError::Invalid(message) if message.contains("no current schema marker"))
    );

    let connection = Connection::open(database_path)?;
    let user_table_exists = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'user_table')",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    let resources_table_exists = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'resources')",
        [],
        |row| row.get::<_, i64>(0),
    )?;
    assert_eq!(user_table_exists, 1);
    assert_eq!(resources_table_exists, 0);
    Ok(())
}

#[test]
fn current_schema_without_bootstrap_identity_fails_closed() -> Result<(), Box<dyn std::error::Error>>
{
    let root = tempdir()?;
    let store = LibraryStore::open(root.path())?;
    store.connection.execute(
        "DELETE FROM workspace_meta WHERE key = ?1",
        params![DEVICE_ID_KEY],
    )?;
    drop(store);

    let Err(error) = LibraryStore::open(root.path()) else {
        return Err("a current-schema database without bootstrap identity must fail closed".into());
    };
    assert!(matches!(error, LibraryError::Invalid(message) if message.contains("device identity")));
    let connection = Connection::open(root.path().join(DATABASE_FILE))?;
    assert_eq!(
        connection.query_row(
            "SELECT COUNT(*) FROM workspace_meta WHERE key = ?1",
            params![DEVICE_ID_KEY],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );
    Ok(())
}

#[test]
fn schema_changes_after_validation_are_detected_on_the_next_open()
-> Result<(), Box<dyn std::error::Error>> {
    for (change, missing) in [
        ("DROP INDEX resources_name_idx;", "resources_name_idx"),
        (
            "DROP TRIGGER resource_revisions_immutable_update;",
            "resource_revisions_immutable_update",
        ),
        (
            "ALTER TABLE file_verifications DROP COLUMN verified_at_ms;",
            "verified_at_ms",
        ),
    ] {
        let root = tempdir()?;
        drop(LibraryStore::open(root.path())?);
        Connection::open(LibraryStore::database_path(root.path()))?.execute_batch(change)?;
        assert!(
            matches!(
                LibraryStore::open(root.path()),
                Err(LibraryError::Invalid(message)) if message.contains(missing)
            ),
            "{change} must be detected on the next open"
        );
    }
    Ok(())
}

#[test]
fn a_database_file_that_is_not_sqlite_fails_closed_without_being_replaced()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempdir()?;
    let database = LibraryStore::database_path(root.path());
    let garbage = b"this is not an SQLite database, and it must survive the open attempt";
    fs::write(&database, garbage)?;

    let not_a_database = |result: Result<LibraryStore, LibraryError>, expected: &str| {
        let result = result.map(drop);
        assert!(
            matches!(&result, Err(LibraryError::Sqlite { context, source })
                if *context == expected
                    && source.sqlite_error_code() == Some(ErrorCode::NotADatabase)),
            "{result:?}"
        );
    };
    not_a_database(
        LibraryStore::open(root.path()),
        "enable library write-ahead log",
    );
    not_a_database(
        LibraryStore::open_projection(root.path()),
        "inspect library metadata schema",
    );
    assert_eq!(fs::read(&database)?, garbage);
    Ok(())
}
