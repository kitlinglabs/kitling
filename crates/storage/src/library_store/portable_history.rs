//! A Library's history in its Library file: every published revision with its bytes, and each
//! Resource's head. Export Library reads them, one revision's bytes at a time; Import Library
//! pins the bytes and inserts the rows as they are, so revision identities, parents, origins, and
//! heads survive the move.

use super::SqliteResultExt as _;
use super::revisions::{flush_revision_publication, insert_revision, pin_manifest_bytes};
use super::{LibraryError, LibraryStore, PortablePaths, PreparedRevisionPublication};
use domain::identifiers::{ResourceId, RevisionId};
use domain::library::Project;
use domain::lineage::RevisionParents;
use domain::resource::{ResourceFile, Scope};
use domain::revision::{ResourceRevision, RevisionOrigin};
use engine::canonical_bundle::CanonicalBundle;
use rusqlite::{Transaction, params};
use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Debug)]
pub(crate) struct ExportedRevision {
    /// The identity it is stored under; the exported one differs when a machine path was removed.
    pub(crate) stored_id: RevisionId,
    pub(crate) revision: ResourceRevision,
}

pub(crate) type ExportedHistory = (Vec<ExportedRevision>, Vec<(ResourceId, RevisionId)>);

#[derive(Clone, Debug, Default)]
pub(crate) struct ImportedHistory {
    revisions: Vec<ResourceRevision>,
    heads: Vec<(ResourceId, RevisionId)>,
}

impl LibraryStore {
    pub(crate) fn exported_history(
        &self,
        projects: &[Project],
    ) -> Result<ExportedHistory, LibraryError> {
        let history = self.stored_history()?;
        let heads = self.resource_heads()?;
        without_machine_paths(history, heads, &self.portable_paths(projects)?)
    }

    pub(crate) fn exported_files(
        &self,
        exported: &ExportedRevision,
    ) -> Result<Vec<(ResourceFile, Vec<u8>)>, LibraryError> {
        self.revision_file_bytes(&self.resource_revision(&exported.stored_id)?)
    }

    fn stored_history(&self) -> Result<Vec<ResourceRevision>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT revision.revision_id, revision.origin_json
             FROM resource_revisions AS revision
             WHERE NOT EXISTS (SELECT 1 FROM unpublished_revisions AS attempt
                               WHERE attempt.revision_id = revision.revision_id)
               AND NOT EXISTS (SELECT 1 FROM saved_copy_revisions AS saved
                               WHERE saved.revision_id = revision.revision_id)
             ORDER BY revision.resource_id, revision.publication_order",
            [],
            "read the Library's revisions",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?;
        rows.into_iter()
            .map(|(revision_id, origin)| {
                let revision_id = RevisionId::try_new(revision_id)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                let origin = origin
                    .map(|origin| serde_json::from_str::<RevisionOrigin>(&origin))
                    .transpose()
                    .map_err(|error| {
                        LibraryError::Invalid(format!(
                            "stored revision origin is unreadable: {error}"
                        ))
                    })?;
                Ok(self.resource_revision(&revision_id)?.with_origin(origin))
            })
            .collect()
    }

    pub(crate) fn resource_heads(&self) -> Result<Vec<(ResourceId, RevisionId)>, LibraryError> {
        let rows = super::query_vec(
            &self.connection,
            "SELECT resource_id, revision_id FROM resource_heads ORDER BY resource_id",
            [],
            "read Resource heads",
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?;
        rows.into_iter()
            .map(|(resource_id, revision_id)| {
                Ok((
                    ResourceId::try_new(resource_id)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                    RevisionId::try_new(revision_id)
                        .map_err(|error| LibraryError::Validation(Box::new(error)))?,
                ))
            })
            .collect()
    }

    pub(crate) fn prepare_imported_history(
        &self,
        revisions: Vec<(ResourceRevision, CanonicalBundle)>,
        heads: Vec<(ResourceId, RevisionId)>,
    ) -> Result<PreparedRevisionPublication, LibraryError> {
        for (revision, bundle) in &revisions {
            pin_manifest_bytes(
                &self.data_root,
                &revision.resource_id,
                &revision.files,
                revision.revision_id(),
                bundle,
            )?;
        }
        if !revisions.is_empty() {
            flush_revision_publication(&self.data_root)?;
        }
        Ok(PreparedRevisionPublication {
            imported: Some(ImportedHistory {
                revisions: revisions
                    .into_iter()
                    .map(|(revision, _)| revision)
                    .collect(),
                heads,
            }),
            ..PreparedRevisionPublication::default()
        })
    }
}

