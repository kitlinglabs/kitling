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
    read_models::{LibraryStatusReadModel, ResolvedResource, ResourcePage},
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
    /// The Resource, its verified bytes, the Target (from `targets` when the caller already
    /// discovered them, else discovered now) and its receipt, for Target work.
    fn target_context(
        &self,
        resource_id: &ResourceId,
        target_id: &str,
        targets: Option<&[domain::installation::HarnessTarget]>,
    ) -> Result<TargetContext, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            let Some((resource, bundle)) = store.resource_with_files(resource_id.as_str())? else {
                return Err(LibraryError::Invalid(format!(
                    "resource {} was not found",
                    resource_id.as_str()
                )));
            };
            let head_revision_id = store
                .resource_head(resource_id)?
                .ok_or_else(|| {
                    LibraryError::Invalid(format!(
                        "resource {} has no selected revision head",
                        resource_id.as_str()
                    ))
                })?
                .revision_id;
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

/// Whether a read-model load may resolve provably complete install recoveries first.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum RecoveryRepair {
    /// Read only: no ledger, recovery, or receipt writes.
    None,
    /// Complete interrupted linked installs whose owner and link are verified.
    ProvenLinkedInstalls,
}

impl SqliteLibraryBackend {
    pub(super) fn compact_read_model(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
        repair: RecoveryRepair,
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

        self.ensure_catalog_runtime_evidence();
        let mut indexed_model = self.indexed_read_model()?;
        if repair == RecoveryRepair::ProvenLinkedInstalls
            && indexed_model.attention_count > 0
            && self.repair_proven_linked_installs()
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
        );
        Ok(OperationResult::Completed(read_model))
    }
}

impl SqliteLibraryBackend {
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

        let awaited = self.awaited_delivery.current();
        let indexed_page =
            self.with_index_store(|store| store.indexed_resource_page(request, &awaited))?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let observer_statuses =
            self.with_index_store(|store| store.activity_observer_statuses())?;
        let usage_catalog = NativeUsageEvidenceGateway::for_harnesses(
            self.harness_environment.clone(),
            self.harness_configuration
                .active_harnesses(&self.harness_environment),
        )
        .source_catalog();
        let harness_lens = request
            .harness
            .filter(|_| request.harness_operator == engine::queries::ResourceFilterOperator::Is);
        let mut entries = indexed_page.entries;
        for entry in &mut entries {
            entry.insights.coverage.status = activity_coverage_status(
                &usage_catalog,
                &observer_statuses,
                harness_lens,
                entry.insights.load_count > 0,
            );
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
                    );
                }
                Ok(())
            })?;
        }

        Ok(OperationResult::Completed(ResourcePage {
            library_id: library.clone(),
            generation: operation.generation(),
            query: request.query.clone(),
            kind: request.kind,
            kind_operator: request.kind_operator,
            harness: request.harness,
            harness_operator: request.harness_operator,
            scope: request.scope.clone(),
            activity_window: request.activity_window,
            sort: request.sort,
            instruction_filter: request.instruction_filter,
            needs_attention: request.needs_attention,
            only_off: request.only_off,
            tag: request.tag.clone(),
            offset: request.offset,
            limit: request.limit,
            total_count: indexed_page.total_count,
            kind_counts: indexed_page.kind_counts,
            harness_counts: indexed_page.harness_counts,
            entries,
        }))
    }
}

pub(super) fn resolved_resource(
    kind: domain::resource::ResourceKind,
    row: ResolvedResourceRow,
) -> Result<ResolvedResource, SqliteLibraryBackendError> {
    let invalid = |error: domain::errors::ValidationError| {
        SqliteLibraryBackendError::Index(LibraryError::Validation(Box::new(error)))
    };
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
