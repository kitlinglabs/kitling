//! Harness Targets that received an installation receipt: the `targets` table.
//!
//! A Project Target belongs to its Project, so removing the Project removes the Target.

use super::{LibraryStore, sqlite_error};
use crate::{LibraryError, authoring::InstallationPrecondition};
use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, InstallationReceipt, ResourceInstallRoots},
    resource::Scope,
};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

const TARGET_COLUMNS: &str =
    "SELECT id, harness, scope, label, root_path, project_id, available, install_roots_json
     FROM targets";

impl LibraryStore {
    /// Every stored Harness Target: the Targets that have received an installation receipt.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Target rows cannot be read or decoded.
    pub fn targets(&self) -> Result<Vec<HarnessTarget>, LibraryError> {
        read_targets(&self.connection)
    }

    /// The stored Harness Target `id`, if it has received an installation receipt.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the Target row cannot be read or decoded.
    pub fn target(&self, id: &str) -> Result<Option<HarnessTarget>, LibraryError> {
        read_target(&self.connection, id)
    }
}

pub(super) fn read_targets(connection: &Connection) -> Result<Vec<HarnessTarget>, LibraryError> {
    connection
        .prepare_cached(&format!("{TARGET_COLUMNS} ORDER BY id"))
        .and_then(|mut statement| {
            statement
                .query_map([], target_from_row)?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read Targets", source))
}

pub(super) fn read_target(
    connection: &Connection,
    id: &str,
) -> Result<Option<HarnessTarget>, LibraryError> {
    connection
        .prepare_cached(&format!("{TARGET_COLUMNS} WHERE id = ?1"))
        .and_then(|mut statement| statement.query_row(params![id], target_from_row).optional())
        .map_err(|source| sqlite_error("read Target", source))
}

/// Writes `target` by id, updating a stored row in place (never replacing it, which would
/// cascade) and only when a column differs.
pub(super) fn upsert_target(
    transaction: &Transaction<'_>,
    target: &HarnessTarget,
) -> Result<(), LibraryError> {
    let install_roots = serde_json::to_string(&target.install_roots).map_err(|source| {
        LibraryError::Invalid(format!(
            "could not encode the install roots of Target {}: {source}",
            target.id
        ))
    })?;
    transaction
        .prepare_cached(
            "INSERT INTO targets
             (id, harness, scope, label, root_path, project_id, available, install_roots_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                 harness = excluded.harness,
                 scope = excluded.scope,
                 label = excluded.label,
                 root_path = excluded.root_path,
                 project_id = excluded.project_id,
                 available = excluded.available,
                 install_roots_json = excluded.install_roots_json
             WHERE harness IS NOT excluded.harness
                OR scope IS NOT excluded.scope
                OR label IS NOT excluded.label
                OR root_path IS NOT excluded.root_path
                OR project_id IS NOT excluded.project_id
                OR available IS NOT excluded.available
                OR install_roots_json IS NOT excluded.install_roots_json",
        )
        .and_then(|mut statement| {
            statement.execute(params![
                target.id.as_str(),
                target.harness.wire_value(),
                target.scope.wire_value(),
                target.label,
                target.root_path,
                target.project_id,
                target.available,
                install_roots,
            ])
        })
        .map_err(|source| sqlite_error("write Target", source))?;
    Ok(())
}

/// Writes `targets` by id and deletes every stored Target not among them.
pub(super) fn replace_targets(
    transaction: &Transaction<'_>,
    targets: &[HarnessTarget],
) -> Result<(), LibraryError> {
    for target in targets {
        upsert_target(transaction, target)?;
    }
    let retained = serde_json::to_string(
        &targets
            .iter()
            .map(|target| target.id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|source| {
        LibraryError::Invalid(format!("could not encode retained Target ids: {source}"))
    })?;
    transaction
        .prepare_cached("DELETE FROM targets WHERE id NOT IN (SELECT value FROM json_each(?1))")
        .and_then(|mut statement| statement.execute(params![retained]))
        .map_err(|source| sqlite_error("remove Targets", source))?;
    Ok(())
}

fn target_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<HarnessTarget> {
    let invalid = |column: usize, error: Box<dyn std::error::Error + Send + Sync>| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, error)
    };
    let id = row.get::<_, String>(0)?;
    let harness = row.get::<_, String>(1)?;
    let scope = row.get::<_, String>(2)?;
    let install_roots = row.get::<_, String>(7)?;
    Ok(HarnessTarget {
        id: id.try_into().map_err(|error| invalid(0, Box::new(error)))?,
        harness: HarnessId::parse(&harness).map_err(|error| invalid(1, Box::new(error)))?,
        scope: Scope::from_wire(&scope)
            .ok_or_else(|| invalid(2, format!("unsupported Target scope {scope}").into()))?,
        label: row.get(3)?,
        root_path: row.get(4)?,
        project_id: row.get(5)?,
        available: row.get(6)?,
        install_roots: serde_json::from_str::<ResourceInstallRoots>(&install_roots)
            .map_err(|error| invalid(7, Box::new(error)))?,
    })
}

/// Checks a receipt's Target against the plan it was applied under and returns the Target to
/// record: the stored one, with its install folders refreshed to the ones just used, or the
/// observed one when the Target receives its first receipt.
pub(super) fn validate_installation_target(
    connection: &Connection,
    installation: &InstallationReceipt,
    observed_target: &HarnessTarget,
    precondition: &InstallationPrecondition,
) -> Result<HarnessTarget, LibraryError> {
    if observed_target.id != installation.target_id {
        return Err(LibraryError::Invalid(format!(
            "observed target {} does not match installation target {}",
            observed_target.id, installation.target_id
        )));
    }
    let mut target = read_target(connection, &installation.target_id)?
        .unwrap_or_else(|| observed_target.clone());
    if target.root_path != precondition.expected_target_root
        || observed_target.root_path != precondition.expected_target_root
    {
        return Err(LibraryError::Invalid(format!(
            "installation target root changed from {} to {} while the plan was applying",
            precondition.expected_target_root, target.root_path
        )));
    }
    if (target.harness, target.scope, target.label.as_str())
        != (
            installation.harness,
            installation.scope,
            installation.target_label.as_str(),
        )
    {
        return Err(LibraryError::Invalid(format!(
            "installation receipt {} no longer matches target {}",
            installation.id, target.id
        )));
    }
    // A recorded Target's install folders follow the environment (a renamed Kitling plugin),
    // so the record is refreshed to the folders just used.
    target
        .install_roots
        .clone_from(&observed_target.install_roots);
    Ok(target)
}
