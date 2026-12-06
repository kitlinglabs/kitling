//! Pinning, verifying, publishing, and materializing immutable resource revisions.

use super::authority_metadata::{
    authority_status_counts, metadata_summary_from_snapshot, replace_resource_metadata,
    revision_summary_from_resource, upsert_resource_metadata,
};
use super::timestamps::timestamp_ms;
use super::{
    AUTHORITY_OPERATION_KEY, LibraryStore, PreparedRevisionChange, PreparedRevisionPublication,
    REVISION_FILES_DIR, REVISIONS_DIR, RevisionOrigins, commit_error, file_verification,
    installation_history, installations, meta_set, native_sources, projects, resource_authority,
    sqlite_error, targets,
};
use crate::{
    LibraryError, LibraryMetadataSummary, load_resource_files, revision_content_from_summary,
    validate_resource_id_shape, verify_resource_files_cached,
};
use domain::bundle_digest::is_prefixed_sha256;
use domain::digest::sha256_hex;
use domain::revision::RevisionOrigin;
use domain::{
    identifiers::{BundleDigest, CanonicalRelativePath, ResourceId, RevisionId},
    library::{CURRENT_PORTABLE_PACKAGE_VERSION, LibrarySnapshot, PortablePackageVersion, Project},
    lineage::{ResourceHead, RevisionParents},
    resource::Resource,
    revision::ResourceRevision,
};
use engine::read_models::{RevisionFileContent, RevisionFiles};
use rusqlite::OptionalExtension as _;
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl LibraryStore {
    /// Publishes a complete typed library snapshot as the authoritative `SQLite` state.
    ///
    /// The caller must already hold the library write lock and must have committed any
    /// canonical bundle changes before calling this method. Existing authority rows are merged by
    /// identity so unknown authority fields survive typed authoring updates. Portable package
    /// state is neither read nor written by this path.
    ///
    /// A successful return confirms the verified `SQLite` publication; callers that need a hydrated
    /// typed snapshot must explicitly call [`Self::authoritative_snapshot`] afterward.
    ///
    /// # Errors
    ///
    /// Returns an error without changing `SQLite` when the snapshot, authority rows, or canonical
    /// bundles are invalid.
    pub fn publish_authoritative_snapshot(
        &mut self,
        snapshot: &LibrarySnapshot,
        operation_id: &str,
    ) -> Result<(), LibraryError> {
        self.publish_authoritative_snapshot_with_origins(
            snapshot,
            operation_id,
            &RevisionOrigins::default(),
        )
    }

    /// Publishes `snapshot` where only the Resource `resource_id` may differ from what is stored,
    /// besides the snapshot's Projects, Targets, receipts and history, which replace the stored
    /// ones: that Resource's files are verified and its row (with its native sources) written,
    /// and no other Resource is read or verified again. A change that leaves one Resource's
    /// metadata (an availability removal: its receipts, sources and history) costs one
    /// Resource, not the Library.
    ///
    /// The caller holds the library write lock, as for [`Self::publish_authoritative_snapshot`],
    /// and every other Resource in `snapshot` is as stored (its rows are not written).
    ///
    /// # Errors
    ///
    /// Returns an error without changing `SQLite` when the Resource is not in `snapshot`, its
    /// files or authority rows are invalid, or the metadata transaction fails.
    pub fn publish_authoritative_resource(
        &mut self,
        snapshot: &LibrarySnapshot,
        resource_id: &str,
        operation_id: &str,
    ) -> Result<(), LibraryError> {
        let resource = snapshot
            .resources
            .iter()
            .find(|resource| resource.id == resource_id)
            .ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "Resource {resource_id} is absent from its snapshot"
                ))
            })?;
        let prepared = self.prepare_resource_revision(
            &snapshot.projects,
            resource,
            &RevisionOrigins::default(),
        )?;
        self.publish_resource_revision_prepared(snapshot, resource, operation_id, &prepared)
    }

    /// Publishes `snapshot`'s Projects, Targets, receipts and history, which replace the stored
    /// ones, with every Resource as stored: no Resource row is written or its files verified. A
    /// run of receipt removals (each a copy Kitling wrote, none changing its Resource) is one
    /// such publication.
    ///
    /// The caller holds the library write lock, as for [`Self::publish_authoritative_snapshot`],
    /// and every Resource in `snapshot` is as stored.
    ///
    /// # Errors
    ///
    /// Returns an error without changing `SQLite` when the authority rows are invalid or the
    /// metadata transaction fails.
    pub fn publish_authoritative_receipts(
        &mut self,
        snapshot: &LibrarySnapshot,
        operation_id: &str,
    ) -> Result<(), LibraryError> {
        if operation_id.trim().is_empty() {
            return Err(LibraryError::Invalid(
                "authoritative publication operation id must not be empty".into(),
            ));
        }
        let metadata = metadata_summary_from_snapshot(snapshot);
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin receipt publication", source))?;
        let prepared = PreparedRevisionPublication {
            changes: Vec::new(),
            upstream: Vec::new(),
            meta: Vec::new(),
            imported: None,
        };
        commit_publication(
            transaction,
            &prepared,
            snapshot,
            &metadata,
            operation_id,
            PublicationKind::Receipts,
        )?;
        Ok(())
    }

    /// Publishes a snapshot, recording `origins` on every revision it appends.
    ///
    /// # Errors
    ///
    /// Returns the errors described by [`Self::publish_authoritative_snapshot`].
    pub(crate) fn publish_authoritative_snapshot_with_origins(
        &mut self,
        snapshot: &LibrarySnapshot,
        operation_id: &str,
        origins: &RevisionOrigins,
    ) -> Result<(), LibraryError> {
        let prepared = self.prepare_revision_publication(snapshot, origins)?;
        self.publish_authoritative_snapshot_prepared(snapshot, operation_id, &prepared)
    }

    /// Verifies and durably pins every changed canonical bundle before authority publication.
    ///
    /// # Errors
    ///
    /// Returns a validation or filesystem error without selecting a new Resource head.
    pub(crate) fn prepare_revision_publication(
        &self,
        snapshot: &LibrarySnapshot,
        origins: &RevisionOrigins,
    ) -> Result<PreparedRevisionPublication, LibraryError> {
        validate_revision_snapshot(snapshot)?;
        let device_id = self.device_id()?;
        let paths = self.portable_paths(&snapshot.projects)?;
        let mut changes = Vec::new();
        for resource in &snapshot.resources {
            let summary = &revision_summary_from_resource(resource, &paths);
            let resource_id = ResourceId::try_new(summary.resource_id.clone())
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            let expected_head = self
                .resource_head(&resource_id)?
                .map(|head| head.revision_id);
            let parent_digest = if let Some(head) = &expected_head {
                // `resource_head` has already verified the pinned head bytes; an unchanged
                // Resource needs no second pass.
                let current = self.resource_revision(head)?;
                if revision_content_matches_summary(&current, summary) {
                    continue;
                }
                Some(current.bundle_digest.clone())
            } else {
                None
            };
            let parents = expected_head
                .clone()
                .map_or_else(RevisionParents::initial, RevisionParents::ordinary);
            let revision =
                revision_content_from_summary(summary, Some(device_id.clone()), parents, true)
                    .and_then(ResourceRevision::seal)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?
                    .with_origin(origin_for_change(
                        origins.for_resource(&summary.resource_id, &paths),
                        parent_digest.as_ref(),
                        &summary.bundle_digest,
                    ));
            pin_revision_bundle(&self.data_root, resource, revision.revision_id())?;
            changes.push(PreparedRevisionChange {
                expected_head,
                revision,
                existing: false,
            });
        }
        if !changes.is_empty() {
            flush_revision_publication(&self.data_root)?;
        }
        Ok(PreparedRevisionPublication {
            changes,
            upstream: Vec::new(),
            meta: Vec::new(),
            imported: None,
        })
    }

    /// Verifies and pins one Resource revision without scanning unrelated Resource metadata.
    ///
    /// This is the narrow publication path used by the ordinary editor commit. Batch imports and
    /// recovery workflows continue to use the full-snapshot preparer because they intentionally
    /// change more than one aggregate.
    pub(crate) fn prepare_resource_revision(
        &self,
        projects: &[Project],
        resource: &Resource,
        origins: &RevisionOrigins,
    ) -> Result<PreparedRevisionPublication, LibraryError> {
        resource
            .validate()
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let device_id = self.device_id()?;
        let paths = self.portable_paths(projects)?;
        let summary = revision_summary_from_resource(resource, &paths);
        let resource_id = resource.id.clone();
        let resource_id = ResourceId::try_new(resource_id)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let expected_head = self
            .resource_head(&resource_id)?
            .map(|head| head.revision_id);
        let parent_digest = if let Some(head) = &expected_head {
            let current = self.resource_revision(head)?;
            if revision_content_matches_summary(&current, &summary) {
                return Ok(PreparedRevisionPublication {
                    changes: Vec::new(),
                    upstream: Vec::new(),
                    meta: Vec::new(),
                    imported: None,
                });
            }
            Some(current.bundle_digest.clone())
        } else {
            None
        };
        let parents = expected_head
            .clone()
            .map_or_else(RevisionParents::initial, RevisionParents::ordinary);
        let revision = revision_content_from_summary(&summary, Some(device_id), parents, true)
            .and_then(ResourceRevision::seal)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?
            .with_origin(origin_for_change(
                origins.for_resource(&summary.resource_id, &paths),
                parent_digest.as_ref(),
                &summary.bundle_digest,
            ));
        pin_revision_bundle(&self.data_root, resource, revision.revision_id())?;
        flush_revision_publication(&self.data_root)?;
        Ok(PreparedRevisionPublication {
            changes: vec![PreparedRevisionChange {
                expected_head,
                revision,
                existing: false,
            }],
            upstream: Vec::new(),
            meta: Vec::new(),
            imported: None,
        })
    }

    /// Publishes a snapshot whose changed bundles have already been durably pinned.
    ///
    /// # Errors
    ///
    /// Returns an error without changing `SQLite` when validation, head preconditions, or the
    /// atomic metadata transaction fails.
    pub(crate) fn publish_authoritative_snapshot_prepared(
        &mut self,
        snapshot: &LibrarySnapshot,
        operation_id: &str,
        prepared: &PreparedRevisionPublication,
    ) -> Result<(), LibraryError> {
        if operation_id.trim().is_empty() {
            return Err(LibraryError::Invalid(
                "authoritative publication operation id must not be empty".into(),
            ));
        }
        validate_revision_snapshot(snapshot)?;
        let changed = prepared
            .changes
            .iter()
            .map(|change| change.revision.resource_id.as_str())
            .collect::<HashSet<_>>();
        let mut persisted_resources = Vec::with_capacity(snapshot.resources.len());
        let mut verified = Vec::new();
        for resource in &snapshot.resources {
            // Changed Resources are re-read in full; an unchanged Resource rehashes only files
            // whose stat tuple differs from their last verified bytes.
            if changed.contains(resource.id.as_str()) {
                load_resource_files(&self.data_root, resource)?;
            } else {
                verify_resource_files_cached(
                    &self.data_root,
                    resource,
                    &self.connection,
                    &mut verified,
                )?;
            }
            let mut persisted = resource.clone();
            persisted.clear_entrypoint_content();
            persisted_resources.push(persisted);
        }

        let metadata = metadata_summary_from_snapshot(snapshot);

        for change in &prepared.changes {
            if !change.revision.content_available {
                return Err(LibraryError::Invalid(format!(
                    "prepared revision {} does not claim durable bytes",
                    change.revision.revision_id()
                )));
            }
            verify_pinned_revision(&self.data_root, &change.revision)?;
        }
        let record_roots = file_verification::RecordRoots::of(&self.data_root);

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin authoritative library publication", source))?;
        file_verification::record(&transaction, &verified);
        let retained_ids = metadata
            .resources
            .iter()
            .map(|resource| resource.id.as_str())
            .collect::<Vec<_>>();
        let removed_ids = file_verification::forget_removed_resources(
            &transaction,
            &record_roots,
            &retained_ids,
        )?;
        replace_resource_metadata(
            &transaction,
            &metadata.resources,
            Some(&persisted_resources),
        )?;
        let discarded = commit_publication(
            transaction,
            prepared,
            snapshot,
            &metadata,
            operation_id,
            PublicationKind::Snapshot,
        )?;
        // The rows are gone (their revisions cascaded with them), so the files go after the
        // commit: a crash in between leaves only files without rows, which nothing reads and
        // the maintenance sweep removes.
        remove_revision_files(&self.data_root, &removed_ids);
        super::attempts::remove_attempt_files(&self.data_root, &discarded);
        Ok(())
    }

    /// Publishes one Resource index row, its immutable revision, and shared authority metadata in
    /// one transaction. Unrelated Resource search rows and revision history remain untouched.
    ///
    /// The snapshot's Projects, Targets, receipts and history replace the stored ones; the
    /// schema's keys and constraints check them when the transaction commits.
    pub(crate) fn publish_resource_revision_prepared(
        &mut self,
        snapshot: &LibrarySnapshot,
        resource: &Resource,
        operation_id: &str,
        prepared: &PreparedRevisionPublication,
    ) -> Result<(), LibraryError> {
        if operation_id.trim().is_empty() {
            return Err(LibraryError::Invalid(
                "authoritative publication operation id must not be empty".into(),
            ));
        }
        if prepared.changes.len() > 1
            || prepared
                .changes
                .first()
                .is_some_and(|change| change.revision.resource_id.as_str() != resource.id)
        {
            return Err(LibraryError::Invalid(
                "incremental Resource publication has an invalid revision set".into(),
            ));
        }
        load_resource_files(&self.data_root, resource)?;
        let mut persisted = resource.clone();
        persisted.clear_entrypoint_content();
        let metadata = metadata_summary_from_snapshot(snapshot);
        let summary = metadata
            .resources
            .iter()
            .find(|summary| summary.id == resource.id)
            .ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "incremental Resource {} is absent from its snapshot",
                    resource.id
                ))
            })?;
        for change in &prepared.changes {
            verify_pinned_revision(&self.data_root, &change.revision)?;
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin incremental Resource publication", source))?;
        upsert_resource_metadata(&transaction, summary, &persisted)?;
        let discarded = commit_publication(
            transaction,
            prepared,
            snapshot,
            &metadata,
            operation_id,
            PublicationKind::Resource,
        )?;
        // Sibling attempts the publication discarded lose their files after the commit, as a
        // deleted Resource's do.
        super::attempts::remove_attempt_files(&self.data_root, &discarded);
        Ok(())
    }

    /// Returns a deterministic newest-first page of a Resource's published revisions: its
    /// history without the attempts no one published.
    ///
    /// # Errors
    ///
    /// Returns a storage or revision-payload decode error when the indexed history cannot be
    /// read safely.
    pub fn resource_revisions(
        &mut self,
        resource_id: &str,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        self.resource_revision_page(&resource_id, 0, limit)
    }

    /// [`Self::resource_revisions`] with the unpublished attempts among them, each marked
    /// ([`ResourceRevision::is_unpublished`]), in the same newest-first order. Saved copies are
    /// excluded; use [`Self::resource_revision_history`] for the full Version history.
    ///
    /// # Errors
    ///
    /// As [`Self::resource_revisions`].
    pub fn resource_revisions_including_unpublished(
        &mut self,
        resource_id: &str,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        resource_authority::read_revision_page(
            self,
            &resource_id,
            0,
            limit,
            resource_authority::HistoryScope::WithUnpublished,
        )
    }

    /// Full Version history of `resource_id`: published revisions, unpublished attempts
    /// ([`ResourceRevision::is_unpublished`]), and saved harness copies
    /// ([`ResourceRevision::is_saved_copy`]), in newest-first publication order.
    ///
    /// # Errors
    ///
    /// As [`Self::resource_revisions`].
    pub fn resource_revision_history(
        &mut self,
        resource_id: &str,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        let resource_id = ResourceId::try_new(resource_id.to_owned())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        resource_authority::read_revision_page(
            self,
            &resource_id,
            0,
            limit,
            resource_authority::HistoryScope::FullHistory,
        )
    }

    /// Returns a deterministic newest-first page of published revisions using the append-only
    /// local publication order. Unpublished attempts and saved copies are excluded.
    ///
    /// # Errors
    ///
    /// Returns a storage or revision-payload validation error.
    pub fn resource_revision_page(
        &mut self,
        resource_id: &ResourceId,
        offset: usize,
        limit: usize,
    ) -> Result<Vec<ResourceRevision>, LibraryError> {
        resource_authority::read_revision_page(
            self,
            resource_id,
            offset,
            limit,
            resource_authority::HistoryScope::PublishedOnly,
        )
    }

    /// The bundle digests of every recoverable revision of `resource_id` whose content the Library
    /// still holds (published revisions and saved harness copies): a copy matching one of them can
    /// be removed, since its bytes are recoverable. An unpublished attempt does not count:
    /// retention may prune it.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the revisions cannot be read.
    pub fn recoverable_bundle_digests(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Vec<String>, LibraryError> {
        let mut statement = self
            .connection
            .prepare_cached(
                "SELECT DISTINCT revision.bundle_digest FROM resource_revisions AS revision
                 WHERE revision.resource_id = ?1 AND revision.content_available = 1
                   AND NOT EXISTS (SELECT 1 FROM unpublished_revisions AS attempt
                                   WHERE attempt.revision_id = revision.revision_id)",
            )
            .map_err(|source| sqlite_error("prepare recoverable bundle digests", source))?;
        statement
            .query_map([resource_id.as_str()], |row| row.get(0))
            .map_err(|source| sqlite_error("query recoverable bundle digests", source))?
            .collect::<Result<Vec<String>, _>>()
            .map_err(|source| sqlite_error("decode recoverable bundle digest", source))
    }

    /// Whether a recoverable revision of `resource_id` has a file whose content digest is
    /// `digest`.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the revisions cannot be read.
    pub fn revision_holds_file(
        &self,
        resource_id: &ResourceId,
        digest: &str,
    ) -> Result<bool, LibraryError> {
        self.connection
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM resource_revisions AS revision,
                          json_each(revision.payload_json, '$.files') AS file
                     WHERE revision.resource_id = ?1 AND revision.content_available = 1
                       AND json_extract(file.value, '$.digest') = ?2
                       AND NOT EXISTS (SELECT 1 FROM unpublished_revisions AS attempt
                                       WHERE attempt.revision_id = revision.revision_id))",
                rusqlite::params![resource_id.as_str(), digest],
                |row| row.get(0),
            )
            .map_err(|source| sqlite_error("find a revision file digest", source))
    }

    /// Reads one immutable revision and hydrates its normalized parents.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the revision is absent or malformed.
    pub(crate) fn resource_revision(
        &self,
        revision_id: &RevisionId,
    ) -> Result<ResourceRevision, LibraryError> {
        resource_authority::read_revision(self, revision_id)
    }

    /// Where `revision_id`'s content came from, as history labels it: a published attempt
    /// reads as the agent's change. `None` for a revision recorded before origins.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::NotFound`] for an unknown revision, or a storage or decode error.
    pub fn revision_origin(
        &self,
        revision_id: &RevisionId,
    ) -> Result<Option<domain::revision::RevisionOrigin>, LibraryError> {
        resource_authority::read_revision_origin(self, revision_id)
    }

    /// Reads the verified files of one revision of `resource_id` for diffing.
    ///
    /// # Errors
    ///
    /// Returns [`LibraryError::NotFound`] for an unknown revision, [`LibraryError::Invalid`] for a
    /// revision of another Resource or one without local content, or a storage, filesystem, or
    /// digest error when its pinned bytes cannot be verified.
    pub fn revision_files(
        &self,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
    ) -> Result<RevisionFiles, LibraryError> {
        match self.revision_owner(revision_id)? {
            None => {
                return Err(LibraryError::NotFound(format!(
                    "resource revision {revision_id} was not found"
                )));
            }
            Some(owner) if owner != *resource_id => {
                return Err(LibraryError::Validation(Box::new(
                    domain::errors::ValidationError::new(
                        "The revision belongs to another Resource",
                        "revisionId",
                    ),
                )));
            }
            Some(_) => {}
        }
        let revision = self.resource_revision(revision_id)?;
        if !revision.content_available {
            return Err(LibraryError::Validation(Box::new(
                domain::errors::ValidationError::new(
                    "The revision has no local content",
                    "revisionId",
                ),
            )));
        }
        let files = self
            .revision_file_bytes(&revision)?
            .into_iter()
            .map(|(file, bytes)| engine::read_models::RevisionFile {
                content: String::from_utf8(bytes).map_or_else(
                    |error| RevisionFileContent::Binary(error.into_bytes()),
                    RevisionFileContent::Text,
                ),
                relative_path: file.relative_path,
                digest: file.digest,
                size: file.size,
                media_type: file.media_type,
                executable: file.executable,
            })
            .collect();
        Ok(RevisionFiles {
            resource_id: resource_id.clone(),
            revision_id: revision_id.clone(),
            bundle_digest: revision.bundle_digest.clone(),
            files,
        })
    }

    /// What `revision_id` of `resource_id` changed from the revision before it (its first
    /// parent): each file added, removed, or changed, with a bounded line diff, and the
    /// description when it changed. A first revision compares with nothing.
    ///
    /// # Errors
    ///
    /// As [`Self::revision_files`], for the revision or the one before it.
    pub fn revision_changes(
        &self,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
    ) -> Result<engine::revision_changes::RevisionChanges, LibraryError> {
        let after = self.revision_files(resource_id, revision_id)?;
        let revision = self.resource_revision(revision_id)?;
        let base = revision.parents.as_slice().first().cloned();
        let (before, base_description) = match &base {
            Some(parent) => (
                self.revision_files(resource_id, parent)?.files,
                Some(self.resource_revision(parent)?.description.clone()),
            ),
            None => (Vec::new(), None),
        };
        Ok(engine::revision_changes::compare_revisions(
            resource_id.clone(),
            Some(revision_id.clone()),
            base,
            &before,
            &after.files,
            base_description
                .as_deref()
                .map(|before| (before, revision.description.as_str())),
        ))
    }

    /// Returns the Resource that owns `revision_id`, or `None` when no such revision exists.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the stored identity is malformed.
    pub(crate) fn revision_owner(
        &self,
        revision_id: &RevisionId,
    ) -> Result<Option<ResourceId>, LibraryError> {
        self.connection
            .query_row(
                "SELECT resource_id FROM resource_revisions WHERE revision_id = ?1",
                params![revision_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("read revision owner", source))?
            .map(|resource_id| {
                ResourceId::try_new(resource_id)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))
            })
            .transpose()
    }

    /// Reads the verified pinned bytes of a revision whose content is available locally.
    ///
    /// Every file is bounded by the canonical per-file size limit and checked against its manifest
    /// digest, so the returned bytes are exactly the revision's content.
    ///
    /// # Errors
    ///
    /// Returns a validation error when the revision has no durable bytes, or a storage,
    /// filesystem, or digest error when its pinned bytes are absent or inconsistent.
    pub(crate) fn revision_file_bytes(
        &self,
        revision: &ResourceRevision,
    ) -> Result<Vec<(domain::resource::ResourceFile, Vec<u8>)>, LibraryError> {
        if !revision.content_available {
            return Err(LibraryError::Invalid(format!(
                "revision {} has no durable local content",
                revision.revision_id()
            )));
        }
        verify_pinned_revision_cached(&self.data_root, &self.connection, revision)?;
        let files_root = self.revision_files_root(
            revision.resource_id.as_str(),
            revision.revision_id().as_str(),
        )?;
        revision
            .files
            .iter()
            .map(|file| {
                let path = revision_confined_destination(&files_root, &file.relative_path)?;
                let bytes = crate::read_limited(&path, crate::MAX_FILE_BYTES)?;
                if sha256_hex(&bytes) != file.digest {
                    return Err(LibraryError::DigestMismatch { path });
                }
                Ok((file.clone(), bytes))
            })
            .collect()
    }

    /// Reads and validates the ordered normalized parents of one revision.
    ///
    /// # Errors
    ///
    /// Returns a storage error for missing, cross-Resource, or invalid parent edges.
    pub fn revision_parents(
        &self,
        revision_id: &RevisionId,
    ) -> Result<RevisionParents, LibraryError> {
        resource_authority::read_revision_parents(self, revision_id)
    }

    /// Reads the selected local head for one Resource.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the selected identity is malformed.
    pub fn resource_head(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<ResourceHead>, LibraryError> {
        resource_authority::read_head(self, resource_id)
    }

    /// Verifies and returns the immutable bytes state already pinned for one revision.
    ///
    /// # Errors
    ///
    /// Returns a storage, canonical-verification, or revision-filesystem error when the previously
    /// pinned snapshot is absent or inconsistent. This compatibility API does not mutate a
    /// revision or transition `content_available` from false to true.
    pub(crate) fn materialize_revision(
        &self,
        resource_id: &str,
        revision_id: &str,
    ) -> Result<ResourceRevision, LibraryError> {
        resource_authority::materialize_revision(self, resource_id, revision_id)
    }

    /// Returns the app-owned local byte root for a pinned revision.
    ///
    /// The returned path must not be treated as available until the associated revision reports
    /// `content_available = true` and its bytes pass verification.
    ///
    /// # Errors
    ///
    /// Returns a validation error for an unsafe identity.
    pub fn revision_files_root(
        &self,
        resource_id: &str,
        revision_id: &str,
    ) -> Result<PathBuf, LibraryError> {
        resource_authority::revision_files_root(self, resource_id, revision_id)
    }
}

