//! Authoritative snapshots, Resource reads, and installation receipt publication.

use super::{
    AUTHORITY_OPERATION_KEY, LibraryStore, commit_error, installation_history, installations,
    resource_authority, sqlite_error, targets,
};
use crate::{LibraryError, authoring::InstallationPrecondition};
use chrono::Utc;
use domain::{
    identifiers::ResourceId,
    installation::{ChangeKind, HarnessTarget, InstallationReceipt, InstallationStatus},
    library::{HistoryEntry, LibrarySnapshot, PortablePackageVersion},
    resource::Resource,
};
use rusqlite::TransactionBehavior;
use std::collections::{BTreeSet, HashSet};
use uuid::Uuid;

impl LibraryStore {
    /// Loads one durable resource detail and re-verifies its canonical bundle.
    ///
    /// The `SQLite` payload contains only bounded metadata and the canonical manifest. Entrypoint
    /// content is always read from the canonical files after confinement, size, and digest checks;
    /// bundle bytes are never stored in the database.
    ///
    /// # Errors
    ///
    /// Returns a storage or payload validation error, or a canonical-file verification error.
    pub fn resource(&self, resource_id: &str) -> Result<Option<Resource>, LibraryError> {
        let Some((resource, _)) = self.resource_with_files(resource_id)? else {
            return Ok(None);
        };
        Ok(Some(resource))
    }

    /// Loads one durable resource and its verified canonical files in a single pass.
    ///
    /// This is useful for operations that need both the resource metadata and the bundle bytes;
    /// it avoids reading and verifying the same canonical files twice.
    ///
    /// # Errors
    ///
    /// Returns a storage, payload, or canonical-file verification error when the resource cannot
    /// be loaded safely.
    pub fn resource_with_files(
        &self,
        resource_id: &str,
    ) -> Result<Option<(Resource, engine::canonical_bundle::CanonicalBundle)>, LibraryError> {
        resource_authority::read_resource_with_files(self, resource_id)
    }

    /// Loads one durable resource's metadata from `SQLite` only.
    ///
    /// Never reads or verifies canonical files, so a resource whose files are missing still
    /// loads. Entrypoint content is not hydrated.
    ///
    /// # Errors
    ///
    /// Returns a storage or payload validation error.
    pub fn resource_metadata(&self, resource_id: &str) -> Result<Option<Resource>, LibraryError> {
        resource_authority::read_resource_metadata(self, resource_id)
    }

    pub(super) fn decode_resource_payload(
        resource_id: &str,
        payload: Option<&str>,
    ) -> Result<Option<Resource>, LibraryError> {
        resource_authority::decode_resource_payload(resource_id, payload)
    }

    /// Reconstructs the authoritative typed library snapshot from `SQLite` and canonical files.
    ///
    /// The authority tables supply projects, targets, installation receipts, and history. Resource
    /// details are loaded from their durable payloads and every canonical bundle is re-verified.
    /// Harness summaries are intentionally ephemeral and therefore returned empty. Ignored source
    /// paths are not library authority and are therefore omitted.
    ///
    /// # Errors
    ///
    /// Returns a storage or decoding error when authority rows are malformed, a resource payload
    /// is missing, or canonical files fail verification.
    pub fn authoritative_snapshot(&mut self) -> Result<LibrarySnapshot, LibraryError> {
        if self.resource_authority_is_empty()? {
            return Ok(empty_library_snapshot());
        }
        self.ensure_library_ready()?;
        let resources = self.authoritative_resources()?;
        self.snapshot_with(resources)
    }

    /// Reconstructs the authoritative library metadata without opening canonical bundle files.
    ///
    /// This is intended for discovery and list-refresh workflows that need manifests and source
    /// tracking but not entrypoint bytes. Mutating and explicit full-snapshot paths continue to
    /// use [`Self::authoritative_snapshot`] so canonical files are verified before publication.
    ///
    /// # Errors
    ///
    /// Returns a storage, authority, or resource-payload error when the metadata cannot be
    /// reconstructed safely.
    pub fn authoritative_metadata_snapshot(&self) -> Result<LibrarySnapshot, LibraryError> {
        if self.resource_authority_is_empty()? {
            return Ok(empty_library_snapshot());
        }
        self.ensure_library_ready()?;
        let resources = self.authoritative_resource_metadata()?;
        self.snapshot_with(resources)
    }

    /// The snapshot of `resources` and the stored Projects, Targets, receipts and history.
    fn snapshot_with(&self, resources: Vec<Resource>) -> Result<LibrarySnapshot, LibraryError> {
        Ok(LibrarySnapshot {
            schema_version: PortablePackageVersion,
            resources,
            projects: self.projects()?,
            targets: self.targets()?,
            installation_receipts: installations::read_installations(&self.connection)?,
            history: self.history()?,
            harnesses: Vec::new(),
            ignored_source_paths: None,
        })
    }

    /// Publishes a completed installation receipt directly to authoritative `SQLite` metadata.
    ///
    /// The caller must already hold the library write lock. Canonical bundle bytes remain in
    /// their resource directories; this method re-verifies only the receipt's Resource. A
    /// currently observed target is recorded with its first receipt.
    ///
    /// # Errors
    ///
    /// Returns an error without changing authority when the resource is absent, canonical bytes
    /// fail verification, or the receipt no longer satisfies the reviewed resource and target
    /// preconditions.
    pub fn record_installation_authoritative(
        &mut self,
        installation: InstallationReceipt,
        observed_target: &HarnessTarget,
        precondition: &InstallationPrecondition,
    ) -> Result<(), LibraryError> {
        self.record_installations_authoritative(vec![(
            installation,
            observed_target.clone(),
            precondition.clone(),
        )])
    }

