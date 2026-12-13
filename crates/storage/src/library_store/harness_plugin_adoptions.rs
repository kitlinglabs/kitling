//! Harness plugins Kitling brought into the Library on its own (auto-adoption): machine-local
//! rows outside authority, like `upstream_checks`. Never exported or synced.
//!
//! A row whose source is gone (`source_id` NULL, set by the foreign key when the source is
//! removed) is a plugin the user declined: it is never brought in again.

use super::{LibraryError, LibraryStore, SqliteResultExt as _, query_vec};
use domain::harness::HarnessId;
use domain::upstream::{CommitId, UpstreamSourceKind};
use rusqlite::params;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessPluginAdoption {
    pub harness: HarnessId,
    /// The plugin's id in the harness (`release-tools@acme`): untrusted text.
    pub plugin_id: String,
    pub repository: String,
    pub source_id: Option<String>,
    pub harness_commit: Option<CommitId>,
    pub present: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectPluginAdoption {
    pub harness: HarnessId,
    /// The plugin's id in the harness (`release-tools@acme`): untrusted text.
    pub plugin_id: String,
    pub project_id: String,
    pub repository: String,
    pub source_id: Option<String>,
    pub harness_commit: Option<CommitId>,
    pub present: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FollowedPlugin {
    pub source_id: String,
    pub repository: String,
    pub plugin: String,
}

impl LibraryStore {
    pub fn harness_plugin_adoptions(&self) -> Result<Vec<HarnessPluginAdoption>, LibraryError> {
        let rows = query_vec(
            &self.connection,
            "SELECT harness, plugin_id, repository, source_id, harness_commit, present
             FROM harness_plugin_adoptions ORDER BY harness, plugin_id",
            [],
            "read harness plugin adoptions",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            },
        )?;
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
            .context("record a harness plugin adoption")
    }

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
            .context("record a harness plugin's presence")
    }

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
            .context("record a harness plugin's commit")
    }

    pub fn project_plugin_adoptions(&self) -> Result<Vec<ProjectPluginAdoption>, LibraryError> {
        let rows = query_vec(
            &self.connection,
            "SELECT harness, plugin_id, project_id, repository, source_id, harness_commit, present
             FROM project_plugin_adoptions ORDER BY harness, plugin_id, project_id",
            [],
            "read project plugin adoptions",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, bool>(6)?,
                ))
            },
        )?;
        rows.into_iter()
            .map(
                |(
                    harness,
                    plugin_id,
                    project_id,
                    repository,
                    source_id,
                    harness_commit,
                    present,
                )| {
                    Ok(ProjectPluginAdoption {
                        harness: HarnessId::parse(&harness)
                            .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                        plugin_id,
                        project_id,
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

    /// Records `adoption` for one Project unless that `(harness, plugin_id, project_id)` already
    /// has a row, which is kept as it is (a declined plugin stays declined for that Project).
    /// Returns whether it was recorded.
    pub fn record_project_plugin_adoption(
        &self,
        adoption: &ProjectPluginAdoption,
    ) -> Result<bool, LibraryError> {
        self.connection
            .execute(
                "INSERT INTO project_plugin_adoptions
                     (harness, plugin_id, project_id, repository, source_id, harness_commit, present)
                 VALUES (?1, ?2, ?3, ?4,
                         (SELECT source_id FROM upstream_sources WHERE source_id = ?5), ?6, ?7)
                 ON CONFLICT(harness, plugin_id, project_id) DO NOTHING",
                params![
                    adoption.harness.wire_value(),
                    adoption.plugin_id,
                    adoption.project_id,
                    adoption.repository,
                    adoption.source_id,
                    adoption.harness_commit.as_ref().map(CommitId::as_str),
                    adoption.present,
                ],
            )
            .map(|inserted| inserted == 1)
            .context("record a project plugin adoption")
    }

    pub fn record_project_plugin_present(
        &self,
        harness: HarnessId,
        plugin_id: &str,
        project_id: &str,
        present: bool,
    ) -> Result<bool, LibraryError> {
        self.connection
            .execute(
                "UPDATE project_plugin_adoptions SET present = ?4
                 WHERE harness = ?1 AND plugin_id = ?2 AND project_id = ?3 AND present != ?4",
                params![harness.wire_value(), plugin_id, project_id, present],
            )
            .map(|updated| updated == 1)
            .context("record a project plugin's presence")
    }

    pub fn record_project_plugin_commit(
        &self,
        harness: HarnessId,
        plugin_id: &str,
        project_id: &str,
        commit: &CommitId,
    ) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "UPDATE project_plugin_adoptions SET harness_commit = ?4
                 WHERE harness = ?1 AND plugin_id = ?2 AND project_id = ?3",
                params![harness.wire_value(), plugin_id, project_id, commit.as_str()],
            )
            .map(|_| ())
            .context("record a project plugin's commit")
    }

    pub fn followed_plugins(&self) -> Result<Vec<FollowedPlugin>, LibraryError> {
        let rows = query_vec(
            &self.connection,
            "SELECT source_id, kind_json FROM upstream_sources WHERE kind = 'marketplace'
             ORDER BY added_at_ms, source_id",
            [],
            "read followed plugins",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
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

    #[test]
    fn project_plugin_adoption_keeps_first_row_and_cascades_with_project()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let store = LibraryStore::open(root.path())?;
        store.connection.execute_batch(
            "INSERT INTO projects (id, name, path, position)
                 VALUES ('proj-1', 'one', '/tmp/one', 0);
             INSERT INTO upstream_sources
                 (source_id, kind, kind_json, pin_commit, pin_upstream_digest, added_at_ms)
                 VALUES ('source-1', 'marketplace', '{}',
                         '0123456789abcdef0123456789abcdef01234567', 'sha256:pin', 0);",
        )?;
        let row = |source_id: Option<&str>| ProjectPluginAdoption {
            harness: HarnessId::ClaudeCode,
            plugin_id: "release-tools@acme".into(),
            project_id: "proj-1".into(),
            repository: "github.com/acme/tools".into(),
            source_id: source_id.map(ToOwned::to_owned),
            harness_commit: None,
            present: true,
        };
        assert!(store.record_project_plugin_adoption(&row(Some("source-gone")))?);
        assert_eq!(store.project_plugin_adoptions()?, vec![row(None)]);
        assert!(!store.record_project_plugin_adoption(&row(Some("source-1")))?);
        assert_eq!(store.project_plugin_adoptions()?, vec![row(None)]);

        store
            .connection
            .execute("DELETE FROM projects WHERE id = 'proj-1'", [])?;
        assert!(store.project_plugin_adoptions()?.is_empty());
        Ok(())
    }
}
