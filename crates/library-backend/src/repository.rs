//! Read-side helpers: the Target-context repository port, read-model loading, and Resource pages.

use super::usage::activity_coverage_status;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError, resource_queries};
use domain::identifiers::ResourceId;
use domain::library::LibrarySnapshot;
use domain::trust::ApprovedFiles;
use engine::usage::UsageEvidenceGateway as _;
use engine::{
    applications::OperationResult,
    ids::LibraryId,
    operation::OperationContext,
    ports::LibraryRepository,
    queries::ResourcePageRequest,
    read_models::{
        LibraryStatusReadModel, NameClash, ResolvedResource, ResourcePage, TakenCopyReason,
    },
    target_application::{DeliveryBundle, TargetContext},
};
use harnesses::file_approvals::{delivery_bundle, needs_approvals};
use harnesses::usage::NativeUsageEvidenceGateway;
use storage::LibraryError;
use storage::library_store::agent_lookup::ResolvedResourceRow;

/// The backend as the Target application's repository for one plan, with the Targets the
/// caller already discovered this step, if any: borrowed, never a copy of the backend.
pub(super) struct TargetRepository<'a> {
    backend: &'a SqliteLibraryBackend,
    targets: Option<&'a [domain::installation::HarnessTarget]>,
}

impl<'a> TargetRepository<'a> {
    pub(super) const fn new(
        backend: &'a SqliteLibraryBackend,
        targets: Option<&'a [domain::installation::HarnessTarget]>,
    ) -> Self {
        Self { backend, targets }
    }
}

impl LibraryRepository for TargetRepository<'_> {
    type Error = SqliteLibraryBackendError;

    fn load_target_context(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TargetContext, Self::Error> {
        self.backend
            .target_context(resource_id, target_id, self.targets)
    }

    fn read_verified(&self, context: &TargetContext) -> Result<DeliveryBundle, Self::Error> {
        self.backend.read_verified(context)
    }
}

impl LibraryRepository for SqliteLibraryBackend {
    type Error = SqliteLibraryBackendError;

