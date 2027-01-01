//! The `SQLite` Library backend for the engine boundary.
//!
//! It composes storage's persistence (authority, receipts, the operation ledger, recovery) with
//! Harness delivery: every command that writes to a Harness Target runs here, between storage's
//! transactional checkpoints. Storage itself never reaches a Harness.

#![warn(unreachable_pub)]
#![allow(clippy::redundant_pub_crate)]

pub(crate) const RULES: harnesses::file_approvals::NativeDeliveryRules =
    harnesses::file_approvals::NativeDeliveryRules;

use domain::{harness::HarnessId, resource::SourceStatus, revision::RestoreRevisionError};
use engine::{
    applications::{MutationExecution, OperationResult},
    ids::LibraryId,
    mutation_effects::PlannedFolders,
    mutations::{LibraryMutation, MutationOutcome},
    operation::OperationContext,
    read_models::MissingTrackedSource,
};
use harnesses::runtime::HarnessRuntimeEvidence;
use harnesses::{
    capability::NativeHarnessTargetGateway,
    configuration::HarnessConfiguration,
    fingerprint::{TargetArtifactEntry, TargetEntryKind, target_fingerprint},
    inventory::HarnessEnvironment,
};
#[cfg(test)]
use std::sync::{Arc, Mutex};
use std::{
    error::Error,
    fmt, fs,
    path::{Path, PathBuf},
};
use storage::{
    LibraryError,
    authoring::{AuthoringError, LibraryWriteSession, OperationAdmission},
    library_store::{LibraryAttention, LibraryReadModel, LibraryStore, OperationLedgerState},
};

pub mod adopted_edits;
mod agent_changes;
pub mod awaited_delivery;
mod backend;
mod backend_evals;
mod content;
mod copy_files;
mod copy_sync;
mod deletion;
mod delivery;
pub mod edit_flow;
mod edit_review;
mod edited_copies;
mod file_approvals;
mod folder_install;
mod former_copies;
mod harness_links;
mod index;
mod installation;
mod last_bundle;
pub mod library_file;
mod misread_policies;
mod mutations;
mod name_clash;
mod numbered_copies;
pub(crate) mod operation_kinds;
mod own_copies;
mod own_delivery;
pub mod own_writes;
mod page_metadata;
mod plugin_adoption;
pub mod plugin_cache;
mod plugin_duplicates;
pub mod project_changes;
mod project_removal;
mod recovery;
mod recovery_inspection;
mod recovery_repair;
mod repository;
mod resource_queries;
mod setup_choices;
mod setup_undo;
mod source_reconciliation;
mod sources;
pub(crate) mod sync_guard;
mod taken_copy_changes;
mod taken_instruction;
pub mod taken_names;
#[cfg(feature = "test-hooks")]
pub mod test_hooks;
mod trash;
mod turn_off;
mod upstream;
mod usage;

pub use setup_choices::tracked_source;

/// `path`, a folder or file of an item, as one path however its folder is reached; a link there is
/// not followed.
#[must_use]
pub fn artifact_path(path: &str) -> String {
    source_reconciliation::logical_artifact_path(path)
}

/// Resolves a native artifact to its physical path when possible so symlink aliases cannot
/// produce duplicate deletion artifacts. Missing paths retain a canonicalized parent when one is
/// available and otherwise retain their persisted spelling for fail-closed revalidation.
fn physical_path_or_original(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| {
        path.parent()
            .and_then(|parent| fs::canonicalize(parent).ok())
            .and_then(|parent| path.file_name().map(|name| parent.join(name)))
            .unwrap_or_else(|| path.to_path_buf())
    })
}

