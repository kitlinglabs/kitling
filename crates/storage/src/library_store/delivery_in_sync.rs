//! The Targets an automatic delivery pass found in sync, each with the digest of what its plan
//! read: a machine-local cache, never exported, that a later pass consults to skip planning a
//! Target whose inputs are unchanged. Deleting a Resource cascades to its rows.

use super::{LibraryError, LibraryStore, SqliteResultExt as _, query_vec};
use rusqlite::params;
use std::collections::HashMap;

impl LibraryStore {
    /// The inputs digest each of `resource_id`'s Targets was last found in sync at.
    pub fn delivery_in_sync(
        &self,
        resource_id: &str,
    ) -> Result<HashMap<String, String>, LibraryError> {
        Ok(query_vec(
            &self.connection,
            "SELECT target_id, inputs_digest FROM delivery_in_sync WHERE resource_id = ?1",
            params![resource_id],
            "read delivery in sync",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .into_iter()
        .collect())
    }

    /// Records that `target_id` holds `resource_id` in sync for `inputs_digest`. A Resource
    /// deleted meanwhile records nothing.
    pub fn record_delivery_in_sync(
        &self,
        resource_id: &str,
        target_id: &str,
        inputs_digest: &str,
    ) -> Result<(), LibraryError> {
        self.connection
            .prepare_cached(
                "INSERT INTO delivery_in_sync (resource_id, target_id, inputs_digest)
                 SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM resources WHERE id = ?1)
                 ON CONFLICT (resource_id, target_id) DO UPDATE SET inputs_digest = excluded.inputs_digest",
            )
            .and_then(|mut statement| statement.execute(params![resource_id, target_id, inputs_digest]))
            .context("record delivery in sync")?;
        Ok(())
    }

    pub fn forget_delivery_in_sync(
        &self,
        resource_id: &str,
        target_id: &str,
    ) -> Result<(), LibraryError> {
        self.connection
            .prepare_cached(
                "DELETE FROM delivery_in_sync WHERE resource_id = ?1 AND target_id = ?2",
            )
            .and_then(|mut statement| statement.execute(params![resource_id, target_id]))
            .context("forget delivery in sync")?;
        Ok(())
    }

    /// Forgets every Target found in sync, so the next pass reads the harness folders again.
    pub fn forget_all_delivery_in_sync(&self) -> Result<(), LibraryError> {
        self.connection
            .execute("DELETE FROM delivery_in_sync", [])
            .context("forget delivery in sync")?;
        Ok(())
    }
}
