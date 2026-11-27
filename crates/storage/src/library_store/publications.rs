//! Publications: Skills published into marketplace clones, as machine-local rows outside
//! authority, like followed marketplaces. A clone path names a folder on this Mac, so they are
//! never exported or synced. Deleting a Skill deletes its rows (by cascade); the clone is never
//! touched.

use super::{LibraryError, LibraryStore, sqlite_error};
use domain::identifiers::{BundleDigest, ResourceId, RevisionId};
use engine::publication::{Publication, PublicationLayout, PublicationWrite};
use rusqlite::params;
use std::path::PathBuf;

fn clone_path_text(path: &std::path::Path) -> Result<&str, LibraryError> {
    path.to_str()
        .filter(|text| path.is_absolute() && !text.is_empty())
        .ok_or_else(|| {
            LibraryError::Invalid("a marketplace clone path must be absolute UTF-8".into())
        })
}

impl LibraryStore {
    /// Every publication, newest first.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that cannot be read back.
    pub fn publications(&self) -> Result<Vec<Publication>, LibraryError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT resource_id, clone_path, remote_identity, skill_path, layout,
                        created_by_kitling, revision_id, files_digest, published_at_ms
                 FROM marketplace_publications
                 ORDER BY published_at_ms DESC, resource_id, clone_path",
            )
            .map_err(|source| sqlite_error("prepare publications", source))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)? != 0,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .map_err(|source| sqlite_error("read publications", source))?;
        let validation = |error| LibraryError::Validation(Box::new(error));
        rows.into_iter()
            .map(
                |(
                    resource_id,
                    clone_path,
                    remote_identity,
                    skill_path,
                    layout,
                    created_by_kitling,
                    revision_id,
                    files_digest,
                    published_at_ms,
                )| {
                    Ok(Publication {
                        resource_id: ResourceId::try_new(resource_id).map_err(validation)?,
                        clone_path: PathBuf::from(clone_path),
                        remote_identity,
                        skill_path,
                        layout: PublicationLayout::parse(&layout).ok_or_else(|| {
                            LibraryError::Invalid(format!("unknown publication layout {layout}"))
                        })?,
                        created_by_kitling,
                        revision_id: RevisionId::try_new(revision_id).map_err(validation)?,
                        files_digest: BundleDigest::try_new(files_digest).map_err(validation)?,
                        published_at_ms,
                    })
                },
            )
            .collect()
    }

    /// Records or forgets one publication.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for a clone path that is not absolute UTF-8, a not-found
    /// error when the Skill is not in the Library, and a storage error otherwise.
    pub fn record_publication(&self, write: &PublicationWrite) -> Result<(), LibraryError> {
        match write {
            PublicationWrite::Record(publication) => {
                let known = self
                    .connection
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)",
                        params![publication.resource_id.as_str()],
                        |row| row.get::<_, bool>(0),
                    )
                    .map_err(|source| sqlite_error("read the published Skill", source))?;
                if !known {
                    return Err(LibraryError::NotFound(format!(
                        "resource {} was not found",
                        publication.resource_id
                    )));
                }
                self.connection
                    .execute(
                        "INSERT INTO marketplace_publications
                             (resource_id, clone_path, remote_identity, skill_path, layout,
                              created_by_kitling, revision_id, files_digest, published_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                         ON CONFLICT(resource_id, clone_path) DO UPDATE SET
                             remote_identity = excluded.remote_identity,
                             skill_path = excluded.skill_path,
                             layout = excluded.layout,
                             created_by_kitling =
                                 max(created_by_kitling, excluded.created_by_kitling),
                             revision_id = excluded.revision_id,
                             files_digest = excluded.files_digest,
                             published_at_ms = excluded.published_at_ms",
                        params![
                            publication.resource_id.as_str(),
                            clone_path_text(&publication.clone_path)?,
                            publication.remote_identity,
                            publication.skill_path,
                            publication.layout.as_str(),
                            i64::from(publication.created_by_kitling),
                            publication.revision_id.as_str(),
                            publication.files_digest.as_str(),
                            publication.published_at_ms.max(0)
                        ],
                    )
                    .map_err(|source| sqlite_error("record publication", source))?;
            }
            PublicationWrite::Forget {
                resource_id,
                clone_path,
            } => {
                self.connection
                    .execute(
                        "DELETE FROM marketplace_publications
                         WHERE resource_id = ?1 AND clone_path = ?2",
                        params![resource_id.as_str(), clone_path_text(clone_path)?],
                    )
                    .map_err(|source| sqlite_error("forget publication", source))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publication(
        resource_id: &str,
        clone: &str,
        at_ms: i64,
    ) -> Result<Publication, Box<dyn std::error::Error>> {
        Ok(Publication {
            resource_id: ResourceId::try_new(resource_id)?,
            clone_path: PathBuf::from(clone),
            remote_identity: Some("github.com/acme/team-plugins".into()),
            skill_path: "skills/notes".into(),
            layout: PublicationLayout::Bundle,
            created_by_kitling: false,
            revision_id: RevisionId::try_new("revision-1")?,
            files_digest: BundleDigest::try_new(format!("sha256:{}", "a".repeat(64)))?,
            published_at_ms: at_ms,
        })
    }

    fn resource_id(store: &LibraryStore) -> Result<String, Box<dyn std::error::Error>> {
        Ok(store
            .connection
            .query_row("SELECT id FROM resources LIMIT 1", [], |row| row.get(0))?)
    }

    fn store_with_a_skill()
    -> Result<(tempfile::TempDir, LibraryStore, String), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        crate::authoring::ResourceAuthoring::default().create_resource(
            root.path(),
            crate::test_support::skill_input("Notes", "# Notes\n"),
        )?;
        let store = LibraryStore::open(root.path())?;
        let id = resource_id(&store)?;
        Ok((root, store, id))
    }

    #[test]
    fn a_publication_is_replaced_per_clone_and_listed_newest_first()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_root, store, id) = store_with_a_skill()?;
        store.record_publication(&PublicationWrite::Record(Box::new(Publication {
            created_by_kitling: true,
            ..publication(&id, "/clones/team", 1)?
        })))?;
        store.record_publication(&PublicationWrite::Record(Box::new(publication(
            &id,
            "/clones/other",
            2,
        )?)))?;
        let republished = Publication {
            revision_id: RevisionId::try_new("revision-2")?,
            ..publication(&id, "/clones/team", 3)?
        };
        store.record_publication(&PublicationWrite::Record(Box::new(republished.clone())))?;
        assert_eq!(
            store.publications()?,
            vec![
                Publication {
                    created_by_kitling: true,
                    ..republished
                },
                publication(&id, "/clones/other", 2)?,
            ],
            "one row per clone, newest first; a bundle Kitling created stays its own"
        );
        store.record_publication(&PublicationWrite::Forget {
            resource_id: ResourceId::try_new(id)?,
            clone_path: PathBuf::from("/clones/other"),
        })?;
        assert_eq!(store.publications()?.len(), 1);
        Ok(())
    }

    #[test]
    fn publications_live_in_a_plural_table() -> Result<(), Box<dyn std::error::Error>> {
        let (_root, store, _id) = store_with_a_skill()?;
        let tables = store
            .connection
            .prepare(
                "SELECT name FROM sqlite_master
                 WHERE type IN ('table', 'index') AND name LIKE 'marketplace_publications%'
                 ORDER BY name",
            )?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        assert_eq!(
            tables,
            [
                "marketplace_publications",
                "marketplace_publications_remote_idx"
            ]
        );
        Ok(())
    }

    #[test]
    fn a_publication_needs_a_skill_in_the_library_and_an_absolute_clone()
    -> Result<(), Box<dyn std::error::Error>> {
        let (_root, store, id) = store_with_a_skill()?;
        let unknown = store.record_publication(&PublicationWrite::Record(Box::new(publication(
            "resource-unknown",
            "/clones/team",
            1,
        )?)));
        assert!(
            matches!(unknown, Err(LibraryError::NotFound(_))),
            "{unknown:?}"
        );
        let relative = store.record_publication(&PublicationWrite::Record(Box::new(publication(
            &id,
            "clones/team",
            1,
        )?)));
        assert!(
            matches!(relative, Err(LibraryError::Invalid(_))),
            "{relative:?}"
        );
        assert!(store.publications()?.is_empty());
        Ok(())
    }
}
