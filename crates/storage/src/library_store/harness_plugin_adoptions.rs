//! Harness plugins Kitling brought into the Library on its own (auto-adoption): machine-local
//! rows outside authority, like `upstream_checks`. Never exported or synced.
//!
//! A row whose source is gone (`source_id` NULL, set by the foreign key when the source is
//! removed) is a plugin the user declined: it is never brought in again.

use super::{LibraryError, LibraryStore, sqlite_error};
use domain::harness::HarnessId;
use domain::upstream::{CommitId, UpstreamSourceKind};
use rusqlite::params;

/// One harness plugin Kitling brought in, or found already followed by a source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessPluginAdoption {
    pub harness: HarnessId,
    /// The plugin's id in the harness (`release-tools@acme`): untrusted text.
    pub plugin_id: String,
    /// The repository its marketplace was added from (`github.com/acme/tools`).
    pub repository: String,
    /// The source that follows the plugin; `None` once that source was removed (declined).
    pub source_id: Option<String>,
    /// The plugin's commit the harness had installed when last seen.
    pub harness_commit: Option<CommitId>,
    /// Whether the plugin was installed and enabled when last seen.
    pub present: bool,
}

/// A marketplace plugin source the Library follows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FollowedPlugin {
    pub source_id: String,
    /// The identity of its catalog's repository (`github.com/acme/tools`).
    pub repository: String,
    /// The plugin's name in that catalog.
    pub plugin: String,
}

impl LibraryStore {
    /// Every harness plugin adoption, by harness and plugin id.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that cannot be read back.
    pub fn harness_plugin_adoptions(&self) -> Result<Vec<HarnessPluginAdoption>, LibraryError> {
        let rows = self
            .connection
            .prepare(
                "SELECT harness, plugin_id, repository, source_id, harness_commit, present
                 FROM harness_plugin_adoptions ORDER BY harness, plugin_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, Option<String>>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get::<_, bool>(5)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read harness plugin adoptions", source))?;
        rows.into_iter()
            .map(
                |(harness, plugin_id, repository, source_id, harness_commit, present)| {
                    Ok(HarnessPluginAdoption {
                        harness: HarnessId::parse(&harness)
                            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                        plugin_id,
                        repository,
                        source_id,
                        harness_commit: harness_commit
                            .as_deref()
                            .map(CommitId::parse)
                            .transpose()
                            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                        present,
                    })
                },
            )
            .collect()
    }

    /// Records `adoption` unless its harness already has a row for that plugin, which is kept
    /// as it is (a declined plugin stays declined). Returns whether it was recorded. A source
    /// removed since the caller read it records the plugin as declined.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn record_harness_plugin_adoption(
        &self,
        adoption: &HarnessPluginAdoption,
    ) -> Result<bool, LibraryError> {
        self.connection
            .execute(
                "INSERT INTO harness_plugin_adoptions
                     (harness, plugin_id, repository, source_id, harness_commit, present)
                 VALUES (?1, ?2, ?3,
                         (SELECT source_id FROM upstream_sources WHERE source_id = ?4), ?5, ?6)
                 ON CONFLICT(harness, plugin_id) DO NOTHING",
                params![
                    adoption.harness.wire_value(),
                    adoption.plugin_id,
                    adoption.repository,
                    adoption.source_id,
                    adoption.harness_commit.as_ref().map(CommitId::as_str),
                    adoption.present,
                ],
            )
            .map(|inserted| inserted == 1)
            .map_err(|source| sqlite_error("record a harness plugin adoption", source))
    }

    /// Records whether the harness plugin `plugin_id` of `harness` was installed and enabled
    /// when last seen. Returns whether a row changed.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn record_harness_plugin_present(
        &self,
        harness: HarnessId,
        plugin_id: &str,
        present: bool,
    ) -> Result<bool, LibraryError> {
        self.connection
            .execute(
                "UPDATE harness_plugin_adoptions SET present = ?3
                 WHERE harness = ?1 AND plugin_id = ?2 AND present != ?3",
                params![harness.wire_value(), plugin_id, present],
            )
            .map(|updated| updated == 1)
            .map_err(|source| sqlite_error("record a harness plugin's presence", source))
    }

    /// Records `commit` as the commit of `plugin_id` its harness installed, which the source
    /// that follows it is at.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn record_harness_plugin_commit(
        &self,
        harness: HarnessId,
        plugin_id: &str,
        commit: &CommitId,
    ) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "UPDATE harness_plugin_adoptions SET harness_commit = ?3
                 WHERE harness = ?1 AND plugin_id = ?2",
                params![harness.wire_value(), plugin_id, commit.as_str()],
            )
            .map(|_| ())
            .map_err(|source| sqlite_error("record a harness plugin's commit", source))
    }

    /// Every marketplace plugin source the Library follows, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a source that cannot be read back.
    pub fn followed_plugins(&self) -> Result<Vec<FollowedPlugin>, LibraryError> {
        let rows = self
            .connection
            .prepare(
                "SELECT source_id, kind_json FROM upstream_sources WHERE kind = 'marketplace'
                 ORDER BY added_at_ms, source_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read followed plugins", source))?;
        let mut followed = Vec::with_capacity(rows.len());
        for (source_id, kind) in rows {
            let kind = serde_json::from_str::<UpstreamSourceKind>(&kind).map_err(|error| {
                LibraryError::Invalid(format!("stored source is unreadable: {error}"))
            })?;
            if let UpstreamSourceKind::Marketplace {
                catalog, plugin, ..
            } = kind
            {
                followed.push(FollowedPlugin {
                    source_id,
                    repository: catalog.url.identity(),
                    plugin: plugin.as_str().to_owned(),
                });
            }
        }
        Ok(followed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adoption(source_id: Option<&str>) -> HarnessPluginAdoption {
        HarnessPluginAdoption {
            harness: HarnessId::ClaudeCode,
            plugin_id: "release-tools@acme".into(),
            repository: "github.com/acme/tools".into(),
            source_id: source_id.map(ToOwned::to_owned),
            harness_commit: None,
            present: true,
        }
    }

    /// A plugin's first row stays: a later adoption of the same plugin never revives a declined
    /// one, and a source that no longer exists records the plugin as declined.
    #[test]
    fn the_first_row_of_a_plugin_is_kept() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let store = LibraryStore::open(root.path())?;
        assert!(store.record_harness_plugin_adoption(&adoption(Some("source-gone")))?);
        assert_eq!(store.harness_plugin_adoptions()?, vec![adoption(None)]);

        store.connection.execute_batch(
            "INSERT INTO upstream_sources
                 (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
                 VALUES ('source-1', 'git', '{}', '0123456789abcdef0123456789abcdef01234567',
                         'sha256:pin', 0);",
        )?;
        assert!(!store.record_harness_plugin_adoption(&adoption(Some("source-1")))?);
        assert_eq!(store.harness_plugin_adoptions()?, vec![adoption(None)]);
        Ok(())
    }
}