    fn load_target_context(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TargetContext, Self::Error> {
        self.target_context(resource_id, target_id, None)
    }

    fn read_verified(&self, context: &TargetContext) -> Result<DeliveryBundle, Self::Error> {
        Ok(delivery_bundle(
            &context.resource,
            &context.bundle,
            &context.approvals,
        )?)
    }
}

impl SqliteLibraryBackend {
    fn target_context(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
        targets: Option<&[domain::installation::HarnessTarget]>,
    ) -> Result<TargetContext, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            let (resource, bundle, head_revision_id) = self.last_bundle.load(store, resource_id)?;
            let projects = store.projects()?;
            let receipts = store.installations_for_resource(resource_id.as_str())?;
            let persisted_target = store.target(target_id)?;
            let observed = {
                let mut snapshot = LibrarySnapshot {
                    schema_version: domain::library::PortablePackageVersion,
                    resources: vec![resource.clone()],
                    projects,
                    targets: Vec::new(),
                    installation_receipts: receipts.clone(),
                    history: Vec::new(),
                    harnesses: Vec::new(),
                    ignored_source_paths: None,
                };
                self.plan_inventory(&mut snapshot, targets);
                snapshot
                    .targets
                    .into_iter()
                    .find(|target| target.id == target_id)
            };
            let target = match persisted_target {
                Some(persisted) => Some(super::installation::with_current_install_roots(
                    persisted,
                    observed.as_ref(),
                )),
                None => observed,
            }
            .ok_or_else(|| LibraryError::Invalid(format!("target {target_id} was not found")))?;
            if !target.available {
                if engine::folder_access::is_waiting(std::path::Path::new(&target.root_path)) {
                    return Err(LibraryError::Invalid(
                        engine::folder_access::FolderWaiting.to_string(),
                    ));
                }
                return Err(LibraryError::Invalid(format!(
                    "target {target_id} is unavailable"
                )));
            }
            if !target.supports_kind(resource.kind) {
                return Err(LibraryError::Invalid(format!(
                    "target {target_id} does not support resource kind {:?}",
                    resource.kind
                )));
            }
            let existing_receipt = receipts.into_iter().find(|receipt| {
                receipt.resource_id == resource.id && receipt.target_id == target.id
            });
            let approvals = if needs_approvals(&resource) {
                store.file_approvals(resource.id.as_str())?
            } else {
                ApprovedFiles::default()
            };
            Ok(TargetContext {
                resource,
                bundle,
                head_revision_id,
                target,
                existing_receipt,
                approvals,
            })
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum InterruptedOperations {
    Leave,
    Settle,
}

impl SqliteLibraryBackend {
    pub(super) fn compact_read_model(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        interrupted: InterruptedOperations,
    ) -> Result<OperationResult<LibraryStatusReadModel>, SqliteLibraryBackendError> {
        let _span = tracing::info_span!(
            "library.refresh",
            library_id = %library,
            generation = operation.generation().get(),
            operation_id = operation.operation_id().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }

        self.refresh_catalog_runtime_evidence();
        let mut indexed_model = self.indexed_read_model()?;
        if interrupted == InterruptedOperations::Settle
            && !indexed_model.recovery_operations.is_empty()
            && self.settle_interrupted_operations()
        {
            indexed_model = self.indexed_read_model()?;
        }
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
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
        Ok(OperationResult::Completed(read_model))
    }
}

impl SqliteLibraryBackend {
    /// What has `resource_id`'s place, as its details say; none when that can't be read, so the
    /// row only says that something has.
    fn name_clashes(
        &self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Vec<NameClash> {
        let detail = match self.read_reviewed_detail(library, resource_id, operation) {
            Ok(OperationResult::Completed(detail)) => detail,
            Ok(_) => return Vec::new(),
            Err(error) => {
                tracing::warn!(%resource_id, %error, "could not read what has an item's place");
                return Vec::new();
            }
        };
        detail
            .taken_copies
            .into_iter()
            .filter(|copy| {
                matches!(
                    copy.reason,
                    TakenCopyReason::NameTaken { .. } | TakenCopyReason::NameInUse(_)
                )
            })
            .map(|copy| {
                let mut harnesses = Vec::new();
                for target in &detail.targets {
                    if copy.target_ids.iter().any(|id| *id == target.id.as_str())
                        && !harnesses.contains(&target.harness)
                    {
                        harnesses.push(target.harness);
                    }
                }
                NameClash { harnesses, copy }
            })
            .collect()
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn read_resource_page_impl(
        &self,
        library: &LibraryId,
        request: &ResourcePageRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourcePage>, SqliteLibraryBackendError> {
        let _span = tracing::debug_span!(
            "library.read_resource_page",
            library_id = %library,
            generation = operation.generation().get(),
            offset = request.offset,
            limit = request.limit,
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }

        let active_harnesses = self.active_harnesses();
        let names_taken = self.taken_names.resource_ids(&active_harnesses);
        let indexed_page = self.with_index_store(|store| {
            store.indexed_resource_page_with_names_taken(
                request,
                Some(&active_harnesses),
                &names_taken,
            )
        })?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let observer_statuses =
            self.with_index_store(|store| store.activity_observer_statuses())?;
        let usage_catalog = NativeUsageEvidenceGateway::for_harnesses(
            self.harness_environment.clone(),
            active_harnesses.clone(),
        )
        .source_catalog();
        let mut entries = indexed_page.entries;
        for entry in &mut entries {
            entry.insights.coverage.status = activity_coverage_status(
                &usage_catalog,
                &observer_statuses,
                request.harness,
                entry.insights.load_count > 0,
            );
            entry.name_taken_in = self.taken_names.of(entry.id.as_str(), &active_harnesses);
        }
        // Reads the copies on disk, so only for a page of waiting Resources.
        if request.not_synced {
            self.sharing_metadata(|| {
                for entry in &mut entries {
                    if operation.is_cancelled() {
                        break;
                    }
                    entry.name_clashes = self.name_clashes(library, &entry.id, operation);
                }
            });
            if operation.is_cancelled() {
                return Ok(OperationResult::Cancelled);
            }
        }

        // A skill, agent, or command an enabled plugin loads at user scope is available there,
        // though Kitling keeps no copy. Decided from the inventory as last observed; no plugin
        // file is read.
        let plugins = self.plugins.peek();
        if !plugins.members().is_empty() {
            self.with_index_store(|store| {
                for entry in entries
                    .iter_mut()
                    .filter(|entry| plugins.provides(entry.kind))
                {
                    let Some(resource) = store.resource_metadata(entry.id.as_str())? else {
                        continue;
                    };
                    let upstream = super::backend::upstream_plugin(store, &resource, &plugins)?;
                    entry.plugin_harnesses = engine::plugin_provision::user_plugin_harnesses(
                        &plugins,
                        resource.kind,
                        &resource.bundle_digest,
                        upstream.as_ref(),
                    )
                    .into_iter()
                    .filter(|harness| active_harnesses.contains(harness))
                    .collect();
                }
                Ok(())
            })?;
        }

        Ok(OperationResult::Completed(ResourcePage {
            library_id: library.clone(),
            generation: operation.generation(),
            query: request.query.clone(),
            kind: request.kind,
            harness: request.harness,
            scope: request.scope.clone(),
            activity_window: request.activity_window,
            sort: request.sort,
            instruction_filter: request.instruction_filter,
            off_filter: request.off_filter,
            tag: request.tag.clone(),
            source: request.source.clone(),
            not_synced: request.not_synced,
            offset: request.offset,
            limit: request.limit,
            total_count: indexed_page.total_count,
            on_count: indexed_page.on_count,
            off_count: indexed_page.off_count,
            kind_counts: indexed_page.kind_counts,
            tag_counts: indexed_page.tag_counts,
            untagged_count: indexed_page.untagged_count,
            not_synced_count: indexed_page.not_synced_count,
            entries,
        }))
    }
}

pub(super) fn resolved_resource(
    kind: domain::resource::ResourceKind,
    row: ResolvedResourceRow,
) -> Result<ResolvedResource, SqliteLibraryBackendError> {
    let invalid =
        |error: domain::errors::ValidationError| SqliteLibraryBackendError::validation(error);
    Ok(ResolvedResource {
        resource_id: ResourceId::try_new(row.resource_id).map_err(invalid)?,
        kind,
        name: row.name,
        slug: row.slug,
        head_revision_id: domain::identifiers::RevisionId::try_new(row.head_revision_id)
            .map_err(invalid)?,
        bundle_digest: domain::identifiers::BundleDigest::try_new(row.bundle_digest)
            .map_err(invalid)?,
        authored_digest: row.authored_digest,
        updated_at: row.updated_at,
    })
}
