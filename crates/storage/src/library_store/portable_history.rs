//! A Library's history in its Library file: every published revision with its bytes, and each
//! Resource's head. Export Library reads them; Import Library pins the bytes and inserts the rows
//! as they are, so revision identities, parents, origins, and heads survive the move.

use super::revisions::{flush_revision_publication, insert_revision, pin_manifest_bytes};
use super::{LibraryError, LibraryStore, PortablePaths, PreparedRevisionPublication, sqlite_error};
use domain::identifiers::{ResourceId, RevisionId};
use domain::library::Project;
use domain::lineage::RevisionParents;
use domain::resource::{ResourceFile, Scope};
use domain::revision::{ResourceRevision, RevisionOrigin};
use engine::canonical_bundle::CanonicalBundle;
use rusqlite::{Transaction, params};
use std::collections::HashMap;
use std::path::Path;

/// One published revision as a Library file carries it: the revision with its stored origin, and
/// its verified bytes.
#[derive(Clone, Debug)]
pub(crate) struct ExportedRevision {
    pub(crate) revision: ResourceRevision,
    pub(crate) files: Vec<(ResourceFile, Vec<u8>)>,
}

/// A Library file's history: its revisions in publication order and the head of each Resource.
pub(crate) type ExportedHistory = (Vec<ExportedRevision>, Vec<(ResourceId, RevisionId)>);

/// Imported revisions, parents before children, and the head of each imported Resource.
#[derive(Clone, Debug, Default)]
pub(crate) struct ImportedHistory {
    revisions: Vec<ResourceRevision>,
    heads: Vec<(ResourceId, RevisionId)>,
}

impl LibraryStore {
    /// Every published revision, Resource by Resource in publication order (so parents come
    /// before their children), each with its stored origin and verified bytes, and the head of
    /// every Resource, written so they name no machine (see [`without_machine_paths`]).
    ///
    /// # Errors
    ///
    /// Returns a storage, decode, or digest error when a revision or its pinned bytes cannot be
    /// read.
    pub(crate) fn exported_history(
        &self,
        projects: &[Project],
    ) -> Result<ExportedHistory, LibraryError> {
        let history = self.stored_history()?;
        let heads = self.resource_heads()?;
        without_machine_paths(history, heads, &self.portable_paths(projects)?)
    }

    fn stored_history(&self) -> Result<Vec<ExportedRevision>, LibraryError> {
        let rows = self
            .connection
            .prepare(
                "SELECT revision.revision_id, revision.origin_json
                 FROM resource_revisions AS revision
                 WHERE NOT EXISTS (SELECT 1 FROM unpublished_revisions AS attempt
                                   WHERE attempt.revision_id = revision.revision_id)
                   AND NOT EXISTS (SELECT 1 FROM saved_copy_revisions AS saved
                                   WHERE saved.revision_id = revision.revision_id)
                 ORDER BY revision.resource_id, revision.publication_order",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read the Library's revisions", source))?;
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
                let revision = self.resource_revision(&revision_id)?.with_origin(origin);
                let files = self.revision_file_bytes(&revision)?;
                Ok(ExportedRevision { revision, files })
            })
            .collect()
    }

    /// The head of every Resource.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or a validation error for a malformed stored identity.
    pub(crate) fn resource_heads(&self) -> Result<Vec<(ResourceId, RevisionId)>, LibraryError> {
        let rows = self
            .connection
            .prepare("SELECT resource_id, revision_id FROM resource_heads ORDER BY resource_id")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read Resource heads", source))?;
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

    /// Pins every imported revision's bytes and returns the publication that inserts the
    /// revisions as they are and selects `heads`.
    ///
    /// # Errors
    ///
    /// Returns a validation or filesystem error when a revision's bytes cannot be pinned.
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
            changes: Vec::new(),
            upstream: Vec::new(),
            meta: Vec::new(),
            imported: Some(ImportedHistory {
                revisions: revisions
                    .into_iter()
                    .map(|(revision, _)| revision)
                    .collect(),
                heads,
            }),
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
    history: Vec<ExportedRevision>,
    heads: Vec<(ResourceId, RevisionId)>,
    paths: &PortablePaths,
) -> Result<ExportedHistory, LibraryError> {
    let invalid = |error| LibraryError::Validation(Box::new(error));
    let mut renamed: HashMap<RevisionId, RevisionId> = HashMap::new();
    let mut portable = Vec::with_capacity(history.len());
    for ExportedRevision { revision, files } in history {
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
            revision: revision.with_origin(origin),
            files,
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

/// Inserts the imported revisions in order and selects each imported Resource's head. A Resource
/// that already has a head refuses the import: it only goes into a new Library.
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
            .map_err(|source| sqlite_error("select an imported Resource head", source))?;
    }
    Ok(())
}