fn physical_receipt_fingerprint(
    receipt: &domain::installation::InstallationReceipt,
) -> Option<String> {
    let entries = receipt
        .files
        .iter()
        .map(|file| {
            let path = physical_path_or_original(Path::new(&file.absolute_path));
            let size = fs::metadata(&path).ok()?.len();
            Some(TargetArtifactEntry {
                path: path.to_string_lossy().into_owned(),
                digest: file.digest.clone(),
                executable: file.executable,
                kind: TargetEntryKind::File,
                size,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(target_fingerprint(&entries))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FailurePoint {
    Applying,
    /// A Replace fails once one copy left, before the next is read.
    CopyRetired,
    CopiesRetired,
    InstallCommitted,
    EditLimitsRead,
    TargetWritten,
    AliasWritten,
    NativeArtifactRemoved,
    ReceiptRecorded,
    RunPublished,
    RunQuarantined,
    /// A Delete run crashes once its folders are flushed, before the second checks.
    RunFlushed,
    /// A Delete run crashes once its skipped Resources' copies are renamed back, before the
    /// flush that makes them durable.
    RunRenamedBack,
    RunDeleted,
    RunQuarantineIo(usize),
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopySyncHookPoint {
    BeforePlan,
    AfterPlan,
    /// A removed Project's copies are gone, its receipts are not.
    ProjectCopiesRemoved,
    AfterSave,
    /// The original a replacement takes away is recorded for Undo setup, and still there.
    OriginalRecorded,
    /// A Delete run's copies are quarantined and their folders flushed, before the second
    /// checks.
    RunFlushed,
}

#[cfg(test)]
type CopySyncAction = Box<dyn FnOnce() + Send>;

#[cfg(test)]
#[derive(Clone, Default)]
struct CopySyncHook {
    slot: Arc<Mutex<Option<(CopySyncHookPoint, CopySyncAction)>>>,
}

#[cfg(test)]
impl std::fmt::Debug for CopySyncHook {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CopySyncHook(..)")
    }
}

/// The `SQLite` backend over the authoritative library store.
#[derive(Clone, Debug)]
pub struct SqliteLibraryBackend {
    data_root: PathBuf,
    harness_environment: HarnessEnvironment,
    harness_configuration: HarnessConfiguration,
    harness_target_gateway: NativeHarnessTargetGateway,
    index: index::LibraryIndex,
    source_inventory: source_reconciliation::SourceInventory,
    plugins: plugin_cache::PluginCache,
    own_harness_writes: own_writes::OwnHarnessWrites,
    awaited_delivery: awaited_delivery::SharedAwaitedDelivery,
    taken_names: taken_names::TakenNames,
    project_changes: project_changes::ProjectChanges,
    adopted_edits: adopted_edits::AdoptedEdits,
    trash: trash::Trash,
    edit_flow: edit_flow::EditFlow,
    sync_guard: sync_guard::SyncGuard,
    last_bundle: last_bundle::LastBundleCache,
    page_metadata: page_metadata::PageMetadata,
    /// Set only for a throwaway copy of the Library ([`Self::for_preview`]).
    preview: bool,
    runtime_evidence: Vec<(HarnessId, HarnessRuntimeEvidence)>,
    token_footprints_initialized: bool,
    #[cfg(test)]
    failure_point: Arc<Mutex<Option<FailurePoint>>>,
    #[cfg(test)]
    copy_sync_hook: CopySyncHook,
}

/// Gives the receipt of each `reviewed` copy the status the copy was read with. Returns whether
/// one changed.
fn record_reviewed_statuses<'a>(
    receipts: &mut [domain::installation::InstallationReceipt],
    reviewed: impl Iterator<Item = &'a source_reconciliation::ReviewedCopy>,
) -> bool {
    let mut changed = false;
    for reviewed in reviewed {
        if let Some(receipt) = receipts
            .iter_mut()
            .find(|receipt| receipt.receipt_matches(&reviewed.receipt))
            && receipt.status != reviewed.status
        {
            receipt.status = reviewed.status;
            changed = true;
        }
    }
    changed
}

impl SqliteLibraryBackend {
    /// Persists the source statuses one observation established. Tracked sources record the
    /// bytes read there, so a restart never reads an edit as new again. Re-checked delivered
    /// copies take their reviewed receipt status, so an edit [`Self::adopt_edited_copies`] (which
    /// runs first) did not adopt reads as the user's own copy. A copy still `settling` keeps its
    /// receipt as it was.
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument is one part of a single observation's outcome"
    )]
    fn persist_source_statuses(
        &self,
        missing_sources: &[MissingTrackedSource],
        recovered_sources: &[source_reconciliation::RecoveredTrackedSource],
        ownership_changes: &[source_reconciliation::SourceOwnershipChange],
        forgotten: &[source_reconciliation::ForgottenTrackedSource],
        deselected: &[(&str, Vec<String>)],
        settling: &[domain::identifiers::InstallationId],
        synced_receipts: &[domain::identifiers::InstallationId],
        synced_sources: &[String],
        operation_id: u64,
    ) -> Result<bool, SqliteLibraryBackendError> {
        let reviewed_copies = self.source_inventory.reviewed_copies();
        let observed = self.source_inventory.observed_copies();
        if missing_sources.is_empty()
            && recovered_sources.is_empty()
            && ownership_changes.is_empty()
            && observed.is_empty()
            && forgotten.is_empty()
            && reviewed_copies.is_empty()
        {
            return Ok(false);
        }
        let publication_id = format!("source-observation-{operation_id}");
        self.with_authoritative_index_store(|store| {
            for (resource_id, target_ids) in deselected {
                store.exclude_delivery_targets(resource_id, target_ids)?;
            }
            let mut snapshot = store.authoritative_metadata_snapshot()?;
            let mut changed = Vec::new();
            for resource in &mut snapshot.resources {
                let persisted_status = |source_id: &str| {
                    resource
                        .sources
                        .iter()
                        .find(|source| source.id == source_id)
                        .map(|source| source.status)
                };
                let missing_changes = missing_sources
                    .iter()
                    .filter(|missing| missing.resource_id == resource.id)
                    .filter(|missing| {
                        persisted_status(&missing.source.id)
                            .is_some_and(|status| status != SourceStatus::Missing)
                            && !forgotten.iter().any(|forgotten| {
                                forgotten.resource_id == missing.resource_id
                                    && forgotten.source_id == missing.source.id
                            })
                    })
                    .map(|missing| (missing.source.id.as_str(), SourceStatus::Missing));
                let recovered_changes = recovered_sources
                    .iter()
                    .filter(|recovered| recovered.resource_id == resource.id)
                    .filter(|recovered| {
                        persisted_status(&recovered.source_id) == Some(SourceStatus::Missing)
                    })
                    .map(|recovered| (recovered.source_id.as_str(), SourceStatus::InSync));
                let source_changes = missing_changes.chain(recovered_changes).collect::<Vec<_>>();
                let resource_id = resource.id.to_string();
                // A Resource whose Library files are gone keeps the bytes it last read: nothing
                // can be published for a Library missing a head, so recording them would fail
                // every observation until the files are restored. Tracked sources synced during
                // this observation already updated their observed digest and are skipped here so
                // stale pre-sync digests never overwrite them.
                let observed = if observed.iter().any(|copy| copy.resource_id == resource_id)
                    && store.resource_files_missing(resource).unwrap_or(false)
                {
                    Vec::new()
                } else {
                    observed
                        .iter()
                        .filter(|copy| !synced_sources.contains(&copy.source_id))
                        .cloned()
                        .collect()
                };
                let membership_changed = apply_source_membership_changes(
                    resource,
                    &resource_id,
                    ownership_changes,
                    &observed,
                    forgotten,
                )?;
                if membership_changed || !source_changes.is_empty() {
                    changed.push(resource.id.clone());
                }
                if source_changes.is_empty() {
                    continue;
                }
                let transition = resource
                    .transition_source_statuses(source_changes, None)
                    .map_err(|error| LibraryError::Validation(Box::new(error)))?;
                let (next_resource, effect) = transition.into_parts();
                if effect.is_some() {
                    return Err(LibraryError::Invalid(
                        "source status transition changed Target artifact inputs".to_owned(),
                    ));
                }
                *resource = next_resource;
            }
            let receipts_changed = record_reviewed_statuses(
                &mut snapshot.installation_receipts,
                reviewed_copies.iter().filter(|reviewed| {
                    !settling.contains(&reviewed.receipt.id)
                        && !synced_receipts.contains(&reviewed.receipt.id)
                }),
            );
            if !changed.is_empty() {
                store.publish_authoritative_resources(&snapshot, &changed, &publication_id)?;
            } else if receipts_changed {
                store.publish_authoritative_receipts(&snapshot, &publication_id)?;
            }
            Ok(receipts_changed || !changed.is_empty())
        })
    }

    #[must_use]
    pub fn new(data_root: impl Into<PathBuf>, harness_environment: HarnessEnvironment) -> Self {
        Self::with_harness_configuration(
            data_root,
            harness_environment,
            HarnessConfiguration::all_enabled(),
        )
    }

    #[must_use]
    pub fn with_harness_configuration(
        data_root: impl Into<PathBuf>,
        harness_environment: HarnessEnvironment,
        harness_configuration: HarnessConfiguration,
    ) -> Self {
        let data_root = data_root.into();
        let harness_target_gateway = NativeHarnessTargetGateway::new(harness_environment.clone());
        let index = index::LibraryIndex::new(
            data_root.clone(),
            harness_environment.home_dir().map(Path::to_path_buf),
        );
        let trash = trash::Trash::for_environment(&harness_environment);
        Self {
            data_root,
            harness_environment,
            harness_configuration,
            harness_target_gateway,
            index,
            source_inventory: source_reconciliation::SourceInventory::default(),
            plugins: plugin_cache::PluginCache::default(),
            own_harness_writes: own_writes::OwnHarnessWrites::default(),
            awaited_delivery: awaited_delivery::SharedAwaitedDelivery::default(),
            taken_names: taken_names::TakenNames::default(),
            project_changes: project_changes::ProjectChanges::default(),
            adopted_edits: adopted_edits::AdoptedEdits::default(),
            trash,
            edit_flow: edit_flow::EditFlow::default(),
            sync_guard: sync_guard::SyncGuard::default(),
            last_bundle: last_bundle::LastBundleCache::default(),
            page_metadata: page_metadata::PageMetadata::default(),
            preview: false,
            runtime_evidence: Vec::new(),
            token_footprints_initialized: false,
            #[cfg(test)]
            failure_point: Arc::new(Mutex::new(None)),
            #[cfg(test)]
            copy_sync_hook: CopySyncHook::default(),
        }
    }

    /// Works out what Setup would do, on a copy of the Library: every write to a harness folder is
    /// refused.
    #[must_use]
    pub fn for_preview(mut self) -> Self {
        self.preview = true;
        self.trash = trash::Trash::Refused;
        self
    }

    #[must_use]
    pub fn with_plugin_changes(mut self, changes: plugin_cache::PluginChanges) -> Self {
        self.plugins = plugin_cache::PluginCache::with_changes(changes);
        self
    }

    #[must_use]
    pub fn with_own_harness_writes(mut self, writes: own_writes::OwnHarnessWrites) -> Self {
        self.own_harness_writes = writes;
        self
    }

    #[must_use]
    pub fn with_awaited_delivery(
        mut self,
        awaited: awaited_delivery::SharedAwaitedDelivery,
    ) -> Self {
        self.awaited_delivery = awaited;
        self
    }

    #[must_use]
    pub fn with_taken_names(mut self, taken: taken_names::TakenNames) -> Self {
        self.taken_names = taken;
        self
    }

    #[must_use]
    pub fn with_project_changes(mut self, changes: project_changes::ProjectChanges) -> Self {
        self.project_changes = changes;
        self
    }

    #[must_use]
    pub fn with_adopted_edits(mut self, adopted: adopted_edits::AdoptedEdits) -> Self {
        self.adopted_edits = adopted;
        self
    }

    pub(crate) fn active_harnesses(&self) -> Vec<domain::harness::HarnessId> {
        self.harness_configuration
            .active_harnesses(&self.harness_environment)
    }

    pub fn attention(&self) -> Result<LibraryAttention, SqliteLibraryBackendError> {
        let awaited = self.awaited_delivery.current();
        let active = self.active_harnesses();
        self.with_index_store(|store| store.attention(&awaited, Some(&active)))
    }

    fn indexed_read_model(&self) -> Result<LibraryReadModel, SqliteLibraryBackendError> {
        let awaited = self.awaited_delivery.current();
        let active = self.active_harnesses();
        self.with_index_store(|store| store.read_model(&awaited, Some(&active)))
    }

    /// Moves the copies that changed in a harness and that the person deletes anyway into
    /// `folder` instead of the Trash the harness environment chose (the system Trash for the
    /// process's own environment, its home's `.Trash` for a hermetic one).
    #[must_use]
    pub fn with_trash_folder(mut self, folder: impl Into<PathBuf>) -> Self {
        self.trash = trash::Trash::Folder(folder.into());
        self
    }

    #[must_use]
    pub fn with_edit_flow(mut self, flow: edit_flow::EditFlow) -> Self {
        self.edit_flow = flow;
        self
    }

    pub(crate) fn apply_inventory(&self, snapshot: &mut domain::library::LibrarySnapshot) {
        #[cfg(feature = "test-hooks")]
        test_hooks::note_target_discovery();
        harnesses::inventory::apply_harness_inventory(snapshot, &self.harness_environment);
    }

    /// The Targets a plan works with in `snapshot`: `known` when the caller already discovered
    /// this step's, otherwise discovered now ([`Self::apply_inventory`]). Harness summaries are
    /// left as they are when `known` is given; no plan reads them.
    pub(crate) fn plan_inventory(
        &self,
        snapshot: &mut domain::library::LibrarySnapshot,
        known: Option<&[domain::installation::HarnessTarget]>,
    ) {
        match known {
            Some(targets) => snapshot.targets = targets.to_vec(),
            None => self.apply_inventory(snapshot),
        }
    }

    /// What a plan for `resource_id` reads of the Library: the Targets ([`Self::plan_inventory`])
    /// and that Resource's own receipts. Every plan of an automatic delivery pass reads this, so
    /// it never decodes the rest of the Library.
    pub(crate) fn plan_snapshot(
        &self,
        resource_id: &str,
        known: Option<&[domain::installation::HarnessTarget]>,
    ) -> Result<domain::library::LibrarySnapshot, SqliteLibraryBackendError> {
        let (projects, installation_receipts) = self.with_index_store(|store| {
            // Known Targets need no Projects to be discovered from.
            let projects = if known.is_some() {
                Vec::new()
            } else {
                store.projects()?
            };
            Ok((projects, store.installations_for_resource(resource_id)?))
        })?;
        let mut snapshot = domain::library::LibrarySnapshot {
            schema_version: domain::library::PortablePackageVersion,
            resources: Vec::new(),
            projects,
            targets: Vec::new(),
            installation_receipts,
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: None,
        };
        self.plan_inventory(&mut snapshot, known);
        Ok(snapshot)
    }

    /// The inputs digest each of `resource_id`'s Targets was last found in sync at
    /// (`LibraryStore::delivery_in_sync`).
    pub fn delivery_in_sync(
        &self,
        resource_id: &str,
    ) -> Result<std::collections::HashMap<String, String>, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.delivery_in_sync(resource_id))
    }

    pub fn record_delivery_in_sync(
        &self,
        resource_id: &str,
        target_id: &str,
        inputs_digest: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store.record_delivery_in_sync(resource_id, target_id, inputs_digest)
        })
    }

    pub fn forget_delivery_in_sync(
        &self,
        resource_id: &str,
        target_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| store.forget_delivery_in_sync(resource_id, target_id))
    }

    #[must_use]
    pub fn plugin_cache(&self) -> plugin_cache::PluginCache {
        self.plugins.clone()
    }

    #[must_use]
    pub fn fork_execution_lane(&self) -> Self {
        Self {
            index: self.index.fork_execution_lane(),
            ..self.clone()
        }
    }

    pub(crate) fn read_resource_draft(
        &self,
        resource_id: &domain::identifiers::ResourceId,
    ) -> Result<Option<domain::draft::ResourceDraft>, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.read_resource_draft(resource_id))
    }

    pub(crate) fn persist_resource_draft(
        &self,
        draft: &domain::draft::ResourceDraft,
    ) -> Result<domain::draft::ResourceDraftWriteOutcome, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.persist_resource_draft(draft))
    }

    pub(crate) fn clear_resource_draft(
        &self,
        draft_id: &domain::identifiers::DraftId,
    ) -> Result<bool, SqliteLibraryBackendError> {
        self.with_index_store(|store| store.clear_resource_draft(draft_id))
    }

    #[cfg(test)]
    fn inject_failure(&self, point: FailurePoint) {
        if let Ok(mut failure_point) = self.failure_point.lock() {
            *failure_point = Some(point);
        }
    }

    #[cfg(test)]
    fn maybe_inject_failure(&self, point: FailurePoint) -> Result<(), SqliteLibraryBackendError> {
        let should_fail = self
            .failure_point
            .lock()
            .map_err(|_| SqliteLibraryBackendError::IndexPoisoned)?
            .is_some_and(|configured| configured == point);
        if should_fail {
            if let Ok(mut failure_point) = self.failure_point.lock() {
                *failure_point = None;
            }
            return Err(SqliteLibraryBackendError::invalid(format!(
                "injected failure after {point:?}"
            )));
        }
        Ok(())
    }

    #[cfg(test)]
    fn maybe_crash(&self, point: FailurePoint) {
        let armed = self.failure_point.lock().is_ok_and(|mut failure_point| {
            failure_point
                .take_if(|configured| *configured == point)
                .is_some()
        });
        assert!(!armed, "simulated crash at {point:?}");
    }

    #[cfg(test)]
    fn maybe_inject_io_failure(
        &self,
        point: FailurePoint,
    ) -> Result<(), SqliteLibraryBackendError> {
        let armed = self
            .failure_point
            .lock()
            .map_err(|_| SqliteLibraryBackendError::IndexPoisoned)?
            .take_if(|configured| *configured == point)
            .is_some();
        if armed {
            return Err(SqliteLibraryBackendError::Harness(
                harnesses::error::HarnessError::Io {
                    path: self.data_root.clone(),
                    source: std::io::Error::other(format!("injected I/O failure at {point:?}")),
                },
            ));
        }
        Ok(())
    }
    #[cfg(test)]
    fn on_copy_sync(&self, point: CopySyncHookPoint, action: impl FnOnce() + Send + 'static) {
        if let Ok(mut slot) = self.copy_sync_hook.slot.lock() {
            *slot = Some((point, Box::new(action)));
        }
    }

    #[cfg(test)]
    fn run_copy_sync_hook(&self, point: CopySyncHookPoint) {
        let action = self.copy_sync_hook.slot.lock().ok().and_then(|mut slot| {
            let matches = slot.as_ref().is_some_and(|(armed, _)| *armed == point);
            matches.then(|| slot.take().map(|(_, action)| action))?
        });
        if let Some(action) = action {
            action();
        }
    }
}