pub(super) fn validate_revision_id(value: &RevisionId) -> Result<(), LibraryError> {
    revision_directory_name(value).map(|_| ())
}

/// Returns the on-disk directory name of a pinned revision.
///
/// `sha256:<hex>` becomes `sha256-<hex>` so the name stays a portable single path component.
pub(super) fn revision_directory_name(value: &RevisionId) -> Result<String, LibraryError> {
    if is_prefixed_sha256(value.as_str()) {
        Ok(value.as_str().replacen(':', "-", 1))
    } else {
        Err(LibraryError::Invalid(format!(
            "unsafe resource revision id {value:?}"
        )))
    }
}

fn ensure_revision_absent(path: &Path) -> Result<(), LibraryError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(LibraryError::Invalid(format!(
            "revision path already exists: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(LibraryError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn ensure_revision_directory(path: &Path, parent: &Path) -> Result<(), LibraryError> {
    if path != parent && !path.starts_with(parent) {
        return Err(LibraryError::Invalid(format!(
            "revision directory escaped its parent: {}",
            path.display()
        )));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(LibraryError::Invalid(format!(
            "revision directory is a symlink: {}",
            path.display()
        ))),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(LibraryError::Invalid(format!(
            "revision path is not a directory: {}",
            path.display()
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(|source| LibraryError::Write {
                path: path.to_path_buf(),
                source,
            })?;
            Ok(())
        }
        Err(source) => Err(LibraryError::Read {
            path: path.to_path_buf(),
            source,
        }),
    }
}

pub(super) fn ensure_revision_directory_tree(path: &Path, root: &Path) -> Result<(), LibraryError> {
    if !path.starts_with(root) {
        return Err(LibraryError::Invalid(format!(
            "revision file directory escaped its root: {}",
            path.display()
        )));
    }
    let relative = path.strip_prefix(root).map_err(|_| {
        LibraryError::Invalid(format!(
            "revision file directory escaped its root: {}",
            path.display()
        ))
    })?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(component) = component else {
            return Err(LibraryError::Invalid(format!(
                "unsafe revision directory component in {}",
                path.display()
            )));
        };
        current.push(component);
        ensure_revision_directory(&current, root)?;
    }
    Ok(())
}

pub(super) fn revision_confined_destination(
    root: &Path,
    relative: &str,
) -> Result<PathBuf, LibraryError> {
    let relative_path = CanonicalRelativePath::try_new(relative.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    Ok(root.join(relative_path.as_str()))
}

pub(super) fn write_revision_file(
    path: &Path,
    bytes: &[u8],
    executable: bool,
) -> Result<(), LibraryError> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|source| LibraryError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    file.write_all(bytes)
        .map_err(|source| LibraryError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(std::fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))
        .map_err(|source| LibraryError::Write {
            path: path.to_path_buf(),
            source,
        })?;
    }
    crate::durability::sync_file(&file).map_err(|source| LibraryError::Write {
        path: path.to_path_buf(),
        source,
    })
}

pub(super) fn sync_revision_directory(path: &Path) -> Result<(), LibraryError> {
    crate::durability::sync_directory(path).map_err(|source| LibraryError::Write {
        path: path.to_path_buf(),
        source,
    })
}

/// Removes the pinned revision files of Resources whose rows a committed publication deleted,
/// then syncs the revisions directory so the removal is durable.
///
/// Best effort: the publication has already committed, so a failure is logged rather than
/// reported, and [`sweep_orphan_revision_files`] removes what is left. Returns how many
/// Resource folders were removed.
fn remove_revision_files(data_root: &Path, resource_ids: &[String]) -> usize {
    let revisions_root = data_root.join(REVISIONS_DIR);
    let mut removed = 0_usize;
    for resource_id in resource_ids {
        if ResourceId::try_new(resource_id.clone()).is_err() {
            tracing::warn!(
                resource_id,
                "removed Resource id is not a safe path component"
            );
            continue;
        }
        let path = revisions_root.join(resource_id);
        // `remove_dir_all` removes a symlink itself, never what it points to.
        match fs::remove_dir_all(&path) {
            Ok(()) => removed += 1,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "revision files of a deleted Resource were not removed"
            ),
        }
    }
    if removed > 0
        && let Err(error) = sync_revision_directory(&revisions_root)
    {
        tracing::warn!(%error, "revisions directory was not synced after a removal");
    }
    removed
}

/// Removes every Resource folder under the revisions directory whose Resource has no row, and
/// every stage folder (`.<revision>.<uuid>.tmp`) left inside a kept one; returns how many
/// Resource folders went.
///
/// A folder without a row is left by a crash between a deleting commit and its file removal, or
/// between pinning a new Resource's first revision and its commit; a stage folder by a crash
/// before its rename. The caller holds the write session, so no publication is between those
/// steps now.
///
/// # Errors
///
/// Returns a read error when the revisions directory cannot be listed, or a storage error when
/// the Resource rows cannot be read.
pub(super) fn sweep_orphan_revision_files(
    data_root: &Path,
    connection: &Connection,
) -> Result<usize, LibraryError> {
    let revisions_root = data_root.join(REVISIONS_DIR);
    let entries = match fs::read_dir(&revisions_root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(LibraryError::Read {
                path: revisions_root,
                source,
            });
        }
    };
    let mut orphans = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| LibraryError::Read {
            path: revisions_root.clone(),
            source,
        })?;
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let has_row: bool = connection
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM resources WHERE id = ?1)")
            .and_then(|mut statement| statement.query_row(params![name], |row| row.get(0)))
            .map_err(|source| sqlite_error("look up revision folder Resource", source))?;
        if has_row {
            remove_stage_folders(&entry.path());
        } else {
            orphans.push(name);
        }
    }
    Ok(remove_revision_files(data_root, &orphans))
}

