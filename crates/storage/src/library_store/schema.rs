//! Current-schema creation, the schema marker, and structural validation of the local library.
//!
//! The DDL itself lives in `schema.sql`.

use super::{DEVICE_ID_KEY, LIBRARY_UUID_KEY, LibraryError, sqlite_error};
use domain::identifiers::DeviceId;
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::OnceLock;
use uuid::Uuid;

/// The schema version this build creates and opens. The stored marker is its decimal text.
pub(super) const DATABASE_SCHEMA_VERSION: u32 = 31;

/// The DDL of [`DATABASE_SCHEMA_VERSION`].
const SCHEMA: &str = include_str!("schema.sql");

/// Reports whether a stored schema marker names the current schema.
pub(super) fn is_current_schema_marker(marker: Option<&str>) -> bool {
    marker == Some(DATABASE_SCHEMA_VERSION.to_string().as_str())
}

pub(super) fn read_existing_schema_version(
    connection: &Connection,
) -> Result<Option<String>, LibraryError> {
    let metadata_present = connection
        .query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master
                 WHERE type = 'table' AND name = 'workspace_meta'
             )",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("inspect library metadata schema", source))?
        == 1;
    if !metadata_present {
        return Ok(None);
    }
    connection
        .query_row(
            "SELECT value FROM workspace_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .map_err(|source| sqlite_error("read library schema version", source))
}
/// Creates the current schema, its marker, and this Library's identities inside the caller's
/// IMMEDIATE schema-admission transaction.
///
/// WAL journaling is configured by `configure_connection` before the transaction begins because
/// `SQLite` cannot change journal mode inside a transaction.
pub(super) fn initialize_current_schema(transaction: &Connection) -> Result<(), LibraryError> {
    transaction
        .execute_batch(SCHEMA)
        .map_err(|source| sqlite_error("initialize library database", source))?;
    let device_id = DeviceId::try_new(format!("device-{}", Uuid::new_v4()))
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    transaction
        .execute(
            "INSERT INTO workspace_meta (key, value) VALUES ('schema_version', ?1), (?2, ?3), (?4, ?5)",
            params![
                DATABASE_SCHEMA_VERSION.to_string(),
                DEVICE_ID_KEY,
                device_id.as_str(),
                LIBRARY_UUID_KEY,
                Uuid::new_v4().to_string()
            ],
        )
        .map_err(|source| sqlite_error("record library schema and identity", source))?;
    Ok(())
}

pub(super) fn validate_current_schema_connection(
    connection: &Connection,
) -> Result<(), LibraryError> {
    ensure_current_schema_marker(connection)?;
    let reference = reference_schema()?;
    validate_required_objects(connection, reference, "table")?;
    validate_required_columns(connection, reference)?;
    validate_required_objects(connection, reference, "index")?;
    validate_required_objects(connection, reference, "trigger")?;
    validate_required_foreign_keys(connection, reference)
}

pub(super) fn ensure_current_schema_marker(connection: &Connection) -> Result<(), LibraryError> {
    let schema_version = read_existing_schema_version(connection)?;
    if !is_current_schema_marker(schema_version.as_deref()) {
        return Err(LibraryError::Invalid(format!(
            "library metadata has unsupported schema version {}",
            schema_version.as_deref().unwrap_or("missing")
        )));
    }
    Ok(())
}

/// Checks that the external-content search index matches the `resources` rows exactly;
/// `rank = 1` compares against the content table rather than only internal consistency.
pub(super) fn validate_resource_search(connection: &Connection) -> Result<(), LibraryError> {
    connection
        .execute(
            "INSERT INTO resource_search (resource_search, rank) VALUES ('integrity-check', 1)",
            [],
        )
        .map_err(|_| {
            LibraryError::Invalid(
                "indexed resource search diverges from its resources; repair the library index"
                    .into(),
            )
        })?;
    Ok(())
}

/// The structure every current library must contain, read from a freshly created schema.
///
/// Validation checks containment rather than equality, and compares neither SQL text nor column
/// positions, so only a missing table, column, index, trigger, or foreign key fails it.
struct ReferenceSchema {
    /// `(type, name)` of every table, index, and trigger, excluding `SQLite`-internal objects and
    /// full-text shadow tables, which `SQLite` manages for their virtual table.
    objects: Vec<(String, String)>,
    /// Column names of every ordinary table, generated columns included.
    columns: Vec<(String, Vec<String>)>,
    /// `(table, referenced table)` of every foreign key.
    foreign_keys: Vec<(String, String)>,
}

