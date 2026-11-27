//! Targets the user deselected when installing a Resource: machine-local delivery choices,
//! never authority, export, or sync. Automatic delivery skips them. A Project Target's choice
//! names its Project, so removing the Project removes it.

use super::{LibraryError, LibraryStore, sqlite_error};
use domain::identifiers::TargetId;
use rusqlite::params;

impl LibraryStore {
    /// The Targets automatic delivery skips for one Resource.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be read.
    pub fn delivery_exclusions(&self, resource_id: &str) -> Result<Vec<String>, LibraryError> {
        self.connection
            .prepare_cached(
                "SELECT target_id FROM delivery_exclusions WHERE resource_id = ?1 ORDER BY target_id",
            )
            .map_err(|source| sqlite_error("prepare delivery choices", source))?
            .query_map(params![resource_id], |row| row.get::<_, String>(0))
            .map_err(|source| sqlite_error("read delivery choices", source))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| sqlite_error("decode delivery choice", source))
    }

    /// Lets automatic delivery reach `target_id` for one Resource again.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the row cannot be removed.
    pub fn include_delivery_target(
        &mut self,
        resource_id: &str,
        target_id: &str,
    ) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "DELETE FROM delivery_exclusions WHERE resource_id = ?1 AND target_id = ?2",
                params![resource_id, target_id],
            )
            .map(|_| ())
            .map_err(|source| sqlite_error("remove delivery choice", source))
    }

    /// Records that automatic delivery skips `target_ids` for one Resource.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the rows cannot be written.
    pub fn exclude_delivery_targets(
        &mut self,
        resource_id: &str,
        target_ids: &[String],
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .map_err(|source| sqlite_error("begin delivery choices", source))?;
        insert_delivery_exclusions(&transaction, resource_id, target_ids)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit delivery choices", source))
    }
}

/// Records on an open transaction that automatic delivery skips `target_ids` for one Resource.
pub(crate) fn insert_delivery_exclusions(
    connection: &rusqlite::Connection,
    resource_id: &str,
    target_ids: &[String],
) -> Result<(), LibraryError> {
    for target_id in target_ids {
        let target = TargetId::try_new(target_id.as_str())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        connection
            .prepare_cached(
                "INSERT OR IGNORE INTO delivery_exclusions (resource_id, target_id, project_id)
                 VALUES (?1, ?2, ?3)",
            )
            .and_then(|mut statement| {
                statement.execute(params![resource_id, target_id, target.project_id()])
            })
            .map_err(|source| sqlite_error("record delivery choice", source))?;
    }
    Ok(())
}
