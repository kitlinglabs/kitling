//! The engine [`LibraryBackend`] Adapter: every capability the Library coordinator dispatches.

use super::repository::{RecoveryRepair, resolved_resource};
use super::usage::activity_coverage_status;
use super::{
    SqliteLibraryBackend, SqliteLibraryBackendError, resource_queries, source_reconciliation,
};
use chrono::Utc;
use domain::identifiers::ResourceId;
use domain::{harness::HarnessId, library::LibrarySnapshot};
use engine::ports::HarnessTargetGateway as _;
use engine::project_trust::ProjectTrustSummary;
use engine::usage::UsageEvidenceGateway as _;
use engine::{
    applications::{
        ActivityObservationOutcome, DraftClearOutcome, LibraryBackend, LinkedInstallPlanInput,
        MutationExecution, OperationResult, ResourceDeletionInput, SourceRefreshOutcome,
        TargetArtifactPreviewInput, TargetInstallPlanInput,
    },
    ids::LibraryId,
    insights::{
        activity::{
            ActivityDaySummary, ActivityWindow, ResourceActivityReadModel, ResourceActivityRequest,
        },
        deletion::ResourceDeletionPlan,
        usage_overview::{
            HarnessEvidence, ResourceDelivery, UsageEvidenceSet, UsageOverviewRequest,
            context_snapshots, utc_day_start_ms,
        },
    },
    library_runtime::SourceRefreshRequest,
    mutations::LibraryMutation,
    operation::OperationContext,
    queries::{MAX_RESOLUTION_CANDIDATES, ResourcePageRequest, ResourceSelector},
    read_models::{LibraryStatusReadModel, ResourceDetail, ResourcePage, ResourceResolution},
    recovery::RecoveryInspection,
    target_application::TargetApplication,
    usage::{ActivityScanRequest, UsageObservationApplication, UsageSupport},
};
use harnesses::{
    adapter::observe_runtime_catalog, runtime::RuntimeProbeLimits,
    usage::NativeUsageEvidenceGateway,
};
use std::collections::HashMap;
use std::path::Path;
use storage::{
    LibraryError,
    authoring::{AuthoringError, LibraryWriteSession},
    library_store::{LibraryStore, retention::StorageMaintenance},
};

fn approval_status(
    store: &LibraryStore,
    resource: &domain::resource::Resource,
    bundle: &engine::canonical_bundle::CanonicalBundle,
    declined: &[domain::trust::FileApproval],
) -> Result<(usize, bool), LibraryError> {
    if !harnesses::file_approvals::needs_approvals(resource) {
        return Ok((0, false));
    }
    let approved = store.file_approvals(resource.id.as_str())?;
    let decisions = harnesses::file_approvals::approvable_files(resource, bundle);
    let mut awaiting = 0_usize;
    let mut unreadable = false;
    for decision in decisions {
        let kind = domain::trust::ApprovalKind::Permissions;
        if approved.approves(&decision.path, &decision.digest, kind) {
            continue;
        }
        if matches!(
            decision.permissions,
            Some(engine::install_preview::PermissionsAsk::Unreadable)
        ) {
            unreadable = true;
        }
        if !declined.contains(&domain::trust::FileApproval {
            path: decision.path.clone(),
            digest: decision.digest.clone(),
            kind,
        }) {
            awaiting += decision.approvals().len();
        }
    }
    Ok((awaiting, unreadable))
}

fn declined_permissions(
    resource: &domain::resource::Resource,
    declined: Vec<domain::trust::FileApproval>,
) -> Vec<domain::trust::FileApproval> {
    declined
        .into_iter()
        .filter(|decline| {
            decline.kind == domain::trust::ApprovalKind::Permissions
                && resource
                    .files
                    .iter()
                    .any(|file| file.matches_approval(decline))
        })
        .collect()
}

fn scope_detail_to_active_harnesses(
    detail: &mut ResourceDetail,
    active_harnesses: &[domain::harness::HarnessId],
) {
    let target_is_active = |target_id: &str| {
        detail
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
            .is_some_and(|target| active_harnesses.contains(&target.harness))
    };
    detail
        .installation_receipts
        .retain(|receipt| active_harnesses.contains(&receipt.harness));
    let active_sources: Vec<_> = detail
        .resource
        .sources
        .iter()
        .filter(|source| active_harnesses.contains(&source.harness))
        .cloned()
        .collect();
    if active_sources.len() != detail.resource.sources.len() {
        let _ = detail.resource.replace_sources(active_sources);
    }
    detail
        .plugin_provided
        .retain(|provided| target_is_active(&provided.target_id));
    detail
        .plugin_deferred
        .retain(|target_id| target_is_active(target_id));
    detail
        .plugin_may_load
        .retain(|load| active_harnesses.contains(&load.harness));
    detail
        .own_copy_targets
        .retain(|target_id| target_is_active(target_id));
    detail
        .removable_copies
        .retain(|target_id| target_is_active(target_id));
    detail
        .excluded_target_ids
        .retain(|target_id| target_is_active(target_id));
    detail
        .taken_instruction_files
        .retain(|taken| target_is_active(&taken.target_id));
    detail
        .instruction_overrides
        .retain(|override_file| target_is_active(&override_file.target_id));
    for copy in &mut detail.taken_copies {
        copy.target_ids
            .retain(|target_id| target_is_active(target_id));
    }
    detail
        .taken_copies
        .retain(|copy| !copy.target_ids.is_empty());
}

struct LoadedResourceDetail {
    resource: domain::resource::Resource,
    head_revision_id: domain::identifiers::RevisionId,
    head_origin: Option<domain::revision::RevisionOrigin>,
    projects: Vec<domain::library::Project>,
    installation_receipts: Vec<domain::installation::InstallationReceipt>,
    withheld_by_project: bool,
    excluded_target_ids: Vec<String>,
    off: bool,
    awaiting_approval: usize,
    declined_permissions: Vec<domain::trust::FileApproval>,
    permissions_unreadable: bool,
    upstream_plugin: Option<engine::plugin_provision::UpstreamPlugin>,
    recent_saved_copies: Vec<engine::read_models::SavedCopyNote>,
}

/// The Projects whose settings may decide plugins: only those the user trusts, since a cloned
/// repository's settings are otherwise not the user's.
fn trusted_projects(
    projects: &[domain::library::Project],
    trusted: &std::collections::BTreeSet<String>,
) -> Vec<domain::library::Project> {
    projects
        .iter()
        .filter(|project| trusted.contains(&project.id))
        .cloned()
        .collect()
}

/// The marketplace plugin `resource` follows (catalog repository, plugin, member path), read
/// only when an observed plugin provides a member of the Resource's kind; `None` otherwise.
pub(super) fn upstream_plugin(
    store: &LibraryStore,
    resource: &domain::resource::Resource,
    plugins: &engine::plugin_provision::PluginInventory,
) -> Result<Option<engine::plugin_provision::UpstreamPlugin>, LibraryError> {
    if !plugins.provides(resource.kind) {
        return Ok(None);
    }
    let Some((kind, member_path)) = store.upstream_membership(resource.id.as_str())? else {
        return Ok(None);
    };
    let domain::upstream::UpstreamSourceKind::Marketplace {
        catalog, plugin, ..
    } = kind
    else {
        return Ok(None);
    };
    Ok(Some(engine::plugin_provision::UpstreamPlugin {
        repository: catalog.url.identity(),
        plugin: plugin.to_string(),
        member_path: member_path.map(|path| path.to_string()),
    }))
}