    /// Publishes verified installation receipts in one authoritative metadata transaction.
    ///
    /// The caller holds the Library write lock through native publication and this call. Only
    /// the group's rows are written: each receipt's Target and receipt, and one history entry per
    /// receipt. A receipt replaces the stored one for the same Resource and Target.
    ///
    /// # Errors
    ///
    /// Returns an error without publishing any receipt if a member or precondition is invalid.
    pub fn record_installations_authoritative(
        &mut self,
        installations: Vec<(InstallationReceipt, HarnessTarget, InstallationPrecondition)>,
    ) -> Result<(), LibraryError> {
        if installations.is_empty() {
            return Err(LibraryError::Invalid(
                "installation group must contain a receipt".into(),
            ));
        }
        self.ensure_library_ready()?;
        let group_resources = installations
            .iter()
            .map(|(installation, _, _)| installation.resource_id.clone())
            .collect::<Vec<_>>();
        self.verify_receipt_resources(
            &group_resources
                .iter()
                .map(ResourceId::as_str)
                .collect::<Vec<_>>(),
        )?;
        let mut seen = HashSet::with_capacity(installations.len());
        let mut writes = Vec::with_capacity(installations.len());
        for (mut installation, observed_target, precondition) in installations {
            if !seen.insert((
                installation.resource_id.clone(),
                installation.target_id.clone(),
            )) {
                return Err(LibraryError::Invalid(
                    "installation group repeats a Resource Target".into(),
                ));
            }
            let resource = self
                .resource_metadata(&installation.resource_id)?
                .ok_or_else(|| {
                    LibraryError::Invalid(format!(
                        "installed resource {} was not found in authoritative metadata",
                        installation.resource_id
                    ))
                })?;
            let target = targets::validate_installation_target(
                &self.connection,
                &installation,
                &observed_target,
                &precondition,
            )?;
            if resource.bundle_digest != precondition.expected_bundle_digest {
                installation.status = InstallationStatus::Outdated;
            }
            writes.push((installation, target, resource.name.clone()));
        }

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("begin authoritative receipt publication", source))?;
        for (installation, target, resource_name) in &writes {
            let updated = installations::installation_exists(
                &transaction,
                installation.resource_id.as_str(),
                installation.target_id.as_str(),
            )?;
            targets::upsert_target(&transaction, target)?;
            installations::record_installation(&transaction, installation)?;
            let (action, verb) = if updated {
                (ChangeKind::Update, "Updated")
            } else {
                (ChangeKind::Create, "Installed")
            };
            installation_history::append_history(
                &transaction,
                &HistoryEntry {
                    id: Uuid::new_v4().to_string(),
                    resource_id: installation.resource_id.to_string(),
                    target_id: target.id.to_string(),
                    action,
                    path: installation.artifact_root.clone(),
                    timestamp: crate::utc_timestamp(Utc::now()),
                    summary: format!("{verb} {resource_name} in {}", target.label),
                },
            )?;
        }
        transaction
            .commit()
            .map_err(|source| commit_error("commit authoritative receipt publication", source))
    }

    /// Returns the operation identity of the last complete authoritative publication.
    ///
    /// This marker lets the canonical-bundle journal distinguish a committed `SQLite` publication
    /// from a crash between the filesystem swap and the metadata transaction.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the marker cannot be read.
    pub fn authoritative_operation_id(&self) -> Result<Option<String>, LibraryError> {
        super::meta_get(&self.connection, AUTHORITY_OPERATION_KEY)
            .map_err(|source| sqlite_error("read authoritative publication operation", source))
    }

    /// Re-verifies the canonical bytes of the Resources a receipt group names.
    ///
    /// Canonical bytes of unrelated Resources are left to explicit validation and repair.
    pub(super) fn verify_receipt_resources(
        &self,
        resource_ids: &[&str],
    ) -> Result<(), LibraryError> {
        let _span = tracing::info_span!("receipt.authority_validation").entered();
        let started = std::time::Instant::now();
        let unique = resource_ids.iter().copied().collect::<BTreeSet<_>>();
        for resource_id in &unique {
            self.resource_with_files(resource_id)?;
        }
        tracing::debug!(
            resource_count = unique.len(),
            elapsed_us = started.elapsed().as_micros(),
            "receipt canonical authority verified"
        );
        Ok(())
    }

    fn authoritative_resources(&self) -> Result<Vec<Resource>, LibraryError> {
        resource_authority::read_authoritative_resources(self, true)
    }

    /// Every Resource's metadata from `SQLite` in one query; canonical files are not read and
    /// entrypoint content is not hydrated.
    ///
    /// # Errors
    ///
    /// Returns a storage or payload validation error.
    pub fn authoritative_resource_metadata(&self) -> Result<Vec<Resource>, LibraryError> {
        resource_authority::read_authoritative_resources(self, false)
    }

    /// `resource`'s entrypoint text (from [`Self::resource_metadata`] or
    /// [`Self::authoritative_resource_metadata`]), reading and verifying only that one file.
    ///
    /// # Errors
    ///
    /// Returns a canonical-file verification or read error.
    pub fn entrypoint_content(&self, resource: &Resource) -> Result<String, LibraryError> {
        crate::read_entrypoint_content(&self.data_root, resource)
    }
}

pub(super) const fn empty_library_snapshot() -> LibrarySnapshot {
    LibrarySnapshot {
        schema_version: PortablePackageVersion,
        resources: Vec::new(),
        projects: Vec::new(),
        targets: Vec::new(),
        installation_receipts: Vec::new(),
        history: Vec::new(),
        harnesses: Vec::new(),
        ignored_source_paths: None,
    }
}
