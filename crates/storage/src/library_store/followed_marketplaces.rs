//! Followed marketplaces: machine-local rows
//! outside authority, like `upstream_checks`. Never exported or synced, and publishing nothing.

use super::{LibraryError, LibraryStore, SqliteResultExt as _, query_vec};
use domain::upstream::{CommitId, ProposedSource};
use engine::marketplace_follow::{FollowedMarketplace, MarketplaceFollowWrite, marketplace_key};
use rusqlite::{Connection, OptionalExtension as _, params};
use std::collections::BTreeSet;

const MAX_PLUGIN_NAME: usize = 128;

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

pub(super) fn follow(
    connection: &Connection,
    catalog: &ProposedSource,
    at_ms: i64,
    read: Option<&(CommitId, BTreeSet<String>)>,
) -> Result<(), LibraryError> {
    let catalog_json = serde_json::to_string(catalog)
        .map_err(|error| LibraryError::Invalid(format!("could not encode marketplace: {error}")))?;
    let (commit, plugins) = match read {
        Some((commit, plugins)) => (Some(commit.as_str()), Some(names_json(plugins)?)),
        None => (None, None),
    };
    connection
        .execute(
            "INSERT INTO followed_marketplaces
                 (marketplace_key, catalog_json, followed_at_ms, catalog_commit,
                  catalog_plugins_json, seen_plugins_json)
             VALUES (?1, ?2, ?3, ?4, COALESCE(?5, '[]'), ?5)
             ON CONFLICT(marketplace_key) DO NOTHING",
            params![
                marketplace_key(catalog),
                catalog_json,
                at_ms.max(0),
                commit,
                plugins
            ],
        )
        .context("follow marketplace")?;
    Ok(())
}

impl LibraryStore {
    /// Follows every marketplace of an imported Library that holds no Resource, or none of them.
    pub(crate) fn follow_marketplaces(
        &mut self,
        followed: &[(ProposedSource, i64)],
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .context("begin following marketplaces")?;
        for (catalog, at_ms) in followed {
            follow(&transaction, catalog, *at_ms, None)?;
        }
        transaction.commit().context("commit followed marketplaces")
    }

    pub fn followed_marketplaces(&self) -> Result<Vec<FollowedMarketplace>, LibraryError> {
        let rows = query_vec(
            &self.connection,
            "SELECT catalog_json, followed_at_ms, catalog_commit, catalog_plugins_json,
                    seen_plugins_json, checked_at_ms, notified_at_ms
             FROM followed_marketplaces ORDER BY followed_at_ms, marketplace_key",
            [],
            "read followed marketplaces",
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                    row.get::<_, Option<i64>>(6)?,
                ))
            },
        )?;
        let mut followed = Vec::new();
        for (catalog, followed_at_ms, commit, plugins, seen, checked_at_ms, notified_at_ms) in rows
        {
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
            } => follow(&self.connection, catalog, *at_ms, read.as_ref())?,
            MarketplaceFollowWrite::Unfollow { .. } => {
                self.connection
                    .execute(
                        "DELETE FROM followed_marketplaces WHERE marketplace_key = ?1",
                        params![key],
                    )
                    .context("unfollow marketplace")?;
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
                    .context("record marketplace read")?;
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
                    .context("read seen plugins")?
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
                    .context("record seen plugins")?;
            }
            MarketplaceFollowWrite::Notified { at_ms, .. } => {
                self.connection
                    .execute(
                        "UPDATE followed_marketplaces SET notified_at_ms = ?2
                         WHERE marketplace_key = ?1",
                        params![key, (*at_ms).max(0)],
                    )
                    .context("record marketplace notification")?;
            }
        }
        Ok(())
    }
}