/// Removes the stage folders a crashed pin left in `resource_root`. Best effort: a folder that
/// cannot be listed or removed is logged and left for the next sweep.
fn remove_stage_folders(resource_root: &Path) {
    let entries = match fs::read_dir(resource_root) {
        Ok(entries) => entries,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(
                    path = %resource_root.display(),
                    %error,
                    "revision folder was not listed for stage folders"
                );
            }
            return;
        }
    };
    let mut removed = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let stage = name.starts_with('.')
            && Path::new(name)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("tmp"));
        if !stage {
            continue;
        }
        let path = entry.path();
        // `remove_dir_all` removes a symlink itself, never what it points to.
        match fs::remove_dir_all(&path) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                path = %path.display(),
                %error,
                "revision stage folder was not removed"
            ),
        }
    }
    if removed && let Err(error) = sync_revision_directory(resource_root) {
        tracing::warn!(%error, "revision folder was not synced after removing stage folders");
    }
}

/// Every changed revision is staged and submitted before this single device barrier.
pub(super) fn flush_revision_publication(data_root: &Path) -> Result<(), LibraryError> {
    sync_revision_directory(&data_root.join(REVISIONS_DIR))?;
    crate::durability::full_sync_directory(data_root).map_err(|source| LibraryError::Write {
        path: data_root.to_path_buf(),
        source,
    })
}