/// Builds the reference once per process from an in-memory database.
fn reference_schema() -> Result<&'static ReferenceSchema, LibraryError> {
    static REFERENCE: OnceLock<Result<ReferenceSchema, String>> = OnceLock::new();
    REFERENCE
        .get_or_init(|| build_reference_schema().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| {
            LibraryError::Invalid(format!(
                "could not build the reference library schema: {error}"
            ))
        })
}

fn build_reference_schema() -> Result<ReferenceSchema, LibraryError> {
    let connection = Connection::open_in_memory()
        .map_err(|source| sqlite_error("open reference library schema", source))?;
    initialize_current_schema(&connection)?;
    let mut statement = connection
        .prepare(
            "SELECT master.type, master.name, list.type
             FROM sqlite_master AS master
             LEFT JOIN pragma_table_list AS list
               ON list.schema = 'main' AND list.name = master.name
             WHERE master.type IN ('table', 'index', 'trigger')
               AND master.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
             ORDER BY master.type, master.name",
        )
        .map_err(|source| sqlite_error("prepare reference library schema", source))?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .map_err(|source| sqlite_error("query reference library schema", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error("decode reference library schema", source))?;
    let mut reference = ReferenceSchema {
        objects: Vec::new(),
        columns: Vec::new(),
        foreign_keys: Vec::new(),
    };
    for (object_type, name, table_kind) in rows {
        if table_kind.as_deref() == Some("shadow") {
            continue;
        }
        if table_kind.as_deref() == Some("table") {
            reference
                .columns
                .push((name.clone(), table_columns(&connection, &name)?));
            for referenced in referenced_tables(&connection, &name)? {
                reference.foreign_keys.push((name.clone(), referenced));
            }
        }
        reference.objects.push((object_type, name));
    }
    Ok(reference)
}

fn validate_required_objects(
    connection: &Connection,
    reference: &ReferenceSchema,
    object_type: &str,
) -> Result<(), LibraryError> {
    let article = if object_type == "index" { "an" } else { "a" };
    for (_, name) in reference
        .objects
        .iter()
        .filter(|(reference_type, _)| reference_type == object_type)
    {
        let present = connection
            .query_row(
                "SELECT type FROM sqlite_master WHERE name = ?1",
                params![name],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("check library metadata objects", source))?;
        if present.as_deref() != Some(object_type) {
            return Err(LibraryError::Invalid(format!(
                "library metadata object {name} is missing or is not {article} {object_type}"
            )));
        }
    }
    Ok(())
}

fn validate_required_columns(
    connection: &Connection,
    reference: &ReferenceSchema,
) -> Result<(), LibraryError> {
    for (table, columns) in &reference.columns {
        let present = table_columns(connection, table)?;
        for column in columns {
            if !present.contains(column) {
                return Err(LibraryError::Invalid(format!(
                    "library metadata table {table} is missing column {column}"
                )));
            }
        }
    }
    Ok(())
}

fn validate_required_foreign_keys(
    connection: &Connection,
    reference: &ReferenceSchema,
) -> Result<(), LibraryError> {
    let foreign_keys_enabled = connection
        .query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
        .map_err(|source| sqlite_error("check library foreign keys", source))?;
    if foreign_keys_enabled != 1 {
        return Err(LibraryError::Invalid(
            "library database has foreign-key enforcement disabled".into(),
        ));
    }
    for (table, referenced_table) in &reference.foreign_keys {
        if !referenced_tables(connection, table)?.contains(referenced_table) {
            return Err(LibraryError::Invalid(format!(
                "library table {table} is missing its foreign key to {referenced_table}"
            )));
        }
    }
    Ok(())
}

fn referenced_tables(connection: &Connection, table: &str) -> Result<Vec<String>, LibraryError> {
    let mut statement = connection
        .prepare("SELECT DISTINCT \"table\" FROM pragma_foreign_key_list(?1)")
        .map_err(|source| sqlite_error("prepare library foreign-key schema", source))?;
    statement
        .query_map(params![table], |row| row.get::<_, String>(0))
        .map_err(|source| sqlite_error("query library foreign-key schema", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error("decode library foreign-key schema", source))
}

fn table_columns(connection: &Connection, table: &str) -> Result<Vec<String>, LibraryError> {
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_xinfo(?1)")
        .map_err(|source| sqlite_error("prepare library metadata columns", source))?;
    statement
        .query_map(params![table], |row| row.get::<_, String>(0))
        .map_err(|source| sqlite_error("query library metadata columns", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| sqlite_error("decode library metadata columns", source))
}