pub(crate) fn target_of<'a>(
    targets: &'a [domain::installation::HarnessTarget],
    receipt: &domain::installation::InstallationReceipt,
) -> Option<&'a domain::installation::HarnessTarget> {
    targets.iter().find(|target| target.id == receipt.target_id)
}

#[derive(Debug)]
pub enum SqliteLibraryBackendError {
    Library(LibraryError),
    Index(LibraryError),
    Usage(Box<engine::usage::UsageObservationApplicationError<Self>>),
    IndexPoisoned,
    Authoring(AuthoringError),
    Harness(harnesses::error::HarnessError),
    Target(engine::target_application::TargetApplicationError),
    /// An external effect may have committed before durable completion was recorded.
    RecoveryRequired {
        operation_id: String,
        message: String,
    },
    MutationPayloadRequired,
    LibraryFile(String),
    StaleResource(domain::errors::ConflictError),
}

impl SqliteLibraryBackendError {
    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::Index(LibraryError::Conflict(message.into()))
    }

    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self::Index(LibraryError::Invalid(message.into()))
    }

    pub(crate) fn validation(error: impl Error + Send + Sync + 'static) -> Self {
        Self::Index(LibraryError::Validation(Box::new(error)))
    }

    #[must_use]
    pub fn is_permissions_unreadable(&self) -> bool {
        match self {
            Self::Harness(harnesses::error::HarnessError::PermissionsUnreadable(_)) => true,
            Self::Target(engine::target_application::TargetApplicationError::Bundle(source)) => {
                source
                    .downcast_ref::<Self>()
                    .is_some_and(Self::is_permissions_unreadable)
            }
            Self::Target(engine::target_application::TargetApplicationError::HarnessAdapter(
                source,
            )) => matches!(
                source.downcast_ref::<harnesses::error::HarnessError>(),
                Some(harnesses::error::HarnessError::PermissionsUnreadable(_))
            ),
            _ => false,
        }
    }
}