pub(super) fn pin_revision_bundle(
    data_root: &Path,
    resource: &Resource,
    revision_id: &RevisionId,
) -> Result<(), LibraryError> {
    validate_revision_id(revision_id)?;
    let bundle = load_resource_files(data_root, resource)?;
    pin_revision_bytes(data_root, resource, revision_id, &bundle)
}

/// Pins `bundle`, the bytes of `resource`'s manifest, as the files of `revision_id`, without
/// reading the canonical bundle: an attempt's bytes are never canonical.
pub(super) fn pin_revision_bytes(
    data_root: &Path,
    resource: &Resource,
    revision_id: &RevisionId,
    bundle: &engine::canonical_bundle::CanonicalBundle,
) -> Result<(), LibraryError> {
    let resource_id = ResourceId::try_new(resource.id.clone())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    pin_manifest_bytes(
        data_root,
        &resource_id,
        &resource.files,
        revision_id,
        bundle,
    )
}

/// Pins `bundle`, the bytes of the manifest `files`, as the files of `resource_id`'s
/// `revision_id`.
pub(super) fn pin_manifest_bytes(
    data_root: &Path,
    resource_id: &ResourceId,
    files: &[domain::resource::ResourceFile],
    revision_id: &RevisionId,
    bundle: &engine::canonical_bundle::CanonicalBundle,
) -> Result<(), LibraryError> {
    validate_revision_id(revision_id)?;
    let revisions_root = data_root.join(REVISIONS_DIR);
    ensure_revision_directory(&revisions_root, data_root)?;
    let resource_root = revisions_root.join(resource_id.as_str());
    ensure_revision_directory(&resource_root, &revisions_root)?;
    let revision_destination = resource_root.join(revision_directory_name(revision_id)?);
    match fs::symlink_metadata(&revision_destination) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(LibraryError::Invalid(format!(
                "revision destination is not a safe directory: {}",
                revision_destination.display()
            )));
        }
        Ok(_) => {
            verify_pinned_manifest(data_root, resource_id, files, revision_id, None)?;
            // A previous attempt may have renamed the pin but failed to sync its parent.
            return sync_revision_directory(&resource_root);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(LibraryError::Read {
                path: revision_destination,
                source,
            });
        }
    }

    let stage = resource_root.join(format!(
        ".{}.{}.tmp",
        revision_directory_name(revision_id)?,
        Uuid::new_v4()
    ));
    ensure_revision_absent(&stage)?;
    fs::create_dir(&stage).map_err(|source| LibraryError::Write {
        path: stage.clone(),
        source,
    })?;
    let files_root = stage.join(REVISION_FILES_DIR);
    fs::create_dir(&files_root).map_err(|source| LibraryError::Write {
        path: files_root.clone(),
        source,
    })?;

    let write_result = (|| {
        for file in bundle.files() {
            let destination = revision_confined_destination(&files_root, &file.relative_path)?;
            let parent = destination.parent().ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "revision file has no parent: {}",
                    destination.display()
                ))
            })?;
            ensure_revision_directory_tree(parent, &files_root)?;
            write_revision_file(&destination, &file.content, file.executable)?;
        }
        crate::durability::sync_directory_tree(&files_root).map_err(|source| {
            LibraryError::Write {
                path: files_root.clone(),
                source,
            }
        })?;
        sync_revision_directory(&stage)?;
        fs::rename(&stage, &revision_destination).map_err(|source| LibraryError::Write {
            path: stage.clone(),
            source,
        })?;
        sync_revision_directory(&resource_root)?;
        verify_pinned_manifest(data_root, resource_id, files, revision_id, None)
    })();
    if write_result.is_err()
        && stage.starts_with(&resource_root)
        && let Err(error) = fs::remove_dir_all(&stage)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(
            path = %stage.display(),
            %error,
            "revision stage folder was not removed; the next maintenance sweep removes it"
        );
    }
    write_result
}

