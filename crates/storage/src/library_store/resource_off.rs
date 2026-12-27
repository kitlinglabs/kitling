//! Off: Skills, Agents and Commands no harness loads.
//!
//! Portable, unlike `delivery_exclusions`: Off is the user's intent, not a fact about one Mac's
//! folders, so Export and Import Library carry it. It is never part of a Revision or the
//! authority digest. An Instruction is never off ([`engine::mutations::InstructionStaysOn`]).

use super::{LibraryError, LibraryStore, SqliteResultExt as _, query_vec};
use domain::{identifiers::ResourceId, resource::ResourceKind};
use rusqlite::{Connection, OptionalExtension as _, TransactionBehavior, params};

impl LibraryStore {
    /// Each Resource stands on its own: an Instruction's result is
    /// [`engine::mutations::InstructionStaysOn`], and the rest are off.
    pub fn turn_off(
        &mut self,
        resource_ids: &[ResourceId],
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin turn off")?;
        let mut results = Vec::with_capacity(resource_ids.len());
        for resource_id in resource_ids {
            let kind: Option<String> = transaction
                .query_row(
                    "SELECT kind FROM resources WHERE id = ?1",
                    params![resource_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .context("read the Resource to turn off")?;
            let result = match kind.as_deref().map(ResourceKind::from_wire) {
                None => Err(not_found(resource_id)),
                Some(Some(ResourceKind::Instruction)) => Err(LibraryError::Validation(Box::new(
                    engine::mutations::InstructionStaysOn,
                ))),
                Some(_) => {
                    record_off(&transaction, resource_id)?;
                    Ok(())
                }
            };
            results.push(result);
        }
        transaction.commit().context("commit turn off")?;
        Ok(results)
    }

    /// Each Resource stands on its own.
    pub fn turn_on(
        &mut self,
        resource_ids: &[ResourceId],
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("begin turn on")?;
        let mut results = Vec::with_capacity(resource_ids.len());
        for resource_id in resource_ids {
            let exists: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)",
                    params![resource_id.as_str()],
                    |row| row.get(0),
                )
                .context("read the Resource to turn on")?;
            if !exists {
                results.push(Err(not_found(resource_id)));
                continue;
            }
            transaction
                .execute(
                    "DELETE FROM resource_off WHERE resource_id = ?1",
                    params![resource_id.as_str()],
                )
                .context("remove off")?;
            results.push(Ok(()));
        }
        transaction.commit().context("commit turn on")?;
        Ok(results)
    }

    pub fn is_off(&self, resource_id: &str) -> Result<bool, LibraryError> {
        self.connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM resource_off WHERE resource_id = ?1)")
            .and_then(|mut statement| statement.query_row(params![resource_id], |row| row.get(0)))
            .context("read off")
    }

    pub fn off_resources(&self) -> Result<Vec<ResourceId>, LibraryError> {
        query_vec(
            &self.connection,
            "SELECT resource_id FROM resource_off ORDER BY resource_id",
            [],
            "read off Resources",
            |row| row.get::<_, String>(0),
        )?
        .into_iter()
        .map(|id| {
            ResourceId::try_new(id).map_err(|error| LibraryError::Validation(Box::new(error)))
        })
        .collect()
    }
}

pub(super) fn record_off(
    connection: &Connection,
    resource_id: &ResourceId,
) -> Result<(), LibraryError> {
    connection
        .execute(
            "INSERT OR IGNORE INTO resource_off (resource_id) VALUES (?1)",
            params![resource_id.as_str()],
        )
        .context("record off")?;
    Ok(())
}

fn not_found(resource_id: &ResourceId) -> LibraryError {
    LibraryError::NotFound(format!("resource {resource_id} was not found"))
}