impl fmt::Display for SqliteLibraryBackendError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Library(
                error @ (LibraryError::Invalid(_)
                | LibraryError::Conflict(_)
                | LibraryError::NotFound(_)
                | LibraryError::Validation(_)),
            )
            | Self::Index(
                error @ (LibraryError::Invalid(_)
                | LibraryError::Conflict(_)
                | LibraryError::NotFound(_)
                | LibraryError::Validation(_)),
            ) => write!(formatter, "{error}"),
            Self::Library(error) => write!(formatter, "SQLite refresh failed: {error}"),
            Self::Index(error) => write!(formatter, "SQLite index query failed: {error}"),
            Self::Usage(error) => write!(formatter, "Usage observation failed: {error}"),
            Self::IndexPoisoned => formatter.write_str("SQLite index state is unavailable"),
            Self::Authoring(error) => write!(formatter, "SQLite authoring failed: {error}"),
            Self::Harness(error) => {
                write!(formatter, "SQLite harness operation failed: {error}")
            }
            Self::Target(error) => write!(formatter, "Target application failed: {error}"),
            Self::RecoveryRequired {
                operation_id,
                message,
            } => write!(
                formatter,
                "operation {operation_id} requires recovery: {message}"
            ),
            Self::LibraryFile(reason) => formatter.write_str(reason),
            Self::StaleResource(error) => write!(formatter, "{error}"),
            Self::MutationPayloadRequired => {
                formatter.write_str("SQLite mutations require a typed payload")
            }
        }
    }
}

