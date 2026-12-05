//! Off (docs/library-control-plan.md, Decision 1): Skills, Agents and Commands no harness loads.
//!
//! Portable, unlike `delivery_exclusions`: Off is the user's intent, not a fact about one Mac's
//! folders, so Export and Import Library carry it. It is never part of a Revision or the
//! authority digest. An Instruction is never off ([`engine::mutations::InstructionStaysOn`]).

use super::{LibraryError, LibraryStore, sqlite_error};
use domain::{identifiers::ResourceId, resource::ResourceKind};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

impl LibraryStore {
    /// Turns each of `resource_ids` off, in one transaction. Turning off a Resource that is
    /// already off changes nothing. Each Resource stands on its own: its result, in order, is
    /// [`LibraryError::NotFound`] for an unknown Resource or [`LibraryError::Validation`] holding
    /// [`engine::mutations::InstructionStaysOn`] for an Instruction, and the rest are off.
    ///
    /// # Errors
    ///
    /// Returns a storage error, and then none is off.
    pub fn turn_off(
        &mut self,
        resource_ids: &[ResourceId],
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin turn off", source))?;
        let mut results = Vec::with_capacity(resource_ids.len());
        for resource_id in resource_ids {
            let kind: Option<String> = transaction
                .query_row(
                    "SELECT kind FROM resources WHERE id = ?1",
                    params![resource_id.as_str()],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|source| sqlite_error("read the Resource to turn off", source))?;
            let result = match kind.as_deref().map(ResourceKind::from_wire) {
                None => Err(not_found(resource_id)),
                Some(Some(ResourceKind::Instruction)) => Err(LibraryError::Validation(Box::new(
                    engine::mutations::InstructionStaysOn,
                ))),
                Some(_) => {
                    transaction
                        .execute(
                            "INSERT OR IGNORE INTO resource_off (resource_id) VALUES (?1)",
                            params![resource_id.as_str()],
                        )
                        .map_err(|source| sqlite_error("record off", source))?;
                    Ok(())
                }
            };
            results.push(result);
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit turn off", source))?;
        Ok(results)
    }

    /// Turns each of `resource_ids` on again, in one transaction. A Resource that is not off is
    /// left as it is. Each result, in order, is [`LibraryError::NotFound`] for an unknown
    /// Resource; the rest are on.
    ///
    /// # Errors
    ///
    /// Returns a storage error, and then none changed.
    pub fn turn_on(
        &mut self,
        resource_ids: &[ResourceId],
    ) -> Result<Vec<Result<(), LibraryError>>, LibraryError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin turn on", source))?;
        let mut results = Vec::with_capacity(resource_ids.len());
        for resource_id in resource_ids {
            let exists: bool = transaction
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)",
                    params![resource_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(|source| sqlite_error("read the Resource to turn on", source))?;
            if !exists {
                results.push(Err(not_found(resource_id)));
                continue;
            }
            transaction
                .execute(
                    "DELETE FROM resource_off WHERE resource_id = ?1",
                    params![resource_id.as_str()],
                )
                .map_err(|source| sqlite_error("remove off", source))?;
            results.push(Ok(()));
        }
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit turn on", source))?;
        Ok(results)
    }

    /// Whether `resource_id` is off.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be read.
    pub fn is_off(&self, resource_id: &str) -> Result<bool, LibraryError> {
        self.connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM resource_off WHERE resource_id = ?1)")
            .and_then(|mut statement| statement.query_row(params![resource_id], |row| row.get(0)))
            .map_err(|source| sqlite_error("read off", source))
    }

    /// Every Resource that is off, in id order: what Export Library writes.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read, or an invalid-data error for a
    /// stored id that is not a Resource id.
    pub fn off_resources(&self) -> Result<Vec<ResourceId>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT resource_id FROM resource_off ORDER BY resource_id")
            .map_err(|source| sqlite_error("prepare off Resources", source))?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|source| sqlite_error("read off Resources", source))?;
        rows.map(|row| {
            let id = row.map_err(|source| sqlite_error("decode off Resource", source))?;
            ResourceId::try_new(id).map_err(|error| LibraryError::Validation(Box::new(error)))
        })
        .collect()
    }
}

fn not_found(resource_id: &ResourceId) -> LibraryError {
    LibraryError::NotFound(format!("resource {resource_id} was not found"))
}