impl SqliteLibraryBackend {
    /// The detail of `resource_id`: the Targets in `known` when a delivery pass already
    /// discovered them, otherwise discovered now.
    #[allow(clippy::too_many_lines)]
    fn read_resource_detail(
        &self,
        library: &LibraryId,
        resource_id: &ResourceId,
        review_plugin_copies: bool,
        known: Option<&[domain::installation::HarnessTarget]>,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, SqliteLibraryBackendError> {
        let _span = tracing::debug_span!(
            "library.read_resource",
            library_id = %library,
            resource_id = %resource_id,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        #[cfg(feature = "test-hooks")]
        super::test_hooks::run_read_hook();
        let plugins = self.plugins.snapshot();
        let LoadedResourceDetail {
            resource,
            head_revision_id,
            head_origin,
            projects,
            installation_receipts,
            withheld_by_project,
            excluded_target_ids,
            off,
            awaiting_approval,
            declined_permissions,
            permissions_unreadable,
            upstream_plugin,
            recent_saved_copies,
        } = self.with_projection_index_store(|store| {
            let Some(metadata) = store.resource_metadata(resource_id.as_str())? else {
                return Err(LibraryError::NotFound(format!(
                    "resource {} was not found",
                    resource_id.as_str()
                )));
            };
            // Verified on every open; the plans that follow a delivery pass's detail read
            // reuse the bundle read here.
            let (resource, bundle, head_revision_id) =
                self.last_bundle
                    .load_verified(store, resource_id, metadata)?;
            let head_origin = store.revision_origin(&head_revision_id)?;
            let projects = store.projects()?;
            let installation_receipts = store.installations_for_resource(resource_id.as_str())?;
            let withheld_by_project = !store.withholding_projects(&resource)?.is_empty();
            let excluded_target_ids = store.delivery_exclusions(resource_id.as_str())?;
            let off = store.is_off(resource_id.as_str())?;
            let file_declines = store.file_declines(resource_id.as_str())?;
            let (awaiting_approval, permissions_unreadable) =
                approval_status(store, &resource, &bundle, &file_declines)?;
            let declined_permissions = declined_permissions(&resource, file_declines);
            let upstream_plugin = upstream_plugin(store, &resource, &plugins)?;
            let recent_saved_copies = store.recent_saved_copies(resource_id, &head_revision_id)?;
            Ok(LoadedResourceDetail {
                resource,
                head_revision_id,
                head_origin,
                projects,
                installation_receipts,
                withheld_by_project,
                excluded_target_ids,
                off,
                awaiting_approval,
                declined_permissions,
                permissions_unreadable,
                upstream_plugin,
                recent_saved_copies,
            })
        })?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let mut snapshot = LibrarySnapshot {
            schema_version: domain::library::PortablePackageVersion,
            resources: vec![resource.clone()],
            projects,
            targets: Vec::new(),
            installation_receipts,
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: None,
        };
        self.plan_inventory(&mut snapshot, known);
        let plugin_targets = self.plugin_targets_of(
            &plugins,
            &resource,
            upstream_plugin.as_ref(),
            &snapshot.targets,
            &snapshot.projects,
        );
        // Only the app's detail view reviews copies on disk; reconciliation and protocol reads
        // inspect nothing.
        let removable_copies = if review_plugin_copies {
            self.review_provided_copies(
                &resource,
                &head_revision_id,
                &mut snapshot.installation_receipts,
                &plugin_targets.provided,
            )?
        } else {
            Vec::new()
        };
        let own_copy_targets =
            self.own_copy_targets(&resource, &snapshot.projects, &snapshot.targets);
        let plugin_may_load = engine::plugin_provision::cached_plugin_loads(
            &plugins,
            resource.kind,
            resource.slug.as_str(),
            &snapshot.targets,
        );
        let mut detail = ResourceDetail {
            resource,
            head_revision_id,
            head_origin,
            projects: snapshot.projects,
            targets: snapshot.targets,
            installation_receipts: snapshot.installation_receipts,
            withheld_by_project,
            excluded_target_ids,
            off,
            awaiting_approval,
            declined_permissions,
            permissions_unreadable,
            plugin_provided: plugin_targets.provided,
            plugin_deferred: plugin_targets.deferred,
            plugin_may_load,
            own_copy_targets,
            removable_copies,
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            recent_saved_copies,
        };
        // Like the copy review above, only the app's detail view inspects the copies on disk and
        // scopes the returned detail to active harnesses (keeping durable receipts/sources for
        // disabled or uninstalled harnesses intact in SQLite for deletion and re-enable).
        if review_plugin_copies {
            let active_harnesses = self.active_harnesses();
            detail.taken_instruction_files =
                self.taken_instruction_files(&detail, &active_harnesses);
            detail.instruction_overrides =
                super::taken_instruction::instruction_overrides(&detail, &active_harnesses);
            detail.taken_copies = self.taken_copies(&detail, &active_harnesses);
            scope_detail_to_active_harnesses(&mut detail, &active_harnesses);
        }
        Ok(OperationResult::Completed(detail))
    }

    pub(super) fn plugin_targets_of(
        &self,
        plugins: &engine::plugin_provision::PluginInventory,
        resource: &domain::resource::Resource,
        upstream_plugin: Option<&engine::plugin_provision::UpstreamPlugin>,
        targets: &[domain::installation::HarnessTarget],
        projects: &[domain::library::Project],
    ) -> engine::plugin_provision::PluginTargets {
        let mut plugin_targets = engine::plugin_provision::plugin_targets(
            plugins,
            &harnesses::plugins::plugin_harnesses_loading(resource.kind),
            resource.kind,
            &resource.bundle_digest,
            upstream_plugin,
            targets,
            projects,
        );
        // A harness whose copy is a link into a plugin's folder reads that plugin's skill, and
        // Kitling never writes into a plugin's folder: the Target counts as provided by it.
        for (target_id, plugin) in harnesses::plugins::targets_linked_into_plugins(
            &self.harness_environment,
            resource,
            targets,
        ) {
            if plugin_targets
                .provided
                .iter()
                .any(|provided| provided.target_id == target_id)
            {
                continue;
            }
            plugin_targets
                .deferred
                .retain(|deferred| *deferred != target_id);
            plugin_targets
                .provided
                .push(engine::read_models::PluginProvidedTarget {
                    target_id,
                    plugin: domain::trust::visible_text(&plugin),
                    marketplace_repository: None,
                    plugin_id: None,
                    switch: None,
                    from: None,
                });
        }
        plugin_targets
    }

    /// For each of `resources`, the harnesses that load it from one of their own plugins, each
    /// plugin once per harness, and the plugin skills their harness turns off
    /// ([`engine::read_models::PluginLoad::loads`]): what deleting it or turning it off leaves
    /// loading it, and what turning it on turns on again. Targets are discovered once for all of
    /// them. A read that fails is logged and reads as none.
    pub(super) fn plugin_loads(
        &self,
        resources: &[&domain::resource::Resource],
        projects: &[domain::library::Project],
    ) -> Vec<Vec<engine::read_models::PluginLoad>> {
        let plugins = self.plugins.snapshot();
        let upstream = self.with_projection_index_store(|store| {
            resources
                .iter()
                .map(|resource| upstream_plugin(store, resource, &plugins))
                .collect::<Result<Vec<_>, _>>()
        });
        let upstream = match upstream {
            Ok(upstream) => upstream,
            Err(error) => {
                tracing::warn!(%error, "could not read which plugins load Resources");
                return vec![Vec::new(); resources.len()];
            }
        };
        let mut snapshot = LibrarySnapshot {
            schema_version: domain::library::PortablePackageVersion,
            resources: Vec::new(),
            projects: projects.to_vec(),
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: None,
        };
        self.apply_inventory(&mut snapshot);
        resources
            .iter()
            .zip(&upstream)
            .map(|(resource, upstream)| {
                let provided = self
                    .plugin_targets_of(
                        &plugins,
                        resource,
                        upstream.as_ref(),
                        &snapshot.targets,
                        &snapshot.projects,
                    )
                    .provided;
                let mut loads = Vec::<engine::read_models::PluginLoad>::new();
                for provided in provided {
                    let Some(target) = snapshot
                        .targets
                        .iter()
                        .find(|target| target.id.as_str() == provided.target_id)
                    else {
                        continue;
                    };
                    let load = engine::read_models::PluginLoad {
                        harness: target.harness,
                        plugin: provided.plugin,
                        plugin_id: provided.plugin_id,
                        switch: provided.switch,
                        from: provided.from,
                        unconfirmed: false,
                    };
                    if !loads.contains(&load) {
                        loads.push(load);
                    }
                }
                loads.extend(engine::plugin_provision::cached_plugin_loads(
                    &plugins,
                    resource.kind,
                    resource.slug.as_str(),
                    &snapshot.targets,
                ));
                loads
            })
            .collect()
    }
}

impl LibraryBackend for SqliteLibraryBackend {
    type Error = SqliteLibraryBackendError;

    fn refresh(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error> {
        self.move_copies_into_plugins(library, operation);
        self.remove_copies_another_plugin_gives(library, operation);
        self.remove_stale_placeholders();
        self.compact_read_model(library, operation, RecoveryRepair::ProvenLinkedInstalls)
    }

    fn read_status(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error> {
        self.compact_read_model(library, operation, RecoveryRepair::None)
    }

    fn read_resource_ids(
        &mut self,
        after: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceId>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        #[cfg(feature = "test-hooks")]
        super::test_hooks::run_read_hook();
        let ids = self.with_projection_index_store(|store| {
            store.resource_ids_after(after.map(ResourceId::as_str), limit)
        })?;
        let ids = ids
            .into_iter()
            .map(ResourceId::try_new)
            .collect::<Result<Vec<_>, _>>()
            .map_err(SqliteLibraryBackendError::validation)?;
        Ok(OperationResult::Completed(ids))
    }

    fn read_resource_page(
        &mut self,
        library: &LibraryId,
        request: &ResourcePageRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourcePage>, Self::Error> {
        self.read_resource_page_impl(library, request, operation)
    }

    fn read_resource(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        review_plugin_copies: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, Self::Error> {
        self.read_resource_detail(library, resource_id, review_plugin_copies, None, operation)
    }

    fn read_resource_for_delivery(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        targets: &[domain::installation::HarnessTarget],
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, Self::Error> {
        self.read_resource_detail(library, resource_id, false, Some(targets), operation)
    }

    fn preview_install(
        &mut self,
        library: &LibraryId,
        source: &engine::install_preview::InstallSource,
        project_id: Option<&str>,
        operation: &OperationContext,
    ) -> Result<
        OperationResult<
            Result<
                engine::install_preview::InstallPreview,
                engine::install_preview::InstallRefusal,
            >,
        >,
        Self::Error,
    > {
        let _span = tracing::debug_span!(
            "library.preview_install",
            library_id = %library,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let project = self.install_project(project_id, None)?;
        let preview = self
            .install_preview(source, project.as_ref())?
            .map(|(preview, _)| preview);
        Ok(OperationResult::Completed(preview))
    }

    fn read_approval_review(
        &mut self,
        _library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::install_preview::ApprovalReview>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(
            self.approval_review(resource_id)?,
        ))
    }

    fn read_waiting_approvals(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::install_preview::WaitingApprovals>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(
            self.with_projection_index_store(|store| store.waiting_approvals(&crate::RULES))?,
        ))
    }

    fn read_numbered_copies(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::read_models::NumberedCopy>>, Self::Error> {
        self.numbered_copy_review(operation)
    }

    fn resolve_numbered_copies(
        &mut self,
        library: &LibraryId,
        remove: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error> {
        self.resolve_numbered_copy_review(library, remove, operation)
    }

    fn read_upstream(
        &mut self,
        _library: &LibraryId,
        query: &engine::upstream::UpstreamQuery,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::upstream::UpstreamAnswer>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(self.upstream_answer(query)?))
    }

    fn record_update_check(
        &mut self,
        _library: &LibraryId,
        source_id: &domain::identifiers::UpstreamSourceId,
        write: &engine::upstream::UpdateCheckWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.record_update_check(source_id.as_str(), write))?;
        Ok(OperationResult::Completed(()))
    }

    fn record_marketplace_follow(
        &mut self,
        _library: &LibraryId,
        write: &engine::marketplace_follow::MarketplaceFollowWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.record_marketplace_follow(write))?;
        Ok(OperationResult::Completed(()))
    }

    fn record_publication(
        &mut self,
        _library: &LibraryId,
        write: &engine::publication::PublicationWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.record_publication(write))?;
        Ok(OperationResult::Completed(()))
    }

    fn read_project_trust(
        &mut self,
        library: &LibraryId,
        project_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<ProjectTrustSummary>, Self::Error> {
        let _span = tracing::debug_span!(
            "library.read_project_trust",
            library_id = %library,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let (project, projects, trust, reviews, delivery_states) = self
            .with_projection_index_store(|store| {
                let projects = store.projects()?;
                let project = projects
                    .iter()
                    .find(|project| project.id == project_id)
                    .cloned()
                    .ok_or_else(|| {
                        LibraryError::NotFound(format!("project {project_id} was not found"))
                    })?;
                let trust = store
                    .project_trust_records(None)?
                    .into_iter()
                    .find(|trust| trust.project_id == project_id);
                let reviews = store.project_resource_reviews(&crate::RULES, project_id)?;
                let mut delivery_states = Vec::with_capacity(reviews.len());
                for review in &reviews {
                    let id = review.resource.id.as_str();
                    delivery_states.push(ProjectDeliveryState {
                        head_revision_id: store
                            .resource_head(&review.resource.id)?
                            .map(|head| head.revision_id),
                        off: store.is_off(id)?,
                        excluded_target_ids: store.delivery_exclusions(id)?,
                        installation_receipts: store.installations_for_resource(id)?,
                    });
                }
                Ok((project, projects, trust, reviews, delivery_states))
            })?;
        let mut summary = ProjectTrustSummary::build(&project, trust.as_ref(), &reviews);
        if !reviews.is_empty() {
            let active_harnesses = self
                .harness_configuration
                .active_harnesses(&self.harness_environment);
            let mut snapshot = LibrarySnapshot {
                schema_version: domain::library::PortablePackageVersion,
                resources: Vec::new(),
                projects: projects.clone(),
                targets: Vec::new(),
                installation_receipts: Vec::new(),
                history: Vec::new(),
                harnesses: Vec::new(),
                ignored_source_paths: None,
            };
            self.apply_inventory(&mut snapshot);
            populate_project_trust_delivery(
                &mut summary,
                project_id,
                &reviews,
                &delivery_states,
                &projects,
                &snapshot.targets,
                &active_harnesses,
            );
        }
        Ok(OperationResult::Completed(summary))
    }

    fn read_revision_files(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::read_models::RevisionFiles>, Self::Error> {
        let _span = tracing::debug_span!(
            "library.read_revision_files",
            library_id = %library,
            resource_id = %resource_id,
            revision_id = %revision_id,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let files =
            self.with_index_store(|store| store.revision_files(resource_id, revision_id))?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(files))
    }

    fn read_revision_changes(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::revision_changes::RevisionChanges>, Self::Error> {
        let _span = tracing::debug_span!(
            "library.read_revision_changes",
            library_id = %library,
            resource_id = %resource_id,
            revision_id = %revision_id,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let changes =
            self.with_index_store(|store| store.revision_changes(resource_id, revision_id))?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(changes))
    }

    fn read_resource_revisions(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        limit: usize,
        include_unpublished: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<domain::revision::ResourceRevision>>, Self::Error> {
        let _span = tracing::debug_span!(
            "library.read_resource_revisions",
            library_id = %library,
            resource_id = %resource_id,
            generation = operation.generation().get(),
            limit,
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let revisions = self.with_index_store(|store| {
            if include_unpublished {
                store.resource_revision_history(resource_id.as_str(), limit)
            } else {
                store.resource_revisions(resource_id.as_str(), limit)
            }
        })?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(revisions))
    }

    fn read_resource_draft(
        &mut self,
        _library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<domain::draft::ResourceDraft>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let draft = Self::read_resource_draft(self, resource_id)?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(draft))
    }

    fn persist_resource_draft(
        &mut self,
        _library: &LibraryId,
        draft: &domain::draft::ResourceDraft,
        operation: &OperationContext,
    ) -> Result<OperationResult<domain::draft::ResourceDraftWriteOutcome>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let outcome = Self::persist_resource_draft(self, draft)?;
        Ok(OperationResult::Completed(outcome))
    }

    fn read_eval_runs(
        &mut self,
        _library: &LibraryId,
        resource_id: Option<&domain::identifiers::ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::EvalRunRecord>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.eval_runs(resource_id, limit))
            .map(OperationResult::Completed)
    }

    fn read_eval_latest_results(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::LatestEvalResults>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.eval_latest_results())
            .map(OperationResult::Completed)
    }

    fn read_eval_stored_results(
        &mut self,
        _library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::LatestEvalArm>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.eval_stored_results(resource_id))
            .map(OperationResult::Completed)
    }

    fn read_eval_skills(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::EvalSkill>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        // Every skill: the Evals page lists those with an eval or runs, and offers the rest
        // an eval.
        self.with_index_store(|store| store.eval_skills_including_untested())
            .map(OperationResult::Completed)
    }

    fn read_eval_revision(
        &mut self,
        _library: &LibraryId,
        resource_id: &domain::identifiers::ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::EvalRevision>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.eval_revision(resource_id, revision_id))
            .map(OperationResult::Completed)
    }

    fn read_eval_incoming(
        &mut self,
        _library: &LibraryId,
        resource_id: &domain::identifiers::ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<engine::eval_records::EvalIncoming>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        storage::authoring::upstream::eval_incoming(&self.data_root, resource_id)
            .map(OperationResult::Completed)
            .map_err(Into::into)
    }

    fn set_eval_checks(
        &mut self,
        _library: &LibraryId,
        resource_id: &domain::identifiers::ResourceId,
        checks: &engine::eval_records::EvalChecks,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.set_eval_checks(resource_id, checks))
            .map(OperationResult::Completed)
    }

    fn begin_eval_run(
        &mut self,
        _library: &LibraryId,
        begin: &engine::eval_records::EvalRunBegin,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.begin_eval_run(begin))
            .map(OperationResult::Completed)
    }

    fn record_eval_trial(
        &mut self,
        _library: &LibraryId,
        trial: &engine::eval_records::EvalTrialWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.record_eval_trial(trial))
            .map(OperationResult::Completed)
    }

