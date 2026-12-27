//! Installation receipts: the `installations` table.
//!
//! The schema holds the invariants: one receipt per Resource and Target, a receipt agrees with
//! its Target's harness, scope and label, and a Resource cannot be removed while a receipt for it
//! remains. Fields no query reads are kept in `extra_json`.

use super::{LibraryStore, SqliteResultExt as _, query_vec};
use crate::LibraryError;
use domain::{
    harness::HarnessId,
    identifiers::ResourceId,
    installation::{InstallationReceipt, InstallationStatus, LinkedAlias, ReceiptFile},
    resource::Scope,
};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde::{Deserialize, Serialize};

const INSTALLATION_COLUMNS: &str = "SELECT id, resource_id, target_id, harness, scope,
            target_label, status, artifact_root, extra_json
     FROM installations";

/// Inserts a receipt, or updates the stored row matched by the `$conflict` key in place (never
/// replacing it) when a column differs.
macro_rules! upsert_installation_sql {
    ($conflict:literal) => {
        concat!(
            "INSERT INTO installations
     (id, resource_id, target_id, harness, scope, target_label, status, artifact_root,
      extra_json)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
     ON CONFLICT(",
            $conflict,
            ") DO UPDATE SET
         id = excluded.id,
         resource_id = excluded.resource_id,
         target_id = excluded.target_id,
         harness = excluded.harness,
         scope = excluded.scope,
         target_label = excluded.target_label,
         status = excluded.status,
         artifact_root = excluded.artifact_root,
         extra_json = excluded.extra_json
     WHERE id IS NOT excluded.id
        OR resource_id IS NOT excluded.resource_id
        OR target_id IS NOT excluded.target_id
        OR harness IS NOT excluded.harness
        OR scope IS NOT excluded.scope
        OR target_label IS NOT excluded.target_label
        OR status IS NOT excluded.status
        OR artifact_root IS NOT excluded.artifact_root
        OR extra_json IS NOT excluded.extra_json"
        )
    };
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReceiptExtra {
    absolute_path: String,
    digest: String,
    files: Vec<ReceiptFile>,
    installed_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    shared_skill_harnesses: Vec<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    linked_alias: Option<LinkedAlias>,
}

impl LibraryStore {
    pub fn installations_for_resource(
        &self,
        resource_id: &str,
    ) -> Result<Vec<InstallationReceipt>, LibraryError> {
        query_vec(
            &self.connection,
            &format!("{INSTALLATION_COLUMNS} WHERE resource_id = ?1 ORDER BY target_id"),
            params![resource_id],
            "read Resource installation receipts",
            installation_from_row,
        )
    }
}

pub(super) fn read_installations(
    connection: &Connection,
) -> Result<Vec<InstallationReceipt>, LibraryError> {
    query_vec(
        connection,
        &format!("{INSTALLATION_COLUMNS} ORDER BY resource_id, target_id"),
        [],
        "read installation receipts",
        installation_from_row,
    )
}

pub(super) fn installation_exists(
    connection: &Connection,
    resource_id: &str,
    target_id: &str,
) -> Result<bool, LibraryError> {
    connection
        .prepare_cached("SELECT 1 FROM installations WHERE resource_id = ?1 AND target_id = ?2")
        .and_then(|mut statement| {
            statement
                .query_row(params![resource_id, target_id], |_| Ok(()))
                .optional()
        })
        .map(|found| found.is_some())
        .context("look up installation receipt")
}

/// Removes the receipts of other Instructions for the file `receipt` records, and returns them.
pub(super) fn take_instruction_file(
    transaction: &Transaction<'_>,
    receipt: &InstallationReceipt,
) -> Result<Vec<ResourceId>, LibraryError> {
    query_vec(
        transaction,
        "DELETE FROM installations
         WHERE target_id = ?1 AND artifact_root = ?2 AND resource_id != ?3
           AND resource_id IN (SELECT id FROM resources WHERE kind = 'instruction')
         RETURNING resource_id",
        params![
            receipt.target_id.as_str(),
            receipt.artifact_root,
            receipt.resource_id.as_str()
        ],
        "remove a replaced Instruction's receipt",
        |row| row.get::<_, String>(0),
    )?
    .into_iter()
    .map(|id| ResourceId::try_new(id).map_err(|error| LibraryError::Validation(Box::new(error))))
    .collect()
}

/// Records the receipt of one installation: the stored receipt for the same Resource and Target,
/// if any, is updated in place (taking the new receipt's id), otherwise one is inserted.
pub(super) fn record_installation(
    transaction: &Transaction<'_>,
    receipt: &InstallationReceipt,
) -> Result<(), LibraryError> {
    upsert_installation(
        transaction,
        receipt,
        upsert_installation_sql!("resource_id, target_id"),
    )
}

pub(super) fn replace_installations(
    transaction: &Transaction<'_>,
    receipts: &[InstallationReceipt],
) -> Result<(), LibraryError> {
    let retained = serde_json::to_string(
        &receipts
            .iter()
            .map(|receipt| receipt.id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|source| {
        LibraryError::Invalid(format!(
            "could not encode retained installation ids: {source}"
        ))
    })?;
    transaction
        .prepare_cached(
            "DELETE FROM installations WHERE id NOT IN (SELECT value FROM json_each(?1))",
        )
        .and_then(|mut statement| statement.execute(params![retained]))
        .context("remove installation receipts")?;
    for receipt in receipts {
        upsert_installation(transaction, receipt, upsert_installation_sql!("id"))?;
    }
    Ok(())
}

fn upsert_installation(
    transaction: &Transaction<'_>,
    receipt: &InstallationReceipt,
    sql: &'static str,
) -> Result<(), LibraryError> {
    let extra = serde_json::to_string(&ReceiptExtra {
        absolute_path: receipt.absolute_path.clone(),
        digest: receipt.digest.clone(),
        files: receipt.files.clone(),
        installed_at: receipt.installed_at.clone(),
        shared_skill_harnesses: receipt.shared_skill_harnesses.clone(),
        linked_alias: receipt.linked_alias.clone(),
    })
    .map_err(|source| {
        LibraryError::Invalid(format!(
            "could not encode installation receipt {}: {source}",
            receipt.id
        ))
    })?;
    transaction
        .prepare_cached(sql)
        .and_then(|mut statement| {
            statement.execute(params![
                receipt.id.as_str(),
                receipt.resource_id.as_str(),
                receipt.target_id.as_str(),
                receipt.harness.wire_value(),
                receipt.scope.wire_value(),
                receipt.target_label,
                receipt.status.wire_value(),
                receipt.artifact_root,
                extra,
            ])
        })
        .context("write installation receipt")?;
    Ok(())
}

fn installation_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InstallationReceipt> {
    let invalid = |column: usize, error: Box<dyn std::error::Error + Send + Sync>| {
        rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, error)
    };
    let id = row.get::<_, String>(0)?;
    let resource_id = row.get::<_, String>(1)?;
    let target_id = row.get::<_, String>(2)?;
    let harness = row.get::<_, String>(3)?;
    let scope = row.get::<_, String>(4)?;
    let status = row.get::<_, String>(6)?;
    let extra = serde_json::from_str::<ReceiptExtra>(&row.get::<_, String>(8)?)
        .map_err(|error| invalid(8, Box::new(error)))?;
    Ok(InstallationReceipt {
        id: id.try_into().map_err(|error| invalid(0, Box::new(error)))?,
        resource_id: resource_id
            .try_into()
            .map_err(|error| invalid(1, Box::new(error)))?,
        target_id: target_id
            .try_into()
            .map_err(|error| invalid(2, Box::new(error)))?,
        harness: HarnessId::parse(&harness).map_err(|error| invalid(3, Box::new(error)))?,
        scope: Scope::from_wire(&scope)
            .ok_or_else(|| invalid(4, format!("unsupported receipt scope {scope}").into()))?,
        target_label: row.get(5)?,
        absolute_path: extra.absolute_path,
        artifact_root: row.get(7)?,
        digest: extra.digest,
        files: extra.files,
        installed_at: extra.installed_at,
        status: InstallationStatus::from_wire(&status)
            .ok_or_else(|| invalid(6, format!("unsupported receipt status {status}").into()))?,
        shared_skill_harnesses: extra.shared_skill_harnesses,
        linked_alias: extra.linked_alias,
    })
}