/// Verifies every pinned revision byte by rehashing it.
pub(super) fn verify_pinned_revision(
    data_root: &Path,
    revision: &ResourceRevision,
) -> Result<(), LibraryError> {
    verify_pinned_manifest(
        data_root,
        &revision.resource_id,
        &revision.files,
        revision.revision_id(),
        None,
    )
}

/// Verifies pinned revision bytes, rehashing only files whose stat tuple changed since their
/// bytes last matched the manifest.
pub(super) fn verify_pinned_revision_cached(
    data_root: &Path,
    connection: &Connection,
    revision: &ResourceRevision,
) -> Result<(), LibraryError> {
    verify_pinned_manifest(
        data_root,
        &revision.resource_id,
        &revision.files,
        revision.revision_id(),
        Some(connection),
    )
}

fn verify_pinned_manifest(
    data_root: &Path,
    resource_id: &ResourceId,
    files: &[domain::resource::ResourceFile],
    revision_id: &RevisionId,
    cache: Option<&Connection>,
) -> Result<(), LibraryError> {
    validate_revision_id(revision_id)?;
    let revisions_root = data_root.join(REVISIONS_DIR);
    ensure_existing_revision_directory(&revisions_root)?;
    let resource_root = revisions_root.join(resource_id.as_str());
    ensure_existing_revision_directory(&resource_root)?;
    let pinned_root = resource_root.join(revision_directory_name(revision_id)?);
    ensure_existing_revision_directory(&pinned_root)?;
    let files_root = pinned_root.join(REVISION_FILES_DIR);
    ensure_existing_revision_directory(&files_root)?;
    let mut expected = HashSet::with_capacity(files.len());
    for file in files {
        let path = revision_confined_destination(&files_root, &file.relative_path)?;
        let metadata = fs::symlink_metadata(&path).map_err(|source| LibraryError::Read {
            path: path.clone(),
            source,
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() != file.size {
            return Err(LibraryError::Invalid(format!(
                "revision file is missing or invalid: {}",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let executable = metadata.permissions().mode() & 0o111 != 0;
            if executable != file.executable {
                return Err(LibraryError::Invalid(format!(
                    "revision file executable mode disagrees with its manifest: {}",
                    path.display()
                )));
            }
        }
        let cached = match cache {
            Some(connection) => {
                file_verification::is_verified(connection, &path, &metadata, &file.digest)?
            }
            None => false,
        };
        if !cached {
            let bytes = fs::read(&path).map_err(|source| LibraryError::Read {
                path: path.clone(),
                source,
            })?;
            match cache {
                Some(connection) => file_verification::verify_and_record(
                    connection,
                    &path,
                    &metadata,
                    &bytes,
                    &file.digest,
                )?,
                None if sha256_hex(&bytes) != file.digest => {
                    return Err(LibraryError::DigestMismatch { path });
                }
                None => {}
            }
        }
        expected.insert(file.relative_path.as_str());
    }
    let actual = revision_file_paths(&files_root, &files_root)?;
    if actual.len() != expected.len() || actual.iter().any(|path| !expected.contains(path.as_str()))
    {
        return Err(LibraryError::Invalid(format!(
            "revision {revision_id} contains bytes outside its manifest"
        )));
    }
    Ok(())
}

fn ensure_existing_revision_directory(path: &Path) -> Result<(), LibraryError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| LibraryError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(LibraryError::Invalid(format!(
            "revision path is not a safe directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn revision_file_paths(root: &Path, directory: &Path) -> Result<Vec<String>, LibraryError> {
    ensure_existing_revision_directory(directory)?;
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory).map_err(|source| LibraryError::Read {
        path: directory.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| LibraryError::Read {
            path: directory.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let metadata = fs::symlink_metadata(&path).map_err(|source| LibraryError::Read {
            path: path.clone(),
            source,
        })?;
        if metadata.file_type().is_symlink() {
            return Err(LibraryError::Invalid(format!(
                "revision content contains a symlink: {}",
                path.display()
            )));
        }
        if metadata.is_dir() {
            paths.extend(revision_file_paths(root, &path)?);
        } else if metadata.is_file() {
            let relative = path.strip_prefix(root).map_err(|_| {
                LibraryError::Invalid(format!("revision path escaped root: {}", path.display()))
            })?;
            paths.push(relative.to_string_lossy().replace('\\', "/"));
        } else {
            return Err(LibraryError::Invalid(format!(
                "revision content is not a regular file: {}",
                path.display()
            )));
        }
    }
    Ok(paths)
}

fn validate_revision_snapshot(snapshot: &LibrarySnapshot) -> Result<(), LibraryError> {
    if snapshot.schema_version != PortablePackageVersion {
        return Err(LibraryError::Invalid(format!(
            "authoritative snapshot must have schemaVersion {CURRENT_PORTABLE_PACKAGE_VERSION}"
        )));
    }
    for resource in &snapshot.resources {
        resource
            .validate()
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        validate_resource_id_shape(&resource.id)?;
    }
    Ok(())
}

/// The origin a new revision records. A revision whose bytes equal its parent's took nothing
/// from a Harness (it only links a source or moves a baseline), so it never claims to be an edit
/// adopted from one; like every other metadata-only revision, it records no origin.
fn origin_for_change(
    origin: Option<RevisionOrigin>,
    parent_digest: Option<&BundleDigest>,
    bundle_digest: &str,
) -> Option<RevisionOrigin> {
    match origin {
        Some(RevisionOrigin::AdoptedFromSource { .. } | RevisionOrigin::EditedInHarness { .. })
            if parent_digest.is_some_and(|parent| parent.as_str() == bundle_digest) =>
        {
            None
        }
        origin => origin,
    }
}

/// Whether `revision` already records the content `summary` carries. Machine-local bookkeeping
/// (the linked Harness sources and their adopted digests, and the `updated_at` a touch moves) is
/// not content: linking a copy or recording a delivery updates the Resource rows but appends no
/// version, so the head's provenance may lag the live sources until the next content change.
pub(super) fn revision_content_matches_summary(
    revision: &ResourceRevision,
    summary: &crate::LibraryRevisionSummary,
) -> bool {
    revision.resource_id.as_str() == summary.resource_id
        && revision.name == summary.name
        && revision.description == summary.description
        && revision.kind == summary.kind
        && revision.invocation_policy == summary.invocation_policy
        && revision.instruction == summary.instruction
        && revision.version == summary.version
        && revision.author == summary.author
        && revision.tags == summary.tags
        && revision.entrypoint_path == summary.entrypoint_path
        && revision.bundle_digest.as_str() == summary.bundle_digest
        && revision.files == summary.files
        && revision.provenance.origin == summary.provenance.origin
        && !revision.tombstone
}

/// Which publication path is committing, for error context.
#[derive(Clone, Copy)]
enum PublicationKind {
    Snapshot,
    Resource,
    Receipts,
}

impl PublicationKind {
    const fn operation_context(self) -> &'static str {
        match self {
            Self::Snapshot => "record authoritative publication operation",
            Self::Resource => "record incremental publication operation",
            Self::Receipts => "record receipt publication operation",
        }
    }

    const fn commit_context(self) -> &'static str {
        match self {
            Self::Snapshot => "commit authoritative library publication",
            Self::Resource => "commit incremental Resource publication",
            Self::Receipts => "commit receipt publication",
        }
    }
}

/// The shared tail of every publication path, run after any Resource index rows are written:
/// select the prepared heads, write the snapshot's Projects, Targets, receipts and new history
/// entries, refuse a native source tracked twice, check the status projection against the typed
/// snapshot, record the operation marker, and commit.
fn commit_publication(
    transaction: Transaction<'_>,
    prepared: &PreparedRevisionPublication,
    snapshot: &LibrarySnapshot,
    metadata: &LibraryMetadataSummary,
    operation_id: &str,
    kind: PublicationKind,
) -> Result<Vec<super::attempts::DiscardedAttempt>, LibraryError> {
    let discarded = publish_prepared_revisions(&transaction, prepared)?;
    if let Some(imported) = &prepared.imported {
        super::portable_history::insert_imported_history(&transaction, imported)?;
    }
    // Rows are upserted before stale ones are deleted, so removing a Project cascades to the
    // rows that still named it.
    projects::upsert_projects(&transaction, &snapshot.projects)?;
    targets::replace_targets(&transaction, &snapshot.targets)?;
    installations::replace_installations(&transaction, &snapshot.installation_receipts)?;
    installation_history::publish_history(&transaction, &snapshot.history)?;
    projects::delete_projects_except(&transaction, &snapshot.projects)?;
    for change in &prepared.upstream {
        super::upstream_sources::apply_upstream_change(&transaction, change)?;
    }
    native_sources::refuse_shared_sources(&transaction)?;
    let (installed_target_count, attention_count) = authority_status_counts(&transaction)?;
    if installed_target_count != metadata.installed_target_count
        || attention_count != metadata.attention_count
    {
        return Err(LibraryError::Invalid(
            "authoritative SQLite status rows disagree with the typed library snapshot".into(),
        ));
    }
    for (key, value) in &prepared.meta {
        transaction
            .execute(
                "INSERT INTO workspace_meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO NOTHING",
                params![key, value],
            )
            .map_err(|source| sqlite_error("record publication metadata", source))?;
    }
    meta_set(&transaction, AUTHORITY_OPERATION_KEY, operation_id)
        .map_err(|source| sqlite_error(kind.operation_context(), source))?;
    transaction
        .commit()
        .map_err(|source| commit_error(kind.commit_context(), source))?;
    Ok(discarded)
}

/// Selects each prepared revision as its Resource's head: a new one is appended first, and a
/// published attempt (already stored) loses its unpublished row and its same-actor siblings,
/// which are returned so their files can go after the commit.
fn publish_prepared_revisions(
    transaction: &Transaction<'_>,
    prepared: &PreparedRevisionPublication,
) -> Result<Vec<super::attempts::DiscardedAttempt>, LibraryError> {
    let mut discarded = Vec::new();
    for change in &prepared.changes {
        let revision = &change.revision;
        revision
            .parents
            .validate_for_revision(revision.tombstone)
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        let actual_head = transaction
            .query_row(
                "SELECT revision_id FROM resource_heads WHERE resource_id = ?1",
                params![revision.resource_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .map_err(|source| sqlite_error("verify Resource head precondition", source))?;
        if actual_head.as_deref() != change.expected_head.as_ref().map(RevisionId::as_str) {
            return Err(LibraryError::Conflict(format!(
                "Resource {} head changed during revision publication",
                revision.resource_id
            )));
        }
        if change.existing {
            discarded.extend(super::attempts::publish_attempt_row(transaction, revision)?);
        } else {
            insert_revision(transaction, revision)?;
        }
        transaction
            .execute(
                "INSERT INTO resource_heads (resource_id, revision_id) VALUES (?1, ?2)
                 ON CONFLICT(resource_id) DO UPDATE SET revision_id = excluded.revision_id",
                params![
                    revision.resource_id.as_str(),
                    revision.revision_id().as_str()
                ],
            )
            .map_err(|source| sqlite_error("select Resource revision head", source))?;
    }
    Ok(discarded)
}

/// Appends one immutable revision and its parent edges, after every revision of its Resource.
pub(super) fn insert_revision(
    transaction: &Transaction<'_>,
    revision: &ResourceRevision,
) -> Result<(), LibraryError> {
    let payload_json = serde_json::to_string(revision).map_err(|source| {
        LibraryError::Invalid(format!("could not encode Resource revision: {source}"))
    })?;
    let origin_json = revision
        .origin()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|source| {
            LibraryError::Invalid(format!("could not encode revision origin: {source}"))
        })?;
    let publication_order = transaction
        .query_row(
            "SELECT COALESCE(MAX(publication_order) + 1, 0)
             FROM resource_revisions WHERE resource_id = ?1",
            params![revision.resource_id.as_str()],
            |row| row.get::<_, i64>(0),
        )
        .map_err(|source| sqlite_error("allocate Resource revision order", source))?;
    transaction
        .execute(
            "INSERT INTO resource_revisions
             (revision_id, resource_id, bundle_digest, payload_json, created_at_ms,
              publication_order, content_available, origin_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)",
            params![
                revision.revision_id().as_str(),
                revision.resource_id.as_str(),
                revision.bundle_digest.as_str(),
                payload_json,
                timestamp_ms(&revision.created_at, "revision createdAt")?,
                publication_order,
                origin_json,
            ],
        )
        .map_err(|source| sqlite_error("append immutable Resource revision", source))?;
    for (ordinal, parent) in revision.parents.as_slice().iter().enumerate() {
        transaction
            .execute(
                "INSERT INTO revision_parents
                 (child_revision_id, parent_revision_id, ordinal)
                 VALUES (?1, ?2, ?3)",
                params![
                    revision.revision_id().as_str(),
                    parent.as_str(),
                    i64::try_from(ordinal).unwrap_or(i64::MAX)
                ],
            )
            .map_err(|source| sqlite_error("append Resource revision parent", source))?;
    }
    Ok(())
}