    fn finish_eval_run(
        &mut self,
        _library: &LibraryId,
        end: &engine::eval_records::EvalRunEnd,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.finish_eval_run(end))
            .map(OperationResult::Completed)
    }

    fn interrupt_eval_runs(
        &mut self,
        _library: &LibraryId,
        runs: &[domain::eval_run::EvalRunId],
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.interrupt_eval_runs(runs))
            .map(OperationResult::Completed)
    }

    fn read_agent_eval_spend(
        &mut self,
        _library: &LibraryId,
        day: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::AgentEvalSpend>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.agent_eval_spend(day))
            .map(OperationResult::Completed)
    }

    fn record_agent_eval_spend(
        &mut self,
        _library: &LibraryId,
        entry: &engine::eval_records::AgentEvalSpendEntry,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.record_agent_eval_spend(entry))
            .map(OperationResult::Completed)
    }

    fn read_eval_trial_stats(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_estimate::TrialStats>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.eval_trial_stats())
            .map(OperationResult::Completed)
    }

    fn read_recent_loads(
        &mut self,
        _library: &LibraryId,
        now_ms: i64,
        operation: &OperationContext,
    ) -> Result<
        OperationResult<
            std::collections::BTreeMap<
                domain::identifiers::ResourceId,
                engine::eval_overview::RecentLoads,
            >,
        >,
        Self::Error,
    > {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.recent_loads(now_ms))
            .map(OperationResult::Completed)
    }

    fn read_most_used_harness(
        &mut self,
        _library: &LibraryId,
        since_ms: i64,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<HarnessId>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| store.most_used_harness(since_ms))
            .map(OperationResult::Completed)
    }

    fn read_eval_transcript(
        &mut self,
        _library: &LibraryId,
        trial: &engine::eval_records::TrialAddress,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<Vec<u8>>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(|store| {
            store.eval_transcript(
                &trial.run_id,
                &trial.arm,
                trial.harness,
                &trial.case_id,
                trial.trial_no,
            )
        })
        .map(OperationResult::Completed)
    }

    fn clear_eval_results(
        &mut self,
        _library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.with_index_store(LibraryStore::clear_eval_results)
            .map(OperationResult::Completed)
    }

    fn clear_resource_draft(
        &mut self,
        _library: &LibraryId,
        draft_id: &domain::identifiers::DraftId,
        operation: &OperationContext,
    ) -> Result<OperationResult<DraftClearOutcome>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let removed = Self::clear_resource_draft(self, draft_id)?;
        Ok(OperationResult::Completed(DraftClearOutcome {
            draft_id: draft_id.clone(),
            removed,
        }))
    }

    fn resolve_resource(
        &mut self,
        selector: &ResourceSelector,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceResolution>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let rows = self.with_projection_index_store(|store| {
            store.resolve_resources(selector.kind, &selector.value, MAX_RESOLUTION_CANDIDATES)
        })?;
        let mut resolved = rows
            .into_iter()
            .map(|row| resolved_resource(selector.kind, row))
            .collect::<Result<Vec<_>, _>>()?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let resolution = match resolved.len() {
            0 => ResourceResolution::NotFound,
            1 => ResourceResolution::Resolved(Box::new(resolved.remove(0))),
            _ => ResourceResolution::Ambiguous(resolved),
        };
        Ok(OperationResult::Completed(resolution))
    }

    fn read_resource_drafts(
        &mut self,
        resource_id: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<domain::draft::ResourceDraft>>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let drafts = self.with_index_store(|store| store.resource_drafts(resource_id, limit))?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(drafts))
    }

    #[allow(clippy::too_many_lines)]
    fn observe_sources(
        &mut self,
        library: &LibraryId,
        request: &SourceRefreshRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<SourceRefreshOutcome>, Self::Error> {
        let _span = tracing::info_span!(
            "library.observe_sources",
            library_id = %library,
            generation = operation.generation().get(),
            operation_id = operation.operation_id().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }

        self.ensure_catalog_runtime_evidence();
        let awaited = self.awaited_delivery.current();
        let active_harnesses = self.active_harnesses();
        let (snapshot, indexed_model, trusted) = self.with_index_store(|store| {
            let snapshot = store.authoritative_metadata_snapshot()?;
            let indexed_model = store.read_model(&awaited, Some(&active_harnesses))?;
            let trusted = store.trusted_project_ids()?;
            Ok((snapshot, indexed_model, trusted))
        })?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        // Startup and explicit refreshes scan fully; that is when emptied Library files are
        // restored, before the sources are compared.
        if request.full_scan {
            self.restore_missing_library_files(&snapshot.resources);
        }
        let result = source_reconciliation::refresh_snapshot_resources(
            &snapshot,
            &self.harness_environment,
            &mut self.source_inventory,
            request,
            &active_harnesses,
        )?;
        // Plugin records are read here, at native observation, and nowhere on the delivery
        // path: reconciliation consults the cache this refreshes. Only trusted Projects'
        // settings count, and the observation is committed only once this operation completes,
        // so a cancelled or failed one leaves the change for its retry to report.
        let plugins = self.plugins.read(
            &self.harness_environment,
            &active_harnesses,
            &trusted_projects(&snapshot.projects, &trusted),
        );
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let recovered_sources = source_reconciliation::recovered_tracked_sources(
            &snapshot,
            &result,
            &self.harness_environment,
            &active_harnesses,
        );
        let ownership_changes = source_reconciliation::source_ownership_changes(&snapshot, &result);
        // Copies gone beside a live one are forgotten, as are copies in folders a harness
        // manages itself; a harness that lost its only user copy stops being sent it.
        let vanished = source_reconciliation::settle_vanished_copies(
            &snapshot,
            &result.missing_sources,
            &recovered_sources,
        );
        let mut forgotten =
            source_reconciliation::forgotten_managed_sources(&snapshot, &self.harness_environment);
        forgotten.extend(vanished.forgotten);
        let deselected = source_reconciliation::deselected_user_targets(
            &vanished.deselected,
            &self.harness_environment,
        );
        // An edit made in a harness to a copy that held the head (delivered or tracked) becomes
        // the new head before the reviewed copies and the bytes read at each tracked source are
        // persisted, so the copy it refreshed never reads as changed. A delivered copy still
        // settling keeps its receipt as it was, so the next observation finds the edit again.
        let edits = self.adopt_edited_copies(library, operation);
        let statuses_persisted = self.persist_source_statuses(
            &result.missing_sources,
            &recovered_sources,
            &ownership_changes,
            &forgotten,
            &deselected,
            &edits.settling,
            &edits.synced_receipts,
            &edits.synced_sources,
            operation.operation_id().get(),
        )?;
        // Resources adopted earlier from Kitling's own delivered copies leave on their own.
        let echoes_removed = match self.remove_delivery_echoes(library, operation) {
            Ok(removed) => removed,
            Err(error) => {
                tracing::warn!(error = %error, "could not review Resources adopted from Kitling's own copies");
                false
            }
        };
        let indexed_model = if statuses_persisted
            || echoes_removed
            || edits.adopted
            || edits.synced
            || !result.missing_sources.is_empty()
        {
            self.indexed_read_model()?
        } else {
            indexed_model
        };
        let read_model = resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
        );
        // A change is recorded in the runtime's `PluginChanges`; the flag returned is not needed.
        let _ = self.commit_plugins(plugins);
        // Discovery diagnostics are handled by automatic adoption and later source scans,
        // not by a user review queue. Keep actionable Library/recovery attention separate.
        Ok(OperationResult::Completed(SourceRefreshOutcome {
            read_model,
            result: engine::read_models::SourceRefreshResult {
                settling_edits: edits.settling_edits,
                ..result
            },
        }))
    }

    fn observe_plugins(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<bool>, Self::Error> {
        let _span = tracing::info_span!(
            "library.observe_plugins",
            library_id = %library,
            operation_id = operation.operation_id().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let read = self.with_index_store(|store| {
            let projects = store.projects()?;
            Ok((projects, store.trusted_project_ids()?))
        });
        let (projects, trusted) = match read {
            Ok(read) => read,
            Err(error) => {
                // Counted, so a Library whose index keeps failing stops waiting for plugins.
                if self.plugins.record_failure() {
                    tracing::warn!(
                        "plugin observation kept failing; no plugin counts as providing"
                    );
                }
                return Err(error);
            }
        };
        let active_harnesses = self
            .harness_configuration
            .active_harnesses(&self.harness_environment);
        let plugins = self.plugins.read(
            &self.harness_environment,
            &active_harnesses,
            &trusted_projects(&projects, &trusted),
        );
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(self.commit_plugins(plugins)))
    }

    fn adopt_harness_plugins(
        &mut self,
        library: &LibraryId,
        update: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::plugin_provision::PluginAdoptionPass>, Self::Error> {
        let _span = tracing::info_span!(
            "library.adopt_harness_plugins",
            library_id = %library,
            operation_id = operation.operation_id().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.adopt_plugins(library, update, operation)
    }

    fn observe_activity(
        &mut self,
        library: &LibraryId,
        request: &ActivityScanRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ActivityObservationOutcome>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let now_ms = Utc::now().timestamp_millis();
        let mut application = UsageObservationApplication::new(
            self.clone(),
            NativeUsageEvidenceGateway::for_harnesses(
                self.harness_environment.clone(),
                self.harness_configuration
                    .active_harnesses(&self.harness_environment),
            ),
        );
        let OperationResult::Completed(run) = application
            .observe(request, now_ms, operation)
            .map_err(|error| SqliteLibraryBackendError::Usage(Box::new(error)))?
        else {
            return Ok(OperationResult::Cancelled);
        };
        for failure in &run.failures {
            tracing::warn!(
                harness = failure.source.harness.wire_value(),
                source_id = %failure.source.source_id,
                error = %failure.message,
                "usage evidence source failed"
            );
        }
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let footprints_changed = self.initialize_current_token_footprints();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        // Usage's change over time is a convenience: a failed snapshot never fails the scan.
        if let Err(error) = self.record_context_snapshots(now_ms) {
            tracing::warn!(error = %error, "context snapshot could not be recorded");
        }
        self.maintain_storage_if_idle(now_ms);
        let indexed_model = self.indexed_read_model()?;
        self.ensure_catalog_runtime_evidence();
        let read_model = resource_queries::compact_read_model(
            library,
            operation.generation(),
            indexed_model,
            &self.harness_environment,
            &self.harness_configuration,
            &self.runtime_evidence,
        );
        Ok(OperationResult::Completed(ActivityObservationOutcome {
            read_model,
            events_recorded: run.observations_recorded,
            state_changed: run.state_changed || footprints_changed,
            pending_sources: run.pending_sources,
        }))
    }

    fn read_resource_activity(
        &mut self,
        _library: &LibraryId,
        request: &ResourceActivityRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceActivityReadModel>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let storage_window = request.window;
        let harness = request.harness.map(HarnessId::wire_value);
        let (mut summary, stored_days, observer_statuses) = self.with_index_store(|store| {
            let summary = store
                .resource_activity_summary_at(
                    request.resource_id.as_str(),
                    storage_window,
                    harness,
                    request.now_ms,
                )?
                .ok_or_else(|| {
                    LibraryError::Invalid(format!(
                        "resource {} was not found",
                        request.resource_id.as_str()
                    ))
                })?;
            let days = store.resource_activity_days_at(
                request.resource_id.as_str(),
                storage_window,
                harness,
                request.now_ms,
            )?;
            let observer_statuses = store.activity_observer_statuses()?;
            Ok((summary, days, observer_statuses))
        })?;
        let usage_catalog = NativeUsageEvidenceGateway::for_harnesses(
            self.harness_environment.clone(),
            self.harness_configuration
                .active_harnesses(&self.harness_environment),
        )
        .source_catalog();
        summary.coverage.status = activity_coverage_status(
            &usage_catalog,
            &observer_statuses,
            request.harness,
            summary.coverage.confirmed_loads > 0 || summary.coverage.inferred_loads > 0,
        );
        let (stored_days, days_truncated) = stored_days;
        let days = stored_days
            .into_iter()
            .map(|day| ActivityDaySummary {
                day_start_ms: day.day_start_ms,
                load_count: day.load_count,
                context_tokens: day.instruction_tokens,
            })
            .collect();
        Ok(OperationResult::Completed(ResourceActivityReadModel {
            resource_id: request.resource_id.clone(),
            window: request.window,
            summary,
            days,
            days_truncated,
        }))
    }

    fn read_usage_evidence(
        &mut self,
        _library: &LibraryId,
        request: &UsageOverviewRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<UsageEvidenceSet>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        self.usage_evidence_set(request)
            .map(OperationResult::Completed)
    }

    fn inspect_recovery(
        &mut self,
        _library: &LibraryId,
        operation_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<RecoveryInspection>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let record = self
            .with_index_store(|store| store.operation(operation_id))?
            .ok_or_else(|| {
                SqliteLibraryBackendError::invalid(format!(
                    "recovery operation {operation_id} was not found"
                ))
            })?;
        let inspection = self.inspect_operation(&record)?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(inspection))
    }

    fn read_target_artifact_preview(
        &mut self,
        _library: &LibraryId,
        request: &TargetArtifactPreviewInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::target_application::TargetArtifactPreview>, Self::Error>
    {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let preview = TargetApplication::new(
            super::repository::TargetRepository::new(self, None),
            self.harness_target_gateway.clone(),
        )
        .preview(
            &request.resource_id,
            &request.target_id,
            &request.expected_target_root,
            &request.precondition,
            request.offset,
            request.limit,
        )
        .map_err(SqliteLibraryBackendError::Target)?;
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(preview))
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_install_plan(
        &mut self,
        _library: &LibraryId,
        request: &TargetInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::target_application::TargetInstallPlan>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        #[cfg(feature = "test-hooks")]
        {
            super::test_hooks::run_read_hook();
            super::test_hooks::note_install_plan();
        }
        if operation.actor() != &engine::operation::Actor::app()
            && let Some(resource) =
                self.with_index_store(|store| store.resource(request.resource_id.as_str()))?
        {
            self.refuse_withheld_install(&resource, operation)?;
        }
        self.refuse_plugin_target(
            &request.resource_id,
            &request.target_id,
            request.targets.as_deref(),
        )?;
        if let Some(plan) = self.prepare_folder_alias_plan(request)? {
            return Ok(OperationResult::Completed(plan));
        }
        let (
            mut plan,
            engine::target_application::DeliveryBundle {
                resource,
                bundle,
                without_permissions,
            },
        ) = TargetApplication::new(
            super::repository::TargetRepository::new(self, request.targets.as_deref()),
            self.harness_target_gateway.clone(),
        )
        .prepare_install_plan_with_delivery(
            &request.resource_id,
            &request.target_id,
            &request.expected_target_root,
            &request.precondition,
        )
        .map_err(SqliteLibraryBackendError::Target)?;
        if can_own_linked_delivery(plan.target.harness, domain::resource::ResourceKind::Skill)
            && plan.plan.shared_source.is_none()
            && plan.plan.linked_alias.is_none()
            && resource.kind == domain::resource::ResourceKind::Skill
        {
            let snapshot = self.plan_snapshot(&resource.id, request.targets.as_deref())?;
            if let Some(owner_target) = snapshot
                .targets
                .iter()
                .find(|target| target.id == plan.target.id)
                && !snapshot.installation_receipts.iter().any(|receipt| {
                    receipt.resource_id == resource.id && receipt.target_id == owner_target.id
                })
                && let Some(alias_target) = snapshot.targets.iter().find(|target| {
                    harnesses::spec::linked_delivery_eligible_at(
                        owner_target.harness,
                        target.harness,
                        domain::resource::ResourceKind::Skill,
                        target.scope,
                    ) && target.scope == owner_target.scope
                        && target.project_id == owner_target.project_id
                        && target.available
                })
                && self
                    .harness_configuration
                    .is_active(alias_target.harness, &self.harness_environment)
                && !snapshot.installation_receipts.iter().any(|receipt| {
                    receipt.resource_id == resource.id && receipt.target_id == alias_target.id
                })
                // A Project alias that reads this folder through its own takes no write of its
                // own; any other alias must be free to take its link.
                && (harnesses::linked_delivery::project_folder_owner(
                    alias_target,
                    resource.kind,
                )
                .is_ok_and(|owner| owner == Some(owner_target.harness))
                    || self
                        .harness_target_gateway
                        .render(&resource, &bundle, alias_target, None)
                        .is_ok_and(|alias_plan| {
                            alias_plan.changes.iter().all(|change| {
                                matches!(change.kind, domain::installation::ChangeKind::Create)
                            })
                        }))
                && let Ok(shared_plan) = self.harness_target_gateway.plan_shared_skill(
                    &resource,
                    &bundle,
                    owner_target,
                    &[owner_target.harness, alias_target.harness],
                )
            {
                plan.plan = shared_plan;
                if without_permissions {
                    domain::trust::mark_without_permissions(
                        &mut plan.plan.compatibility,
                        &mut plan.plan.compatibility_note,
                    );
                }
            }
        }
        if can_alias_linked_delivery(plan.target.harness) {
            // An Instruction links only where nothing is yet: over a file with other content
            // (`instruction_file_taken`) or Kitling's own regular copy the plan stays as it is,
            // so automatic delivery leaves a taken file alone and Replace can write it.
            let instruction_path_free = resource.kind
                != domain::resource::ResourceKind::Instruction
                || (!plan.plan.changes.is_empty()
                    && plan.plan.changes.iter().all(|change| {
                        matches!(change.kind, domain::installation::ChangeKind::Create)
                    }));
            if matches!(
                resource.kind,
                domain::resource::ResourceKind::Instruction | domain::resource::ResourceKind::Skill
            ) && plan.plan.shared_source.is_none()
                && plan.plan.linked_alias.is_none()
                && instruction_path_free
            {
                let snapshot = self.plan_snapshot(&resource.id, request.targets.as_deref())?;
                let alias_target = snapshot
                    .targets
                    .iter()
                    .find(|target| target.id == plan.target.id);
                // A folder Kitling adopted as this Resource's own native source already holds it
                // at the alias path: the plan leaves that real folder as it is, and a link over
                // it would only be refused as a changed target.
                let holds_own_source = |alias_target: &domain::installation::HarnessTarget| {
                    harnesses::catalog::render(&resource, &bundle, alias_target).is_ok_and(
                        |rendered| {
                            let artifact = Path::new(&rendered.root_path)
                                .join(&rendered.artifact_relative_path);
                            resource.sources.iter().any(|source| {
                                source.status != domain::resource::SourceStatus::Missing
                                    && source.harness == alias_target.harness
                                    && source.scope == alias_target.scope
                                    && source.project_id == alias_target.project_id
                                    && (harnesses::filesystem::paths_equivalent(
                                        Path::new(&source.logical_path),
                                        &artifact,
                                    ) || harnesses::filesystem::paths_equivalent(
                                        Path::new(&source.real_path),
                                        &artifact,
                                    ))
                            })
                        },
                    )
                };
                if let Some(alias_target) = alias_target
                    && !holds_own_source(alias_target)
                    && let Some(link) =
                        self.in_sync_owner_link(&snapshot, &resource, &bundle, alias_target)
                {
                    plan.plan = harnesses::linked_delivery::plan_linked_delivery(
                        &resource,
                        &bundle,
                        alias_target,
                        &self.harness_environment,
                        None,
                        link,
                    )?;
                }
            }
        }
        plan.sync_blocked_by_guard =
            self.sync_guard
                .is_blocked(&resource.id, &plan.target.id, self.edit_flow.now());
        if plan.replaces_unverified_files() || plan.instruction_file_taken(resource.kind).is_some()
        {
            plan.held_by_other_resource =
                self.has_other_holder(&resource.id, &plan.target.id, &plan.plan.changes);
        }
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        Ok(OperationResult::Completed(plan))
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_linked_install_plan(
        &mut self,
        _library: &LibraryId,
        request: &LinkedInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<domain::installation::LinkedInstallGroupPlan>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let engine::target_application::DeliveryBundle {
            resource,
            bundle,
            without_permissions,
        } = self
            .with_index_store(|store| {
                store.delivery_resource_with_files(&crate::RULES, request.resource_id.as_str())
            })?
            .ok_or_else(|| {
                LibraryError::Conflict("resource changed before linked planning".into())
            })?;
        self.refuse_withheld_install(&resource, operation)?;
        if !matches!(
            resource.kind,
            domain::resource::ResourceKind::Instruction | domain::resource::ResourceKind::Skill
        ) || (resource.kind == domain::resource::ResourceKind::Instruction
            && resource
                .instruction
                .as_ref()
                .is_some_and(|value| value.harness.is_some()))
        {
            return Err(
                LibraryError::Conflict("resource changed before linked planning".into()).into(),
            );
        }
        let head_revision_id =
            self.check_resource_precondition(&resource, &request.precondition)?;
        let mut snapshot =
            self.with_projection_index_store(LibraryStore::authoritative_metadata_snapshot)?;
        self.apply_inventory(&mut snapshot);
        let owner = snapshot
            .targets
            .iter()
            .find(|target| target.id == request.owner_target_id)
            .ok_or_else(|| LibraryError::Invalid("linked owner target is unavailable".into()))?;
        let alias = snapshot
            .targets
            .iter()
            .find(|target| target.id == request.alias_target_id)
            .ok_or_else(|| LibraryError::Invalid("linked alias target is unavailable".into()))?;
        // Project links would be committed into shared repositories, so project scope keeps
        // regular per-harness delivery.
        if owner.scope != domain::resource::Scope::User {
            return Err(LibraryError::Invalid(
                "linked delivery is only available for user-scope targets".into(),
            )
            .into());
        }
        if !harnesses::spec::linked_delivery_eligible_at(
            owner.harness,
            alias.harness,
            resource.kind,
            alias.scope,
        ) || !owner.available
            || !alias.available
            || owner.scope != alias.scope
            || owner.project_id != alias.project_id
            || !self
                .harness_configuration
                .is_active(owner.harness, &self.harness_environment)
            || !self
                .harness_configuration
                .is_active(alias.harness, &self.harness_environment)
            || snapshot
                .installation_receipts
                .iter()
                .any(|receipt| receipt.resource_id == resource.id)
        {
            return Err(
                LibraryError::Conflict("linked targets changed before planning".into()).into(),
            );
        }
        let mut owner_plan = if resource.kind == domain::resource::ResourceKind::Skill {
            self.harness_target_gateway.plan_shared_skill(
                &resource,
                &bundle,
                owner,
                &[owner.harness, alias.harness],
            )?
        } else {
            self.harness_target_gateway
                .render(&resource, &bundle, owner, None)?
        };
        if without_permissions {
            domain::trust::mark_without_permissions(
                &mut owner_plan.compatibility,
                &mut owner_plan.compatibility_note,
            );
        }
        let alias_plan = harnesses::linked_delivery::plan_pending_link(
            &resource,
            &bundle,
            alias,
            owner,
            &owner_plan,
        )?;
        Ok(OperationResult::Completed(
            domain::installation::LinkedInstallGroupPlan {
                id: uuid::Uuid::new_v4().to_string(),
                resource_id: resource.id.clone(),
                expected_bundle_digest: resource.bundle_digest.clone(),
                expected_head_revision_id: head_revision_id,
                owner_target: owner.clone(),
                owner_plan,
                aliases: vec![domain::installation::LinkedInstallGroupAlias {
                    target: alias.clone(),
                    plan: alias_plan,
                }],
            },
        ))
    }

    #[allow(clippy::too_many_lines)]
    fn prepare_resource_deletion(
        &mut self,
        _library: &LibraryId,
        request: &ResourceDeletionInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDeletionPlan>, Self::Error> {
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let (resource, projects, targets, installations) =
            self.load_resource_deletion_metadata(&request.resource_id)?;
        // A precondition read before the Resource changed (a Usage row, an open sheet) is stale:
        // the caller rereads the Resource and asks again, so it must not read as a storage error.
        let head_revision_id = self
            .check_resource_precondition(&resource, &request.precondition)
            .map_err(|error| match error {
                SqliteLibraryBackendError::Index(LibraryError::Conflict(reason)) => {
                    SqliteLibraryBackendError::Target(
                        engine::target_application::TargetApplicationError::Stale { reason },
                    )
                }
                other => other,
            })?;

        let mut plan = self.resource_deletion_plan(
            &resource,
            head_revision_id,
            &projects,
            &targets,
            &installations,
        );
        plan.plugin_loads = self
            .plugin_loads(&[&resource], &projects)
            .pop()
            .unwrap_or_default();
        Ok(OperationResult::Completed(plan))
    }

    fn probe_harness_runtime(
        &mut self,
        library: &LibraryId,
        harness: HarnessId,
        operation: &OperationContext,
    ) -> Result<OperationResult<engine::read_models::LibraryStatusReadModel>, Self::Error> {
        let _span = tracing::info_span!(
            "library.probe_harness_runtime",
            library_id = %library,
            harness = ?harness,
            generation = operation.generation().get(),
        )
        .entered();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        if !self
            .harness_configuration
            .is_active(harness, &self.harness_environment)
        {
            return Err(SqliteLibraryBackendError::Library(LibraryError::Invalid(
                "runtime metadata is available only for an enabled, detected Harness".to_owned(),
            )));
        }
        let observed = observe_runtime_catalog(
            harness,
            &self.harness_environment,
            RuntimeProbeLimits::default(),
        );
        if let Some((_, evidence)) = self
            .runtime_evidence
            .iter_mut()
            .find(|(known_harness, _)| *known_harness == harness)
        {
            *evidence = observed;
        } else {
            self.runtime_evidence.push((harness, observed));
        }
        self.ensure_catalog_runtime_evidence();
        if operation.is_cancelled() {
            return Ok(OperationResult::Cancelled);
        }
        let indexed_model = self.indexed_read_model()?;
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

    fn mutate(
        &mut self,
        library: &LibraryId,
        mutation: &LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, Self::Error> {
        #[cfg(feature = "test-hooks")]
        super::test_hooks::panic_if_armed();
        // Replace and SyncCopies are applied as the `Install`s they plan (`taken_instruction`).
        match mutation {
            LibraryMutation::ReplaceInstructionFile {
                resource_id,
                target_id,
            } => return self.replace_instruction_file(library, resource_id, target_id, operation),
            LibraryMutation::SyncCopies {
                resource_id,
                target_ids,
            } => return self.sync_copies(library, resource_id, target_ids, operation),
            // Each Resource is its own durable operation; the run has no ledger row of its own.
            LibraryMutation::DeleteResources { plans } => {
                let written = self
                    .harness_folders_written_by(mutation)
                    .unwrap_or_default();
                return self.delete_resources(library, plans, written, operation);
            }
            _ => {}
        }
        self.execute_mutation(library, mutation, operation)
    }
}

/// Whether some registered Harness may alias `owner`'s delivered `kind` through a symlink.
impl SqliteLibraryBackend {
    pub(super) fn usage_evidence_set(
        &self,
        request: &UsageOverviewRequest,
    ) -> Result<UsageEvidenceSet, SqliteLibraryBackendError> {
        // A Skill an enabled plugin loads at user scope reaches that harness though Kitling keeps
        // no copy: decided from the inventory as last observed, as the Library list does.
        let plugins = self.plugins.peek();
        let (stored, observer_statuses) = self.with_index_store(|store| {
            let mut stored = store.usage_evidence(request.window, request.now_ms)?;
            // Every Resource's metadata in one query; files are read only for an Instruction's
            // entrypoint.
            let metadata = store
                .authoritative_resource_metadata()?
                .into_iter()
                .map(|resource| (resource.id.clone(), resource))
                .collect::<HashMap<_, _>>();
            // An Instruction's length is read from its entrypoint file; one that can't be read
            // stays unknown, which only leaves its line count off the page.
            for resource in stored
                .resources
                .iter_mut()
                .filter(|resource| resource.kind == domain::resource::ResourceKind::Instruction)
            {
                let Some(instruction) = metadata.get(&resource.resource_id) else {
                    continue;
                };
                resource.instruction_lines = match store.entrypoint_content(instruction) {
                    Ok(content) => Some(u64::try_from(content.lines().count()).unwrap_or(u64::MAX)),
                    Err(error) => {
                        tracing::warn!(
                            resource_id = %resource.resource_id,
                            %error,
                            "an Instruction's length could not be read"
                        );
                        None
                    }
                };
            }
            if !plugins.members().is_empty() {
                for resource in stored
                    .resources
                    .iter_mut()
                    .filter(|resource| plugins.provides(resource.kind))
                {
                    let Some(metadata) = metadata.get(&resource.resource_id) else {
                        continue;
                    };
                    let upstream = upstream_plugin(store, metadata, &plugins)?;
                    for harness in engine::plugin_provision::user_plugin_harnesses(
                        &plugins,
                        metadata.kind,
                        &metadata.bundle_digest,
                        upstream.as_ref(),
                    ) {
                        // No file dates a plugin's copy: only a session that offered it does.
                        let delivery = ResourceDelivery {
                            harness,
                            scope: domain::resource::Scope::User,
                            since_ms: store.usage_first_seen_ms(
                                &resource.resource_id,
                                harness,
                                domain::resource::Scope::User,
                            )?,
                        };
                        if !resource.deliveries.iter().any(|known| {
                            known.harness == delivery.harness && known.scope == delivery.scope
                        }) {
                            resource.deliveries.push(delivery);
                        }
                    }
                }
            }
            Ok((stored, store.activity_observer_statuses()?))
        })?;
        let usage_catalog = NativeUsageEvidenceGateway::for_harnesses(
            self.harness_environment.clone(),
            self.harness_configuration
                .active_harnesses(&self.harness_environment),
        )
        .source_catalog();
        let harnesses = usage_catalog
            .harnesses
            .iter()
            .map(|entry| {
                let sessions = stored
                    .sessions
                    .iter()
                    .find(|count| count.harness == entry.harness)
                    .map_or(0, |count| count.sessions);
                harness_usage_evidence(
                    entry,
                    sessions,
                    stored
                        .first_sessions
                        .iter()
                        .find(|(harness, _)| *harness == entry.harness)
                        .map(|(_, started_at_ms)| *started_at_ms),
                    activity_coverage_status(
                        &usage_catalog,
                        &observer_statuses,
                        Some(entry.harness),
                        sessions > 0,
                    ),
                )
            })
            .collect();
        Ok(UsageEvidenceSet {
            harnesses,
            resources: stored.resources,
            baselines: stored.baselines,
        })
    }

    /// Prunes history past its retention and reclaims space, at most once a day
    /// (`storage::library_store::retention`). The periodic activity scan is the Library's idle
    /// point: this runs only when no writer holds the Library and no operation is live, and it
    /// never fails the scan.
    fn maintain_storage_if_idle(&self, now_ms: i64) {
        // Never queue behind a writer: a later scan retries.
        let mut session = match LibraryWriteSession::try_acquire(&self.data_root) {
            Ok(session) => session,
            Err(AuthoringError::Locked { .. }) => return,
            Err(error) => {
                tracing::warn!(error = %error, "storage maintenance could not take the Library");
                return;
            }
        };
        match session.maintain_storage(now_ms) {
            Ok(StorageMaintenance::Ran(report)) => tracing::info!(
                pruned_rows = report.pruned_rows,
                revision_folders_removed = report.revision_folders_removed,
                reclaimed = report.reclaimed,
                integrity_problems = report.integrity_problems,
                "storage maintenance ran"
            ),
            Ok(StorageMaintenance::NotDue | StorageMaintenance::OperationsLive) => {}
            Err(error) => tracing::warn!(error = %error, "storage maintenance failed"),
        }
    }

    fn record_context_snapshots(&self, now_ms: i64) -> Result<(), SqliteLibraryBackendError> {
        let request = UsageOverviewRequest::new(ActivityWindow::Lifetime, now_ms);
        let evidence = self.usage_evidence_set(&request)?;
        let snapshots = context_snapshots(&evidence, utc_day_start_ms(now_ms));
        self.with_index_store(|store| store.record_context_snapshots(&snapshots))
    }
}

fn harness_usage_evidence(
    entry: &engine::usage::HarnessUsageCatalog,
    sessions: u64,
    first_session_at_ms: Option<i64>,
    coverage: engine::insights::activity::ActivityCoverageStatus,
) -> HarnessEvidence {
    let supported = entry.support == UsageSupport::Supported;
    let usage_sources = &harnesses::spec::spec(entry.harness).usage;
    HarnessEvidence {
        harness: entry.harness,
        support: entry.support,
        coverage,
        sessions,
        first_session_at_ms,
        listing_budget_chars: supported
            .then(|| {
                usage_sources
                    .iter()
                    .filter_map(|source| source.listing_budget_chars)
                    .min()
            })
            .flatten(),
        records_offered_skills: supported
            && usage_sources
                .iter()
                .any(|source| source.parser.records_offered_skills()),
        times_loads: usage_sources
            .iter()
            .all(|source| source.parser.times_loads()),
    }
}

fn can_own_linked_delivery(owner: HarnessId, kind: domain::resource::ResourceKind) -> bool {
    harnesses::inventory::supported_harnesses()
        .into_iter()
        .any(|alias| harnesses::spec::linked_delivery_eligible(owner, alias, kind))
}

fn can_alias_linked_delivery(alias: HarnessId) -> bool {
    harnesses::inventory::supported_harnesses()
        .into_iter()
        .any(|owner| {
            [
                domain::resource::ResourceKind::Skill,
                domain::resource::ResourceKind::Instruction,
            ]
            .into_iter()
            .any(|kind| harnesses::spec::linked_delivery_eligible(owner, alias, kind))
        })
}

struct ProjectDeliveryState {
    head_revision_id: Option<domain::identifiers::RevisionId>,
    off: bool,
    excluded_target_ids: Vec<String>,
    installation_receipts: Vec<domain::installation::InstallationReceipt>,
}

/// Points `detail` at `resource`: the Resource detail eligibility reads for one Project's trust
/// review. Every Resource shares the Project's Targets (taken from `targets` once) and the
/// Library's Projects, so only the Resource's own fields change. `None` without a head.
fn project_trust_resource_detail<'d>(
    detail: &'d mut Option<ResourceDetail>,
    resource: &domain::resource::Resource,
    state: &ProjectDeliveryState,
    projects: &[domain::library::Project],
    targets: &mut Vec<domain::installation::HarnessTarget>,
) -> Option<&'d ResourceDetail> {
    let head_revision_id = state.head_revision_id.clone()?;
    if let Some(detail) = detail.as_mut() {
        detail.resource = resource.clone();
        detail.head_revision_id = head_revision_id;
        detail
            .installation_receipts
            .clone_from(&state.installation_receipts);
        detail
            .excluded_target_ids
            .clone_from(&state.excluded_target_ids);
        detail.off = state.off;
    } else {
        *detail = Some(ResourceDetail {
            resource: resource.clone(),
            head_revision_id,
            head_origin: None,
            projects: projects.to_vec(),
            targets: std::mem::take(targets),
            installation_receipts: state.installation_receipts.clone(),
            withheld_by_project: false,
            excluded_target_ids: state.excluded_target_ids.clone(),
            off: state.off,
            awaiting_approval: 0,
            declined_permissions: Vec::new(),
            permissions_unreadable: false,
            plugin_provided: Vec::new(),
            plugin_deferred: Vec::new(),
            plugin_may_load: Vec::new(),
            own_copy_targets: Vec::new(),
            removable_copies: Vec::new(),
            taken_instruction_files: Vec::new(),
            instruction_overrides: Vec::new(),
            taken_copies: Vec::new(),
            recent_saved_copies: Vec::new(),
        });
    }
    detail.as_ref()
}

fn populate_project_trust_delivery(
    summary: &mut ProjectTrustSummary,
    project_id: &str,
    reviews: &[engine::project_trust::ProjectResourceReview],
    delivery_states: &[ProjectDeliveryState],
    projects: &[domain::library::Project],
    targets: &[domain::installation::HarnessTarget],
    active_harnesses: &[HarnessId],
) {
    use domain::resource::{ResourceKind, Scope, SourceStatus};
    let mut target_harnesses = Vec::new();
    let mut target_folders = std::collections::BTreeSet::new();
    let mut covered_by_source = false;
    let mut project_targets = targets
        .iter()
        .filter(|target| {
            target.scope == Scope::Project && target.project_id.as_deref() == Some(project_id)
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut shared_detail = None::<ResourceDetail>;
    for (review, state) in reviews.iter().zip(delivery_states) {
        let Some(detail) = project_trust_resource_detail(
            &mut shared_detail,
            &review.resource,
            state,
            projects,
            &mut project_targets,
        ) else {
            continue;
        };
        let live_source_harnesses = review
            .resource
            .sources
            .iter()
            .filter(|source| {
                source.scope == Scope::Project
                    && source.project_id.as_deref() == Some(project_id)
                    && source.status != SourceStatus::Missing
            })
            .map(|source| source.harness)
            .collect::<Vec<_>>();
        let already_reads_source = |harness: HarnessId| {
            live_source_harnesses.contains(&harness)
                || (review.resource.kind == ResourceKind::Skill
                    && live_source_harnesses.iter().any(|&source_harness| {
                        harnesses::inventory::skill_folder_readers(source_harness, Scope::Project)
                            .contains(&harness)
                    }))
        };
        if review.resource.kind == ResourceKind::Skill {
            let active_covering = active_harnesses
                .iter()
                .filter(|&&harness| already_reads_source(harness))
                .count();
            covered_by_source |= active_covering > 1
                || active_harnesses.iter().any(|&harness| {
                    !live_source_harnesses.contains(&harness) && already_reads_source(harness)
                });
        }
        for target in &detail.targets {
            if !active_harnesses.contains(&target.harness)
                || live_source_harnesses.contains(&target.harness)
                || !engine::target_application::automatic_target_is_eligible(detail, target)
                || engine::target_application::served_through_a_reader(
                    detail,
                    target,
                    active_harnesses,
                    harnesses::inventory::skill_folder_readers,
                )
            {
                continue;
            }
            if !target_harnesses.contains(&target.harness) {
                target_harnesses.push(target.harness);
            }
            if let Some(folder) =
                harnesses::inventory::project_artifact_folder(target.harness, review.resource.kind)
            {
                target_folders.insert(folder);
            }
            if review.resource.kind == ResourceKind::Skill {
                for reader in
                    harnesses::inventory::skill_folder_readers(target.harness, Scope::Project)
                {
                    if active_harnesses.contains(&reader)
                        && !already_reads_source(reader)
                        && !target_harnesses.contains(&reader)
                    {
                        target_harnesses.push(reader);
                    }
                }
            }
        }
    }
    summary.target_harnesses = target_harnesses;
    summary.target_folders = target_folders.into_iter().collect();
    summary.covered_by_source = covered_by_source;
}