impl Error for SqliteLibraryBackendError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Library(error) | Self::Index(error) => Some(error),
            Self::Authoring(error) => Some(error),
            Self::Harness(error) => Some(error),
            Self::Usage(error) => Some(error.as_ref()),
            Self::Target(error) => Some(error),
            Self::StaleResource(error) => Some(error),
            Self::IndexPoisoned
            | Self::RecoveryRequired { .. }
            | Self::MutationPayloadRequired
            | Self::LibraryFile(_) => None,
        }
    }
}

impl engine::errors::ClassifyFailure for SqliteLibraryBackendError {
    fn failure_class(&self) -> engine::errors::FailureClass {
        use engine::errors::FailureClass;
        use engine::target_application::TargetApplicationError;
        let library = |error: &LibraryError| match error {
            LibraryError::NotFound(_) => FailureClass::NotFound,
            LibraryError::Conflict(_) => FailureClass::Conflict,
            LibraryError::Validation(_) => FailureClass::Invalid,
            _ => FailureClass::Storage,
        };
        match self {
            Self::Library(error) | Self::Index(error) => library(error),
            Self::Authoring(error) => match error {
                AuthoringError::Library(error) => library(error),
                AuthoringError::NotFound(_)
                | AuthoringError::Restore(RestoreRevisionError::RevisionNotFound { .. }) => {
                    FailureClass::NotFound
                }
                AuthoringError::Conflict(conflict)
                    if conflict.kind == domain::errors::ConflictKind::StaleResource =>
                {
                    FailureClass::StaleResource
                }
                AuthoringError::Conflict(_)
                | AuthoringError::Restore(RestoreRevisionError::StaleHead { .. }) => {
                    FailureClass::Conflict
                }
                AuthoringError::NameTaken(taken) => FailureClass::NameTaken(taken.clone()),
                AuthoringError::Validation(_)
                | AuthoringError::Restore(_)
                | AuthoringError::SourceAlreadyAdded(_)
                | AuthoringError::PackageTooNew { .. }
                | AuthoringError::PortableSchema(_) => FailureClass::Invalid,
                AuthoringError::LibraryNotEmpty => FailureClass::Conflict,
                AuthoringError::Locked { .. } => FailureClass::Busy,
                AuthoringError::RecoveryRequired(_) => {
                    FailureClass::RecoveryRequired { operation_id: None }
                }
                _ => FailureClass::Storage,
            },
            Self::Target(
                TargetApplicationError::Stale { .. }
                | TargetApplicationError::ProvidedByPlugin { .. }
                | TargetApplicationError::ProjectInstructionExists { .. },
            ) => FailureClass::Conflict,
            Self::Target(TargetApplicationError::AwaitingPluginCheck { .. }) => FailureClass::Busy,
            Self::Harness(harnesses::error::HarnessError::CommittedFile { .. }) => {
                FailureClass::Conflict
            }
            Self::RecoveryRequired { operation_id, .. } => FailureClass::RecoveryRequired {
                operation_id: Some(operation_id.clone()),
            },
            Self::Target(TargetApplicationError::Invalid { .. })
            | Self::MutationPayloadRequired
            | Self::LibraryFile(_) => FailureClass::Invalid,
            Self::IndexPoisoned => FailureClass::Unexpected,
            Self::StaleResource(_) => FailureClass::StaleResource,
            Self::Usage(_) | Self::Harness(_) | Self::Target(_) => FailureClass::Storage,
        }
    }

    fn refusal(&self) -> Option<String> {
        use engine::target_application::TargetApplicationError;
        match self {
            Self::Library(LibraryError::Conflict(reason))
            | Self::Index(LibraryError::Conflict(reason))
            | Self::LibraryFile(reason) => Some(reason.clone()),
            Self::StaleResource(error) => Some(error.message.clone()),
            Self::Authoring(AuthoringError::NameTaken(taken)) => Some(taken.to_string()),
            Self::Authoring(
                error @ (AuthoringError::PackageTooNew { .. } | AuthoringError::LibraryNotEmpty),
            ) => Some(error.to_string()),
            Self::Authoring(AuthoringError::PortableSchema(_)) => {
                Some("This Library file is damaged, so nothing was imported.".to_owned())
            }
            Self::Target(
                error @ (TargetApplicationError::ProjectInstructionExists { .. }
                | TargetApplicationError::ProvidedByPlugin { .. }
                | TargetApplicationError::AwaitingPluginCheck { .. }),
            ) => Some(error.to_string()),
            Self::Harness(error @ harnesses::error::HarnessError::CommittedFile { .. }) => {
                Some(error.to_string())
            }
            _ => None,
        }
    }
}

impl From<LibraryError> for SqliteLibraryBackendError {
    fn from(error: LibraryError) -> Self {
        Self::Library(error)
    }
}

impl From<AuthoringError> for SqliteLibraryBackendError {
    fn from(error: AuthoringError) -> Self {
        Self::Authoring(error)
    }
}

impl From<harnesses::error::HarnessError> for SqliteLibraryBackendError {
    fn from(error: harnesses::error::HarnessError) -> Self {
        Self::Harness(error)
    }
}

