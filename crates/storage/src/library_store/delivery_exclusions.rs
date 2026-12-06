//! Targets the user deselected when installing a Resource: machine-local delivery choices,
//! never authority, export, or sync. Automatic delivery skips them. A Project Target's choice
//! names its Project, so removing the Project removes it.

use super::{LibraryError, LibraryStore, SqliteResultExt as _, query_vec};
use domain::identifiers::TargetId;
use rusqlite::params;

impl LibraryStore {
    pub fn delivery_exclusions(&self, resource_id: &str) -> Result<Vec<String>, LibraryError> {
        query_vec(
            &self.connection,
            "SELECT target_id FROM delivery_exclusions WHERE resource_id = ?1 ORDER BY target_id",
            params![resource_id],
            "read delivery choices",
            |row| row.get::<_, String>(0),
        )
    }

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
            .context("remove delivery choice")
    }

    pub fn exclude_delivery_targets(
        &mut self,
        resource_id: &str,
        target_ids: &[String],
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .context("begin delivery choices")?;
        insert_delivery_exclusions(&transaction, resource_id, target_ids)?;
        transaction.commit().context("commit delivery choices")
    }
}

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
            .context("record delivery choice")?;
    }
    Ok(())
}
