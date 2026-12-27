//! Authoritative snapshots, Resource reads, and installation receipt publication.

use super::SqliteResultExt as _;
use super::{
    AUTHORITY_OPERATION_KEY, LibraryStore, commit_error, installation_history, installations,
    targets,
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
    /// Re-verifies the canonical bundle; bundle bytes are never stored in the database.
    pub fn resource(&self, resource_id: &str) -> Result<Option<Resource>, LibraryError> {
        let Some((resource, _)) = self.resource_with_files(resource_id)? else {
            return Ok(None);
        };
        Ok(Some(resource))
    }

    /// Every canonical bundle is re-verified. Harness summaries are ephemeral and returned empty.
    pub fn authoritative_snapshot(&mut self) -> Result<LibrarySnapshot, LibraryError> {
        if self.resource_authority_is_empty()? {
            return Ok(empty_library_snapshot());
        }
        self.ensure_library_ready()?;
        let resources = self.authoritative_resources()?;
        self.snapshot_with(resources)
    }

    /// Without opening canonical bundle files. Mutating paths use
    /// [`Self::authoritative_snapshot`], so canonical files are verified before publication.
    pub fn authoritative_metadata_snapshot(&self) -> Result<LibrarySnapshot, LibraryError> {
        if self.resource_authority_is_empty()? {
            return Ok(empty_library_snapshot());
        }
        self.ensure_library_ready()?;
        let resources = self.authoritative_resource_metadata()?;
        self.snapshot_with(resources)
    }

    /// [`Self::authoritative_metadata_snapshot`] with only `resource_ids` and their receipts, and
    /// no history. Nothing of any other Resource is read.
    pub fn authoritative_metadata_of<'a>(
        &self,
        resource_ids: impl IntoIterator<Item = &'a ResourceId>,
    ) -> Result<LibrarySnapshot, LibraryError> {
        self.ensure_library_ready()?;
        let mut snapshot = LibrarySnapshot {
            projects: self.projects()?,
            targets: self.targets()?,
            ..empty_library_snapshot()
        };
        for resource_id in resource_ids {
            let Some(resource) = self.resource_metadata(resource_id)? else {
                continue;
            };
            snapshot.resources.push(resource);
            snapshot
                .installation_receipts
                .extend(self.installations_for_resource(resource_id)?);
        }
        Ok(snapshot)
    }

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

    /// [`Self::record_installations_authoritative`] for one receipt.
    pub fn record_installation_authoritative(
        &mut self,
        installation: InstallationReceipt,
        observed_target: &HarnessTarget,
        precondition: &InstallationPrecondition,
    ) -> Result<Vec<ResourceId>, LibraryError> {
        self.record_installations_authoritative(vec![(
            installation,
            observed_target.clone(),
            precondition.clone(),
        )])
    }

    /// The caller holds the Library write lock through native publication and this call. Only
    /// the group's rows are written, and those of each Instruction whose file one of them now is:
    /// it loses its receipt and is not delivered there any more, in the same commit, so two
    /// Instructions never write one file in turn. Returns those Instructions.
    pub fn record_installations_authoritative(
        &mut self,
        installations: Vec<(InstallationReceipt, HarnessTarget, InstallationPrecondition)>,
    ) -> Result<Vec<ResourceId>, LibraryError> {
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
            .context("begin authoritative receipt publication")?;
        let mut replaced = Vec::new();
        for (installation, target, resource_name) in &writes {
            for other in installations::take_instruction_file(&transaction, installation)? {
                super::delivery_exclusions::insert_delivery_exclusions(
                    &transaction,
                    other.as_str(),
                    &[target.id.to_string()],
                )?;
                replaced.push(other);
            }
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
            .map_err(|source| commit_error("commit authoritative receipt publication", source))?;
        Ok(replaced)
    }

    /// Lets the canonical-bundle journal tell a committed publication from a crash between the
    /// filesystem swap and the metadata transaction.
    pub fn authoritative_operation_id(&self) -> Result<Option<String>, LibraryError> {
        super::meta_get(&self.connection, AUTHORITY_OPERATION_KEY)
            .context("read authoritative publication operation")
    }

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
