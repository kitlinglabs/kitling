//! Followed marketplaces: machine-local rows
//! outside authority, like `upstream_checks`. Never exported or synced, and publishing nothing.

use super::{LibraryError, LibraryStore, sqlite_error};
use domain::upstream::{CommitId, ProposedSource};
use engine::marketplace_follow::{FollowedMarketplace, MarketplaceFollowWrite, marketplace_key};
use rusqlite::{OptionalExtension as _, params};
use std::collections::BTreeSet;

/// Longest plugin name kept; a catalog's longer names are left out of the lists.
const MAX_PLUGIN_NAME: usize = 128;

/// Most plugin names kept per list, as many as a catalog is read for.
const MAX_PLUGINS: usize = 1_000;

fn names_json(names: &BTreeSet<String>) -> Result<String, LibraryError> {
    let bounded: Vec<&String> = names
        .iter()
        .filter(|name| !name.is_empty() && name.len() <= MAX_PLUGIN_NAME)
        .take(MAX_PLUGINS)
        .collect();
    serde_json::to_string(&bounded)
        .map_err(|error| LibraryError::Invalid(format!("could not encode plugin names: {error}")))
}

fn parse_names(json: &str) -> Result<BTreeSet<String>, LibraryError> {
    serde_json::from_str(json).map_err(|error| {
        LibraryError::Invalid(format!("stored plugin names are unreadable: {error}"))
    })
}

impl LibraryStore {
    /// The followed marketplaces, oldest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that cannot be read back.
    pub fn followed_marketplaces(&self) -> Result<Vec<FollowedMarketplace>, LibraryError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT catalog_json, followed_at_ms, catalog_commit, catalog_plugins_json,
                        seen_plugins_json, checked_at_ms, notified_at_ms
                 FROM followed_marketplaces ORDER BY followed_at_ms, marketplace_key",
            )
            .map_err(|source| sqlite_error("prepare followed marketplaces", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            })
            .map_err(|source| sqlite_error("read followed marketplaces", source))?;
        let mut followed = Vec::new();
        for row in rows {
            let (catalog, followed_at_ms, commit, plugins, seen, checked_at_ms, notified_at_ms) =
                row.map_err(|source| sqlite_error("read followed marketplace", source))?;
            let catalog: ProposedSource = serde_json::from_str(&catalog).map_err(|error| {
                LibraryError::Invalid(format!("stored marketplace is unreadable: {error}"))
            })?;
            let catalog_commit = commit
                .map(|commit| CommitId::parse(&commit))
                .transpose()
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            followed.push(FollowedMarketplace {
                catalog,
                followed_at_ms,
                catalog_commit,
                catalog_plugins: parse_names(&plugins)?,
                seen_plugins: seen.as_deref().map(parse_names).transpose()?,
                checked_at_ms,
                notified_at_ms,
            });
        }
        Ok(followed)
    }

    /// Applies one follow write.
    ///
    /// A read (`Checked`) or notification of a marketplace no longer followed is dropped, so a
    /// check that ran while the user unfollowed records nothing.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn record_marketplace_follow(
        &self,
        write: &MarketplaceFollowWrite,
    ) -> Result<(), LibraryError> {
        let key = marketplace_key(write.catalog());
        match write {
            MarketplaceFollowWrite::Follow {
                catalog,
                at_ms,
                read,
            } => {
                let catalog_json = serde_json::to_string(catalog).map_err(|error| {
                    LibraryError::Invalid(format!("could not encode marketplace: {error}"))
                })?;
                let (commit, plugins) = match read {
                    Some((commit, plugins)) => (Some(commit.as_str()), Some(names_json(plugins)?)),
                    None => (None, None),
                };
                self.connection
                    .execute(
                        "INSERT INTO followed_marketplaces
                             (marketplace_key, catalog_json, followed_at_ms, catalog_commit,
                              catalog_plugins_json, seen_plugins_json)
                         VALUES (?1, ?2, ?3, ?4, COALESCE(?5, '[]'), ?5)
                         ON CONFLICT(marketplace_key) DO NOTHING",
                        params![key, catalog_json, (*at_ms).max(0), commit, plugins],
                    )
                    .map_err(|source| sqlite_error("follow marketplace", source))?;
            }
            MarketplaceFollowWrite::Unfollow { .. } => {
                self.connection
                    .execute(
                        "DELETE FROM followed_marketplaces WHERE marketplace_key = ?1",
                        params![key],
                    )
                    .map_err(|source| sqlite_error("unfollow marketplace", source))?;
            }
            MarketplaceFollowWrite::Checked {
                at_ms,
                commit,
                plugins,
                ..
            } => {
                let plugins = names_json(plugins)?;
                self.connection
                    .execute(
                        "UPDATE followed_marketplaces
                         SET catalog_commit = ?2, catalog_plugins_json = ?3,
                             seen_plugins_json = COALESCE(seen_plugins_json, ?3),
                             checked_at_ms = ?4
                         WHERE marketplace_key = ?1",
                        params![key, commit.as_str(), plugins, (*at_ms).max(0)],
                    )
                    .map_err(|source| sqlite_error("record marketplace read", source))?;
            }
            MarketplaceFollowWrite::Seen { plugins, .. } => {
                let Some(mut seen) = self
                    .connection
                    .query_row(
                        "SELECT seen_plugins_json FROM followed_marketplaces
                         WHERE marketplace_key = ?1",
                        params![key],
                        |row| row.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .map_err(|source| sqlite_error("read seen plugins", source))?
                else {
                    return Ok(());
                };
                let mut names = seen
                    .take()
                    .as_deref()
                    .map(parse_names)
                    .transpose()?
                    .unwrap_or_default();
                names.extend(plugins.iter().cloned());
                self.connection
                    .execute(
                        "UPDATE followed_marketplaces SET seen_plugins_json = ?2
                         WHERE marketplace_key = ?1",
                        params![key, names_json(&names)?],
                    )
                    .map_err(|source| sqlite_error("record seen plugins", source))?;
            }
            MarketplaceFollowWrite::Notified { at_ms, .. } => {
                self.connection
                    .execute(
                        "UPDATE followed_marketplaces SET notified_at_ms = ?2
                         WHERE marketplace_key = ?1",
                        params![key, (*at_ms).max(0)],
                    )
                    .map_err(|source| sqlite_error("record marketplace notification", source))?;
            }
        }
        Ok(())
    }
}