impl SqliteLibraryBackend {
    fn execute_mutation(
        &mut self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let _span = tracing::info_span!(
            "library.mutate",
            library_id = %library,
            generation = operation.generation().get(),
            operation_id = operation.operation_id().get(),
            mutation = mutations::mutation_name(mutation),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        if let LibraryMutation::Install { plan } = mutation
            && !self
                .harness_configuration
                .is_active(plan.harness, &self.harness_environment)
        {
            return Err(SqliteLibraryBackendError::Library(LibraryError::Invalid(
                "native delivery is disabled for this Harness".to_owned(),
            )));
        }
        if self.preview && self.writes_harness_folders(mutation) {
            return Err(SqliteLibraryBackendError::invalid(
                "a preview writes to no harness folder",
            ));
        }
        // Turn off: the Resources are off first, then each copy Kitling wrote leaves.
        if matches!(mutation, LibraryMutation::TurnOff { .. }) {
            return self.turn_off(library, mutation, operation);
        }
        // Replace: the replaced Resources' harness copies leave first, each journaled as its
        // own availability removal. If the install then does not go through, they go back.
        let retired = self.retire_replaced_copies(library, mutation, operation)?;
        let mut committed = false;
        let result = self.execute_admitted_mutation(library, mutation, operation, &mut committed);
        if committed {
            self.hold_until_delivered(library, retired, operation);
        } else {
            self.put_back_retired_copies(&retired);
        }
        result
    }

    /// `committed` is set once `mutation` applied, also when a later step fails.
    fn execute_admitted_mutation(
        &mut self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
        committed: &mut bool,
    ) -> Result<OperationResult<MutationExecution>, SqliteLibraryBackendError> {
        let (admission, mut outcome) =
            match self.apply_admitted_mutation(library, mutation, operation, committed)? {
                OperationResult::Completed(applied) => applied,
                OperationResult::Cancelled => return Ok(OperationResult::Cancelled),
            };
        #[cfg(test)]
        if matches!(mutation, LibraryMutation::InstallFromUpstream { .. }) {
            self.maybe_inject_failure(FailurePoint::InstallCommitted)?;
        }
        let mut indexed_model = self.indexed_read_model()?;
        self.ensure_catalog_runtime_evidence();
        self.complete_operation(operation)?;
        drop(admission);
        // A plugin's Commands can be echoed by Skills adopted before they came in; those leave
        // now, so the Commands deliver without a name clash.
        if matches!(
            mutation,
            LibraryMutation::InstallFromUpstream { .. }
                | LibraryMutation::AddUpstreamMembers { .. }
                | LibraryMutation::ResolveUpstream { .. }
        ) {
            match self.remove_delivery_echoes(library, None, operation) {
                Ok(true) => indexed_model = self.indexed_read_model()?,
                Ok(false) => {}
                Err(error) => tracing::warn!(
                    %error,
                    "could not review Resources adopted from Kitling's own copies"
                ),
            }
        }
        // A plugin's copies an earlier Library delivered, taken in after the plugin was.
        if matches!(mutation, LibraryMutation::AdoptNativeResources { .. }) {
            match self.remove_earlier_copies(library, None, operation) {
                Ok(removed) if removed.is_empty() => {}
                Ok(removed) => {
                    outcome.forget_resources(&removed);
                    indexed_model = self.indexed_read_model()?;
                }
                Err(error) => tracing::warn!(
                    %error,
                    "could not review copies an earlier Library delivered"
                ),
            }
        }
        let read_model = resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
            &self.project_changes,
        );
        Ok(OperationResult::Completed(MutationExecution {
            read_model,
            outcome,
        }))
    }

    fn commit_step(
        &self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationOutcome>, SqliteLibraryBackendError> {
        let _span = tracing::info_span!(
            "library.mutate_step",
            operation_id = operation.operation_id().get(),
            mutation = mutations::mutation_name(mutation),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let (admission, outcome) =
            match self.apply_admitted_mutation(library, mutation, operation, &mut false)? {
                OperationResult::Completed(applied) => applied,
                OperationResult::Cancelled => return Ok(OperationResult::Cancelled),
            };
        self.complete_operation(operation)?;
        drop(admission);
        Ok(OperationResult::Completed(outcome))
    }

    fn committed_read_model(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<engine::read_models::LibraryStatusReadModel, SqliteLibraryBackendError> {
        let indexed_model = self.indexed_read_model()?;
        self.ensure_catalog_runtime_evidence();
        Ok(resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
            &self.project_changes,
        ))
    }

    fn complete_operation(
        &self,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store
                .update_operation(operation.ledger_id(), OperationLedgerState::Complete, None)
                .map(|_| ())
        })
    }

    /// Admits `mutation`, applies it, and records it as far as its last step before complete.
    /// The admission returned must stay alive until the operation is recorded complete.
    fn apply_admitted_mutation(
        &self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
        committed: &mut bool,
    ) -> Result<OperationResult<(OperationAdmission, MutationOutcome)>, SqliteLibraryBackendError>
    {
        #[cfg(test)]
        if matches!(mutation, LibraryMutation::InstallFromUpstream { .. }) {
            self.maybe_inject_failure(FailurePoint::CopiesRetired)?;
        }
        let (mutation_kind, mutation_details) = mutations::mutation_ledger_details(mutation)?;
        let admission = self.admit_operation(
            operation.ledger_id(),
            mutation_kind,
            operation.generation().get(),
            &mutation_details,
            operation.actor(),
        )?;
        #[cfg(test)]
        if let Err(error) = self.maybe_inject_failure(FailurePoint::Applying) {
            self.fail_operation_ledger(operation.ledger_id(), &error.to_string());
            return Err(error);
        }
        if operation.is_cancelled() {
            self.with_index_store(|store| {
                store
                    .update_operation(operation.ledger_id(), OperationLedgerState::Cancelled, None)
                    .map(|_| ())
            })?;
            return Ok(OperationResult::Cancelled);
        }

        let approved_before = self.approved_permissions_before(mutation, operation);
        let written_before = self.harness_folders_written_by(mutation);
        let mutation_result = self.apply_mutation(library, mutation, operation);
        let outcome = match mutation_result {
            Ok(outcome) => outcome,
            Err(error) => {
                let error_message = error.to_string();
                let ledger_state =
                    self.fail_operation_ledger(operation.ledger_id(), &error_message);
                if ledger_state == Some(OperationLedgerState::RecoveryRequired) {
                    return Err(SqliteLibraryBackendError::RecoveryRequired {
                        operation_id: operation.ledger_id().to_owned(),
                        message: error_message,
                    });
                }
                return Err(error);
            }
        };
        *committed = true;
        if let Some(mut written) = written_before {
            written.extend(
                self.harness_folders_written_by(mutation)
                    .unwrap_or_default(),
            );
            self.own_harness_writes
                .record(written, std::time::Instant::now());
        }
        let effects = outcome.effects();
        self.settle_file_approvals(mutation, &effects, approved_before.as_ref());
        if let Err(error) = self.refresh_mutation_token_footprints(&effects) {
            tracing::warn!(error = %error, "current Resource token footprints could not be refreshed");
        }
        // A delivery (the mutations that write harness folders) records its own ledger steps.
        if matches!(mutation.planned_folders(), PlannedFolders::None) {
            let ledger_result = self.complete_non_delivery_ledger(operation.ledger_id());
            if let Err(error) = ledger_result {
                let message = error.to_string();
                self.fail_operation_ledger(operation.ledger_id(), &message);
                return Err(SqliteLibraryBackendError::RecoveryRequired {
                    operation_id: operation.ledger_id().to_owned(),
                    message,
                });
            }
        }
        Ok(OperationResult::Completed((admission, outcome)))
    }
}

impl SqliteLibraryBackend {
    /// Whether `mutation` changes a harness folder: every delivery does, a deletion only when it
    /// has copies there.
    fn writes_harness_folders(&self, mutation: &LibraryMutation) -> bool {
        match mutation.planned_folders() {
            PlannedFolders::None => false,
            PlannedFolders::Copies { .. } => true,
            PlannedFolders::Deletions(plans) => plans
                .iter()
                .any(|plan| !self.harness_folders_deleted_by(plan).is_empty()),
        }
    }