/// Rewrites a history so it names no machine. Revisions written before provenance was portable
/// may hold an absolute native path; it becomes its portable form (`~/…` under the Harness
/// home, relative under a Project root, otherwise the file name), as new revisions record it.
/// Provenance is part of a revision's identity, so such a revision is sealed again, and every
/// descendant with it (its parents changed); heads and Restored origins follow the new
/// identities. Origins are display metadata and are rewritten in place.
pub(crate) fn without_machine_paths(
    history: Vec<ResourceRevision>,
    heads: Vec<(ResourceId, RevisionId)>,
    paths: &PortablePaths,
) -> Result<ExportedHistory, LibraryError> {
    let invalid = |error| LibraryError::Validation(Box::new(error));
    let mut renamed: HashMap<RevisionId, RevisionId> = HashMap::new();
    let mut portable = Vec::with_capacity(history.len());
    for revision in history {
        let stored_id = revision.revision_id().clone();
        let origin = revision.origin().cloned().map(|origin| match origin {
            RevisionOrigin::AdoptedFromSource { path } if Path::new(&path).is_absolute() => {
                RevisionOrigin::AdoptedFromSource {
                    path: paths.source_path(&path, Scope::User, None),
                }
            }
            RevisionOrigin::EditedInHarness { harness, path } if Path::new(&path).is_absolute() => {
                RevisionOrigin::EditedInHarness {
                    harness,
                    path: paths.source_path(&path, Scope::User, None),
                }
            }
            RevisionOrigin::Restored { from_revision_id } => RevisionOrigin::Restored {
                from_revision_id: renamed
                    .get(&from_revision_id)
                    .cloned()
                    .unwrap_or(from_revision_id),
            },
            origin => origin,
        });
        let names_a_machine = revision
            .provenance
            .sources
            .iter()
            .any(|source| Path::new(&source.logical_path).is_absolute());
        let parent_renamed = revision
            .parents
            .as_slice()
            .iter()
            .any(|parent| renamed.contains_key(parent));
        let revision = if names_a_machine || parent_renamed {
            let (old_id, mut content) = revision.into_parts();
            for source in &mut content.provenance.sources {
                source.logical_path = paths.source_path(
                    &source.logical_path,
                    source.scope,
                    source.project_id.as_deref(),
                );
            }
            content.parents = RevisionParents::try_new(
                content
                    .parents
                    .as_slice()
                    .iter()
                    .map(|parent| renamed.get(parent).unwrap_or(parent).clone())
                    .collect(),
            )
            .map_err(invalid)?;
            let sealed = ResourceRevision::seal(content).map_err(invalid)?;
            renamed.insert(old_id, sealed.revision_id().clone());
            sealed
        } else {
            revision
        };
        portable.push(ExportedRevision {
            stored_id,
            revision: revision.with_origin(origin),
        });
    }
    let heads = heads
        .into_iter()
        .map(|(resource_id, head)| {
            let head = renamed.get(&head).cloned().unwrap_or(head);
            (resource_id, head)
        })
        .collect();
    Ok((portable, heads))
}

pub(super) fn insert_imported_history(
    transaction: &Transaction<'_>,
    imported: &ImportedHistory,
) -> Result<(), LibraryError> {
    for revision in &imported.revisions {
        insert_revision(transaction, revision)?;
    }
    for (resource_id, revision_id) in &imported.heads {
        transaction
            .execute(
                "INSERT INTO resource_heads (resource_id, revision_id) VALUES (?1, ?2)",
                params![resource_id.as_str(), revision_id.as_str()],
            )
            .context("select an imported Resource head")?;
    }
    Ok(())
}