    /// The harness folders [`LibraryMutation::planned_folders`] names. Read before and after the
    /// mutation applies, so copies it removes and copies it creates both count.
    fn harness_folders_written_by(&self, mutation: &LibraryMutation) -> Option<Vec<PathBuf>> {
        match mutation.planned_folders() {
            PlannedFolders::None => None,
            PlannedFolders::Copies {
                resource_id,
                removal,
            } => Some(
                self.harness_folders_of(
                    resource_id,
                    removal
                        .iter()
                        .flat_map(|removal| removal.artifact.source_paths.iter())
                        .map(String::as_str)
                        .collect(),
                ),
            ),
            PlannedFolders::Deletions(plans) => Some(
                plans
                    .iter()
                    .flat_map(|plan| self.harness_folders_deleted_by(plan))
                    .collect(),
            ),
        }
    }

    fn harness_folders_deleted_by(
        &self,
        plan: &engine::insights::deletion::ResourceDeletionPlan,
    ) -> Vec<PathBuf> {
        self.harness_folders_of(
            &plan.resource_id,
            plan.artifacts
                .iter()
                .chain(&plan.linked_aliases)
                .flat_map(|artifact| artifact.source_paths.iter().map(String::as_str))
                .collect(),
        )
    }

    fn harness_folders_of(
        &self,
        resource_id: &domain::identifiers::ResourceId,
        plan_paths: Vec<&str>,
    ) -> Vec<PathBuf> {
        let receipts = self
            .with_index_store(|store| store.installations_for_resource(resource_id.as_str()))
            .unwrap_or_default();
        receipts
            .iter()
            .flat_map(|receipt| {
                std::iter::once(receipt.artifact_root.as_str()).chain(
                    receipt
                        .linked_alias
                        .as_ref()
                        .map(|alias| alias.owner_path.as_str()),
                )
            })
            .chain(plan_paths)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    fn committed_resource_outcome(
        &self,
        resource: &domain::resource::Resource,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let resource_id = resource.id.clone();
        // The head and its parent in one read: the parent was recorded with the head in the
        // commit, so it is the version this change replaced.
        let (head_revision_id, previous_revision_id) =
            self.with_authoritative_index_store(|store| {
                let head = store
                    .resource_head(&resource_id)?
                    .map(|head| head.revision_id)
                    .ok_or_else(|| {
                        LibraryError::Invalid(format!(
                            "resource {} has no selected revision head",
                            resource_id.as_str()
                        ))
                    })?;
                let previous = store.revision_parents(&head)?.as_slice().first().cloned();
                Ok((head, previous))
            })?;
        Ok(MutationOutcome::ResourceCommitted {
            resource_id,
            head_revision_id: Box::new(head_revision_id),
            previous_revision_id: previous_revision_id.map(Box::new),
            bundle_digest: Box::new(resource.bundle_digest.clone()),
            authored_digest: Box::new(domain::lineage::AuthoredDigest::of(resource)),
            updated_at: Box::new(resource.updated_at.clone()),
        })
    }

    /// Returns the current head so plans can pin exactly what was reviewed.
    fn check_resource_precondition(
        &self,
        resource: &domain::resource::Resource,
        precondition: &domain::lineage::Precondition,
    ) -> Result<domain::identifiers::RevisionId, SqliteLibraryBackendError> {
        let head = self.with_index_store(|store| {
            Ok(store
                .resource_head(&resource.id)?
                .map(|head| head.revision_id))
        })?;
        precondition
            .check(&resource.id, head.as_ref(), resource)
            .map_err(SqliteLibraryBackendError::StaleResource)?;
        head.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("resource has no selected revision head".to_owned())
        })
    }

    fn check_resource_precondition_locked(
        &self,
        resource: &domain::resource::Resource,
        precondition: &domain::lineage::Precondition,
    ) -> Result<domain::identifiers::RevisionId, SqliteLibraryBackendError> {
        let head = self.with_authoritative_index_store_locked(|store| {
            Ok(store
                .resource_head(&resource.id)?
                .map(|head| head.revision_id))
        })?;
        precondition
            .check(&resource.id, head.as_ref(), resource)
            .map_err(SqliteLibraryBackendError::StaleResource)?;
        head.ok_or_else(|| {
            SqliteLibraryBackendError::conflict("resource has no selected revision head".to_owned())
        })
    }

    fn with_index_store<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        self.index.with(operation)
    }

    fn with_projection_index_store<T>(
        &self,
        operation: impl FnMut(&LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        self.index.with_projection(operation)
    }

    fn with_authoritative_index_store<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        self.index.with_authoritative(operation)
    }

    fn with_authoritative_index_store_locked<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        self.index.with_authoritative_locked(operation)
    }

    /// Admits one durable operation and records its `begin` and `Applying` checkpoints.
    ///
    /// The returned admission must stay alive until the operation reaches a terminal ledger
    /// state; interrupted-operation recovery never runs while any admission is held.
    fn admit_operation(
        &self,
        operation_id: &str,
        kind: &str,
        generation: u64,
        details_json: &str,
        actor: &engine::operation::Actor,
    ) -> Result<OperationAdmission, SqliteLibraryBackendError> {
        let admission = self.acquire_admission()?;
        self.with_authoritative_index_store(|store| {
            begin_operation_row(store, operation_id, kind, generation, details_json, actor)
        })?;
        Ok(admission)
    }

    fn acquire_admission(&self) -> Result<OperationAdmission, SqliteLibraryBackendError> {
        self.index.recover_interrupted_if_idle()?;
        Ok(OperationAdmission::acquire(&self.data_root)?)
    }

    fn begin_admitted_operation_locked(
        &self,
        operation: &OperationContext,
        kind: &str,
        details_json: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_authoritative_index_store_locked(|store| {
            begin_operation_row(
                store,
                operation.ledger_id(),
                kind,
                operation.generation().get(),
                details_json,
                operation.actor(),
            )
        })
    }

    /// Marks a committed operation for recovery review, logging when the ledger itself fails.
    ///
    /// The caller is already returning the original mutation error; a ledger write failure must
    /// not replace it, but it must never be silent because startup recovery then depends on the
    /// row still being open.
    fn require_operation_recovery(&self, operation: &OperationContext, message: &str) {
        if let Err(error) = self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::RecoveryRequired,
                    Some(message),
                )
                .map(|_| ())
        }) {
            tracing::error!(
                operation_id = operation.ledger_id(),
                error = %error,
                original_error = message,
                "operation ledger could not record required recovery"
            );
        }
    }

    fn fail_operation_ledger(&self, ledger_id: &str, error: &str) -> Option<OperationLedgerState> {
        self.with_index_store(|store| {
            let failed = store.fail_operation(ledger_id, error)?;
            if let Some(record) = failed {
                Ok(Some(record.state))
            } else {
                Ok(store.operation(ledger_id)?.map(|record| record.state))
            }
        })
        .unwrap_or_else(|ledger_error| {
            tracing::error!(
                operation_id = ledger_id,
                error = %ledger_error,
                original_error = error,
                "operation ledger could not record a mutation failure"
            );
            None
        })
    }

    fn complete_non_delivery_ledger(
        &self,
        ledger_id: &str,
    ) -> Result<(), SqliteLibraryBackendError> {
        self.with_index_store(|store| {
            store
                .update_operation(ledger_id, OperationLedgerState::TargetWritten, None)
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::TargetWritten)?;
        self.with_index_store(|store| {
            store
                .update_operation(ledger_id, OperationLedgerState::ReceiptRecorded, None)
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
        Ok(())
    }
}

fn begin_operation_row(
    store: &LibraryStore,
    operation_id: &str,
    kind: &str,
    generation: u64,
    details_json: &str,
    actor: &engine::operation::Actor,
) -> Result<(), LibraryError> {
    store.begin_operation_as(operation_id, kind, generation, details_json, actor.as_str())?;
    store
        .update_operation(operation_id, OperationLedgerState::Applying, None)
        .map(|_| ())
}

fn apply_source_membership_changes(
    resource: &mut domain::resource::Resource,
    resource_id: &str,
    ownership_changes: &[source_reconciliation::SourceOwnershipChange],
    observed: &[source_reconciliation::ObservedSourceCopy],
    forgotten: &[source_reconciliation::ForgottenTrackedSource],
) -> Result<bool, LibraryError> {
    let mut changed = false;
    for change in ownership_changes
        .iter()
        .filter(|change| change.resource_id == resource_id)
    {
        let current = resource
            .sources
            .iter()
            .find(|source| source.id == change.source_id)
            .map(|source| source.ownership);
        if current.is_some_and(|ownership| ownership != change.ownership) {
            resource
                .set_source_ownership(&change.source_id, change.ownership)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            changed = true;
        }
    }
    for copy in observed
        .iter()
        .filter(|copy| copy.resource_id == resource_id)
    {
        let current = resource
            .sources
            .iter()
            .find(|source| source.id == copy.source_id)
            .map(|source| source.observed_digest.as_deref());
        if current.is_some_and(|digest| digest != Some(copy.digest.as_str())) {
            resource
                .set_source_observed_digest(&copy.source_id, &copy.digest)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            changed = true;
        }
    }
    for forgotten in forgotten
        .iter()
        .filter(|forgotten| forgotten.resource_id == resource_id)
    {
        if resource
            .sources
            .iter()
            .any(|source| source.id == forgotten.source_id)
        {
            resource
                .remove_source(&forgotten.source_id)
                .map_err(|error| LibraryError::Validation(Box::new(error)))?;
            changed = true;
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod schema_tests {
    use tempfile::tempdir;

    #[test]
    fn every_written_operation_kind_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let store = storage::library_store::LibraryStore::open(root.path())?;
        for kind in crate::operation_kinds::WRITTEN {
            let operation_id = format!("kind-{kind}");
            store
                .begin_operation(&operation_id, kind, 1, "{}")
                .map_err(|error| format!("kind {kind} is refused: {error}"))?;
            let record = store
                .operation(&operation_id)?
                .ok_or_else(|| format!("kind {kind} was not recorded"))?;
            assert_eq!(record.kind, *kind, "kind {kind} reads back changed");
        }
        Ok(())
    }

    #[test]
    fn interrupted_recovery_for_all_evidence_pairs_and_corrupt_details_can_be_resolved()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{SqliteLibraryBackend, SqliteLibraryBackendError, operation_kinds};
        use engine::recovery::{RecoveryRecommendation, RecoveryResolution};
        use harnesses::inventory::HarnessEnvironment;
        use storage::LibraryError;
        use storage::library_store::{LibraryStore, OperationLedgerState};

        let root = tempdir()?;
        let home = tempdir()?;
        let backend =
            SqliteLibraryBackend::new(root.path(), HarnessEnvironment::for_home(home.path()));
        let store = LibraryStore::open(root.path())?;

        let valid_pairs = [
            (
                "op-save-eval",
                operation_kinds::UPDATE_RESOURCE,
                operation_kinds::SAVE_EVAL_SUITE,
                RecoveryResolution::Failed,
            ),
            (
                "op-replace-folder",
                operation_kinds::IMPORT_FOLDER,
                operation_kinds::REPLACE_WITH_FOLDER,
                RecoveryResolution::Cancelled,
            ),
            (
                "op-allow-perms",
                operation_kinds::APPROVE_FILES,
                operation_kinds::ALLOW_REQUESTED_PERMISSIONS,
                RecoveryResolution::Failed,
            ),
        ];
        for (op_id, kind, evidence, resolution) in valid_pairs {
            let details = serde_json::json!({ "mutation": evidence }).to_string();
            store.begin_operation(op_id, kind, 1, &details)?;
            store.update_operation(op_id, OperationLedgerState::Applying, None)?;
            store.update_operation(
                op_id,
                OperationLedgerState::RecoveryRequired,
                Some("interrupted"),
            )?;
            let record = store.operation(op_id)?.ok_or("missing op")?;
            let inspection = backend.inspect_operation(&record)?;
            assert_eq!(inspection.recommendation, RecoveryRecommendation::Review);
            backend.resolve_recovery(op_id, resolution, "reviewed")?;
            let resolved = store.operation(op_id)?.ok_or("missing resolved op")?;
            assert_eq!(resolved.state, OperationLedgerState::Failed);
        }

        for (op_id, details) in [
            ("op-corrupt-json", "{not-json"),
            (
                "op-mismatched-evidence",
                r#"{"mutation":"unrelated-evidence"}"#,
            ),
        ] {
            store.begin_operation(op_id, operation_kinds::UPDATE_RESOURCE, 1, details)?;
            store.update_operation(op_id, OperationLedgerState::Applying, None)?;
            store.update_operation(
                op_id,
                OperationLedgerState::RecoveryRequired,
                Some("interrupted"),
            )?;
            let complete =
                backend.resolve_recovery(op_id, RecoveryResolution::Complete, "cannot prove");
            assert!(
                matches!(
                    complete,
                    Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(_)))
                ),
                "{op_id}: unprovable evidence is never resolved as complete"
            );
            backend.resolve_recovery(op_id, RecoveryResolution::Failed, "escape hatch")?;
            let resolved = store.operation(op_id)?.ok_or("missing resolved op")?;
            assert_eq!(resolved.state, OperationLedgerState::Failed);
        }
        Ok(())
    }
}
