//! Installing resources into harness targets, including linked groups and shared delivery.

#[cfg(test)]
use super::FailurePoint;
use super::{SqliteLibraryBackend, SqliteLibraryBackendError};
use domain::installation::{HarnessTarget, InstallationStatus};
use engine::ports::HarnessTargetGateway as _;
use engine::{
    canonical_bundle::CanonicalBundle, mutations::MutationOutcome, operation::OperationContext,
};
use harnesses::{
    adapter::observe_runtime_catalog, inventory::supported_harnesses, runtime::RuntimeProbeLimits,
};
use storage::authoring::Clock as _;
use storage::{
    LibraryError,
    authoring::{InstallationPrecondition, LibraryWriteSession, SystemDependencies},
    library_store::{LibraryStore, OperationLedgerState},
};

/// `persisted` with the install folders of `observed`, when `observed` is the same Target at the
/// same root; otherwise `persisted` unchanged.
pub(super) fn with_current_install_roots(
    mut persisted: domain::installation::HarnessTarget,
    observed: Option<&domain::installation::HarnessTarget>,
) -> domain::installation::HarnessTarget {
    if let Some(observed) = observed.filter(|observed| {
        observed.id == persisted.id
            && observed.root_path == persisted.root_path
            && observed.scope == persisted.scope
            && observed.harness == persisted.harness
    }) {
        persisted.install_roots = observed.install_roots.clone();
    }
    persisted
}

pub(super) struct InstallMetadata {
    pub(super) resource: domain::resource::Resource,
    pub(super) persisted_target: Option<domain::installation::HarnessTarget>,
    pub(super) existing_receipt: Option<domain::installation::InstallationReceipt>,
    pub(super) projects: Vec<domain::library::Project>,
    pub(super) files: CanonicalBundle,
}

impl SqliteLibraryBackend {
    /// The Target an install works against: the one recorded with the Library's receipts, with
    /// the install folders the Harness environment gives it now, or the observed one when none
    /// is recorded.
    ///
    /// A recorded Target keeps its identity and root, but its install folders follow the
    /// environment, so a renamed Kitling plugin is delivered
    /// to its new folder rather than refused as a changed Target.
    pub(super) fn resolve_current_install_target(
        &self,
        target_id: &str,
        resource: &domain::resource::Resource,
        persisted_target: Option<domain::installation::HarnessTarget>,
        projects: Vec<domain::library::Project>,
        existing_receipt: Option<&domain::installation::InstallationReceipt>,
    ) -> Option<domain::installation::HarnessTarget> {
        let mut snapshot = domain::library::LibrarySnapshot {
            schema_version: domain::library::PortablePackageVersion,
            resources: vec![resource.clone()],
            projects,
            targets: Vec::new(),
            installation_receipts: existing_receipt.iter().copied().cloned().collect(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: None,
        };
        self.apply_inventory(&mut snapshot);
        let observed = snapshot
            .targets
            .into_iter()
            .find(|target| target.id == target_id);
        match (persisted_target, observed) {
            (Some(persisted), observed) => {
                Some(with_current_install_roots(persisted, observed.as_ref()))
            }
            (None, observed) => observed,
        }
    }

    pub(super) fn ensure_catalog_runtime_evidence(&mut self) {
        for harness in supported_harnesses() {
            if !self
                .harness_configuration
                .is_active(harness, &self.harness_environment)
            {
                continue;
            }
            if self
                .runtime_evidence
                .iter()
                .any(|(known_harness, _)| *known_harness == harness)
            {
                continue;
            }
            let evidence = observe_runtime_catalog(
                harness,
                &self.harness_environment,
                RuntimeProbeLimits::default(),
            );
            self.runtime_evidence.push((harness, evidence));
        }
    }

    pub(super) fn load_install_metadata(
        &self,
        plan: &domain::installation::InstallPlan,
    ) -> Result<InstallMetadata, SqliteLibraryBackendError> {
        self.with_projection_index_store(|store| {
            Self::read_install_metadata(store, plan, "install resource is missing")
        })
    }

    fn load_install_metadata_locked(
        &self,
        plan: &domain::installation::InstallPlan,
    ) -> Result<InstallMetadata, SqliteLibraryBackendError> {
        self.with_authoritative_index_store_locked(|store| {
            Self::read_install_metadata(store, plan, "resource changed after preview")
        })
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn prepare_folder_alias_plan(
        &self,
        request: &engine::applications::TargetInstallPlanInput,
    ) -> Result<Option<engine::target_application::TargetInstallPlan>, SqliteLibraryBackendError>
    {
        // Whether the plan applies is decided from metadata; only then are the bytes read.
        let Some(metadata) =
            self.with_index_store(|store| store.resource_metadata(request.resource_id.as_str()))?
        else {
            return Ok(None);
        };
        let snapshot = self.plan_snapshot(&metadata.id, request.targets.as_deref())?;
        let active = |target: &HarnessTarget| {
            target.available
                && self
                    .harness_configuration
                    .is_active(target.harness, &self.harness_environment)
        };
        let Some(target) = snapshot
            .targets
            .iter()
            .find(|target| target.id == request.target_id.as_str() && active(target))
        else {
            return Ok(None);
        };
        // A folder whose links cannot be followed is refused by the regular planner.
        let Ok(Some(owner_harness)) =
            harnesses::linked_delivery::project_folder_owner(target, metadata.kind)
        else {
            return Ok(None);
        };
        if snapshot
            .installation_receipts
            .iter()
            .any(|receipt| receipt.resource_id == metadata.id && receipt.target_id == target.id)
        {
            return Ok(None);
        }
        let root = target.install_root(metadata.kind);
        if root.to_string_lossy() != request.expected_target_root {
            return Err(SqliteLibraryBackendError::Library(LibraryError::Conflict(
                "target root changed before planning".to_owned(),
            )));
        }
        let Some(engine::target_application::DeliveryBundle {
            resource,
            bundle,
            without_permissions,
        }) = self.with_index_store(|store| {
            store.delivery_resource_with_files(&crate::RULES, request.resource_id.as_str())
        })?
        else {
            return Ok(None);
        };
        let head_revision_id =
            self.check_resource_precondition(&resource, &request.precondition)?;
        let owner = snapshot
            .targets
            .iter()
            .find(|candidate| {
                candidate.harness == owner_harness
                    && candidate.scope == target.scope
                    && candidate.project_id == target.project_id
                    && active(candidate)
            })
            .and_then(|owner_target| {
                snapshot
                    .installation_receipts
                    .iter()
                    .find(|receipt| {
                        receipt.resource_id == resource.id
                            && receipt.target_id == owner_target.id
                            && receipt.linked_alias.is_none()
                    })
                    .map(|receipt| (owner_target, receipt))
            });
        let Some((owner_target, owner_receipt)) = owner else {
            return Err(harnesses::error::HarnessError::SharedFolderOwnerMissing {
                reader: harnesses::spec::display_name(target.harness).to_owned(),
                owner: harnesses::spec::display_name(owner_harness).to_owned(),
            }
            .into());
        };
        let link = harnesses::linked_delivery::link_from_owner(
            &resource,
            &bundle,
            target,
            owner_target,
            owner_receipt,
        )?;
        let mut plan = harnesses::linked_delivery::plan_linked_delivery(
            &resource,
            &bundle,
            target,
            &self.harness_environment,
            None,
            link,
        )?;
        if without_permissions {
            domain::trust::mark_without_permissions(
                &mut plan.compatibility,
                &mut plan.compatibility_note,
            );
        }
        let mut identity = engine::target_application::TargetIdentity::from(target);
        identity.root_path = root.to_string_lossy().into_owned();
        Ok(Some(engine::target_application::TargetInstallPlan {
            resource_id: request.resource_id.clone(),
            resource_bundle_digest: resource.bundle_digest.clone(),
            head_revision_id,
            target: identity,
            plan,
            held_by_other_resource: false,
            sync_blocked_by_guard: false,
        }))
    }

    pub(super) fn in_sync_owner_link(
        &self,
        snapshot: &domain::library::LibrarySnapshot,
        resource: &domain::resource::Resource,
        bundle: &CanonicalBundle,
        alias_target: &HarnessTarget,
    ) -> Option<domain::installation::LinkedAlias> {
        let owner_target = snapshot.targets.iter().find(|target| {
            harnesses::spec::linked_delivery_eligible_at(
                target.harness,
                alias_target.harness,
                resource.kind,
                alias_target.scope,
            ) && target.scope == alias_target.scope
                && target.project_id == alias_target.project_id
                && target.available
        })?;
        if !self
            .harness_configuration
            .is_active(owner_target.harness, &self.harness_environment)
        {
            return None;
        }
        let owner_receipt = snapshot.installation_receipts.iter().find(|receipt| {
            receipt.resource_id == resource.id && receipt.target_id == owner_target.id
        })?;
        harnesses::workflow::inspect_installation(owner_target, owner_receipt)
            .is_ok_and(|state| state == harnesses::workflow::TargetObservation::InSync)
            .then(|| {
                harnesses::linked_delivery::link_from_owner(
                    resource,
                    bundle,
                    alias_target,
                    owner_target,
                    owner_receipt,
                )
                .ok()
            })
            .flatten()
    }

    pub(super) fn validate_linked_owner(
        &self,
        resource: &domain::resource::Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &domain::installation::InstallPlan,
    ) -> Result<(), SqliteLibraryBackendError> {
        let Some(link) = &plan.linked_alias else {
            return Ok(());
        };
        let snapshot = self.plan_snapshot(&resource.id, None)?;
        let owner_target = snapshot.targets.iter().find(|candidate| {
            candidate.id == link.owner_target_id
                && candidate.available
                && candidate.scope == target.scope
                && candidate.project_id == target.project_id
                && self
                    .harness_configuration
                    .is_active(candidate.harness, &self.harness_environment)
        });
        let owner_receipt = snapshot.installation_receipts.iter().find(|candidate| {
            candidate.id == link.owner_receipt_id
                && candidate.resource_id == resource.id
                && candidate.target_id == link.owner_target_id
                && candidate.linked_alias.is_none()
        });
        let valid = owner_target
            .zip(owner_receipt)
            .is_some_and(|(owner_target, owner_receipt)| {
                harnesses::linked_delivery::link_from_owner(
                    resource,
                    bundle,
                    target,
                    owner_target,
                    owner_receipt,
                )
                .is_ok_and(|expected| expected == *link)
            });
        if !valid {
            return Err(SqliteLibraryBackendError::Library(LibraryError::Conflict(
                "linked Instruction owner changed after planning".to_owned(),
            )));
        }
        Ok(())
    }

    fn read_install_metadata(
        store: &LibraryStore,
        plan: &domain::installation::InstallPlan,
        missing_resource_message: &'static str,
    ) -> Result<InstallMetadata, LibraryError> {
        let engine::target_application::DeliveryBundle {
            resource,
            bundle: files,
            ..
        } = store
            .delivery_resource_with_files(&crate::RULES, &plan.resource_id)?
            .ok_or_else(|| LibraryError::Invalid(missing_resource_message.into()))?;
        let persisted_target = store.target(&plan.target_id)?;
        let existing_receipt = store
            .installations_for_resource(&plan.resource_id)?
            .into_iter()
            .find(|installation| installation.target_id == plan.target_id);
        let projects = store.projects()?;
        Ok(InstallMetadata {
            resource,
            persisted_target,
            existing_receipt,
            projects,
            files,
        })
    }

    pub(super) fn record_shared_delivery(
        &self,
        session: &mut LibraryWriteSession,
        resource: &domain::resource::Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &domain::installation::InstallPlan,
    ) -> Result<(), SqliteLibraryBackendError> {
        let Some(shared) = &plan.shared_source else {
            return Ok(());
        };
        let files = self
            .harness_target_gateway
            .shared_delivery_files(resource, bundle, target, plan)?
            .into_iter()
            .map(|file| storage::authoring::AdoptedResourceFile {
                relative_path: file.target_relative_path,
                content: file.content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect::<Vec<_>>();
        let source_ids = shared
            .sources
            .iter()
            .map(|source| source.source_id.clone())
            .collect::<Vec<_>>();
        session.record_source_delivery(
            &resource.id,
            &resource.bundle_digest,
            &source_ids,
            &files,
        )?;
        Ok(())
    }

    /// Plans `reviewed`'s Resource and Target again and refuses the reviewed plan unless it is
    /// exactly the plan Kitling makes now, so every field a caller could change (its harness, the
    /// harnesses sharing its folder, the kind of each change) is Kitling's own. A plan that would
    /// replace files Kitling did not write is refused too: the user decides those in the app.
    pub(super) fn check_reviewed_install(
        &mut self,
        library: &engine::ids::LibraryId,
        reviewed: &domain::installation::InstallPlan,
        operation: &OperationContext,
    ) -> Result<engine::applications::OperationResult<()>, SqliteLibraryBackendError> {
        use engine::applications::{LibraryBackend as _, OperationResult, TargetInstallPlanInput};
        let changed = || {
            SqliteLibraryBackendError::conflict(
                "the plan differs from what Kitling would deliver now; plan the install again",
            )
        };
        let resource = self
            .with_index_store(|store| store.resource(reviewed.resource_id.as_str()))?
            .ok_or_else(changed)?;
        let head = self
            .with_index_store(|store| store.resource_head_id(reviewed.resource_id.as_str()))?
            .ok_or_else(changed)?;
        let head = domain::identifiers::RevisionId::try_new(head)
            .map_err(|error| SqliteLibraryBackendError::invalid(error.to_string()))?;
        let snapshot = self.plan_snapshot(reviewed.resource_id.as_str(), None)?;
        let target = snapshot
            .targets
            .iter()
            .find(|target| target.id == reviewed.target_id)
            .ok_or_else(changed)?;
        let input = TargetInstallPlanInput {
            resource_id: resource.id.clone(),
            target_id: target.id.to_string(),
            expected_target_root: target
                .install_root(resource.kind)
                .to_string_lossy()
                .into_owned(),
            precondition: domain::lineage::Precondition::HeadAndBundle {
                head,
                bundle_digest: resource.bundle_digest.clone(),
            },
            targets: None,
        };
        let fresh = match self.prepare_install_plan(library, &input, operation)? {
            OperationResult::Completed(fresh) => fresh,
            OperationResult::Cancelled => return Ok(OperationResult::Cancelled),
        };
        let same = domain::installation::InstallPlan {
            // A plan's id is new each time it is made; everything else must match.
            id: reviewed.id.clone(),
            ..fresh.plan.clone()
        } == *reviewed;
        if !same {
            return Err(changed());
        }
        if fresh.replaces_unverified_files() || fresh.instruction_file_taken(&resource).is_some() {
            return Err(SqliteLibraryBackendError::conflict(format!(
                "{} holds files not written by Kitling, so they are not replaced; open the \
                 Resource in Kitling to replace or keep them",
                fresh.plan.target_label
            )));
        }
        Ok(OperationResult::Completed(()))
    }

    pub(super) fn install(
        &self,
        plan: &domain::installation::InstallPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let mut session = LibraryWriteSession::acquire(&self.data_root)?;
        let InstallMetadata {
            resource,
            persisted_target,
            existing_receipt: existing,
            projects,
            files,
        } = self.load_install_metadata_locked(plan)?;
        self.refuse_withheld_install(&resource, operation)?;
        let target = self
            .resolve_current_install_target(
                &plan.target_id,
                &resource,
                persisted_target,
                projects,
                existing.as_ref(),
            )
            .ok_or_else(|| LibraryError::Conflict("target changed after preview".to_owned()))?;
        let bundle = files;
        self.validate_linked_owner(&resource, &bundle, &target, plan)?;
        let installed = self.harness_target_gateway.apply(
            &resource,
            &bundle,
            &target,
            plan,
            existing.as_ref(),
            &SystemDependencies.now(),
        )?;
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::TargetWritten,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::TargetWritten)?;
        if plan.shared_source.is_some() {
            self.record_shared_delivery(&mut session, &resource, &bundle, &target, plan)?;
            self.with_index_store(|store| {
                store
                    .update_operation(
                        operation.ledger_id(),
                        OperationLedgerState::ReceiptRecorded,
                        None,
                    )
                    .map(|_| ())
            })?;
            #[cfg(test)]
            self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
            return Ok(MutationOutcome::SharedSourceUpdated {
                resource_id: resource.id.clone(),
            });
        }
        if let Err(error) = self.with_index_store(|store| {
            store.record_installation_authoritative(
                installed.clone(),
                &target,
                &InstallationPrecondition {
                    expected_bundle_digest: resource.bundle_digest.to_string(),
                    expected_target_root: target.root_path.clone(),
                },
            )
        }) {
            let message = error.to_string();
            self.require_operation_recovery(operation, &message);
            return Err(error);
        }
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::ReceiptRecorded,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
        Ok(MutationOutcome::Installed {
            installation_id: installed.id.to_string(),
            resource_id: resource.id.clone(),
        })
    }

    #[allow(clippy::too_many_lines)]
    pub(super) fn install_linked_group(
        &self,
        plan: &domain::installation::LinkedInstallGroupPlan,
        operation: &OperationContext,
    ) -> Result<MutationOutcome, SqliteLibraryBackendError> {
        let _session = LibraryWriteSession::acquire(&self.data_root)?;
        let engine::target_application::DeliveryBundle {
            resource,
            bundle,
            without_permissions,
        } = self
            .with_authoritative_index_store_locked(|store| {
                store.delivery_resource_with_files(&crate::RULES, &plan.resource_id)
            })?
            .ok_or_else(|| {
                LibraryError::Conflict("linked resource changed after planning".into())
            })?;
        self.refuse_withheld_install(&resource, operation)?;
        if !matches!(
            resource.kind,
            domain::resource::ResourceKind::Instruction | domain::resource::ResourceKind::Skill
        ) || self
            .check_resource_precondition(
                &resource,
                &domain::lineage::Precondition::HeadAndBundle {
                    head: plan.expected_head_revision_id.clone(),
                    bundle_digest: plan.expected_bundle_digest.clone(),
                },
            )
            .is_err()
            || plan.owner_plan.resource_id != resource.id
            || plan.owner_plan.target_id != plan.owner_target.id
            || plan.aliases.len() != 1
            || !harnesses::spec::linked_delivery_eligible_at(
                plan.owner_target.harness,
                plan.aliases[0].target.harness,
                resource.kind,
                plan.aliases[0].target.scope,
            )
        {
            return Err(
                LibraryError::Conflict("linked group changed after planning".into()).into(),
            );
        }
        let snapshot = self.plan_snapshot(&resource.id, None)?;
        if snapshot
            .installation_receipts
            .iter()
            .any(|receipt| receipt.resource_id == resource.id)
            || !snapshot.targets.contains(&plan.owner_target)
            || !plan.owner_target.available
            || !self
                .harness_configuration
                .is_active(plan.owner_target.harness, &self.harness_environment)
        {
            return Err(
                LibraryError::Conflict("linked owner changed after planning".into()).into(),
            );
        }
        let alias = &plan.aliases[0];
        if !snapshot.targets.contains(&alias.target)
            || !alias.target.available
            || !self
                .harness_configuration
                .is_active(alias.target.harness, &self.harness_environment)
        {
            return Err(
                LibraryError::Conflict("linked alias changed after planning".into()).into(),
            );
        }
        let mut current_owner = if resource.kind == domain::resource::ResourceKind::Skill {
            self.harness_target_gateway.plan_shared_skill(
                &resource,
                &bundle,
                &plan.owner_target,
                &[plan.owner_target.harness, alias.target.harness],
            )?
        } else {
            self.harness_target_gateway
                .render(&resource, &bundle, &plan.owner_target, None)?
        };
        current_owner.id.clone_from(&plan.owner_plan.id);
        if without_permissions {
            domain::trust::mark_without_permissions(
                &mut current_owner.compatibility,
                &mut current_owner.compatibility_note,
            );
        }
        if current_owner != plan.owner_plan {
            return Err(
                LibraryError::Conflict("linked owner files changed after planning".into()).into(),
            );
        }
        let mut current_alias = harnesses::linked_delivery::plan_pending_link(
            &resource,
            &bundle,
            &alias.target,
            &plan.owner_target,
            &plan.owner_plan,
        )?;
        current_alias.id.clone_from(&alias.plan.id);
        if current_alias != alias.plan {
            return Err(
                LibraryError::Conflict("linked alias files changed after planning".into()).into(),
            );
        }
        let now = SystemDependencies.now();
        let mut owner_receipt = self.harness_target_gateway.apply(
            &resource,
            &bundle,
            &plan.owner_target,
            &plan.owner_plan,
            None,
            &now,
        )?;
        owner_receipt.id = domain::identifiers::InstallationId::try_new(plan.owner_plan.id.clone())
            .map_err(|error| LibraryError::Validation(Box::new(error)))?;
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::TargetWritten,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::TargetWritten)?;
        let expected_link = harnesses::linked_delivery::link_from_owner(
            &resource,
            &bundle,
            &alias.target,
            &plan.owner_target,
            &owner_receipt,
        )?;
        if alias.plan.linked_alias.as_ref() != Some(&expected_link) {
            return Err(
                LibraryError::Invalid("linked owner no longer matches alias plan".into()).into(),
            );
        }
        let alias_receipt = self.harness_target_gateway.apply(
            &resource,
            &bundle,
            &alias.target,
            &alias.plan,
            None,
            &now,
        )?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::AliasWritten)?;
        let installation_ids = [owner_receipt.id.clone(), alias_receipt.id.clone()];
        if let Err(error) = self.with_index_store(|store| {
            store.record_installations_authoritative(vec![
                (
                    owner_receipt,
                    plan.owner_target.clone(),
                    InstallationPrecondition {
                        expected_bundle_digest: resource.bundle_digest.to_string(),
                        expected_target_root: plan.owner_target.root_path.clone(),
                    },
                ),
                (
                    alias_receipt,
                    alias.target.clone(),
                    InstallationPrecondition {
                        expected_bundle_digest: resource.bundle_digest.to_string(),
                        expected_target_root: alias.target.root_path.clone(),
                    },
                ),
            ])
        }) {
            self.require_operation_recovery(operation, &error.to_string());
            return Err(error);
        }
        self.with_index_store(|store| {
            store
                .update_operation(
                    operation.ledger_id(),
                    OperationLedgerState::ReceiptRecorded,
                    None,
                )
                .map(|_| ())
        })?;
        #[cfg(test)]
        self.maybe_inject_failure(FailurePoint::ReceiptRecorded)?;
        Ok(MutationOutcome::LinkedGroupInstalled {
            installation_ids: installation_ids.iter().map(ToString::to_string).collect(),
            resource_id: resource.id.clone(),
        })
    }
}

impl SqliteLibraryBackend {
    /// Refuses to plan or apply an install of a Resource a Project withholds, unless the app
    /// asked (the user's own hand). Agents and the command line never deliver it.
    pub(super) fn refuse_withheld_install(
        &self,
        resource: &domain::resource::Resource,
        operation: &OperationContext,
    ) -> Result<(), SqliteLibraryBackendError> {
        if operation.actor() == &engine::operation::Actor::app() {
            return Ok(());
        }
        let withheld = !self
            .with_projection_index_store(|store| store.withholding_projects(resource))?
            .is_empty();
        if engine::project_trust::may_install(withheld, operation.actor()) {
            Ok(())
        } else {
            Err(LibraryError::Invalid(
                "this Resource comes from a Project that is not trusted; trust the Project in \
                 Kitling first"
                    .into(),
            )
            .into())
        }
    }

    /// Refuses an install that would add a copy at a Target an enabled harness plugin already
    /// provides, or whose plugins Kitling has not checked yet (sources plan, Phase 8), with a
    /// typed reason the command line and agents show. Updating a copy already there (Kitling's
    /// own, with a receipt at the Target whose copy is not missing, or an adopted native source
    /// at that Target's location) is not a second copy, so it is not refused. Reads only the
    /// plugin inventory as last observed, never a plugin record. `targets` are the Targets the
    /// caller already discovered this step, if any.
    pub(super) fn refuse_plugin_target(
        &self,
        resource_id: &domain::identifiers::ResourceId,
        target_id: &str,
        targets: Option<&[HarnessTarget]>,
    ) -> Result<(), SqliteLibraryBackendError> {
        let plugins = self.plugins.snapshot();
        let Some((resource, projects, receipts, upstream)) =
            self.with_projection_index_store(|store| {
                let Some(resource) = store.resource_metadata(resource_id.as_str())? else {
                    return Ok(None);
                };
                let projects = store.projects()?;
                let receipts = store.installations_for_resource(resource_id.as_str())?;
                let upstream = super::backend::upstream_plugin(store, &resource, &plugins)?;
                Ok(Some((resource, projects, receipts, upstream)))
            })?
        else {
            return Ok(());
        };
        // Only a harness that loads this kind from plugins can be provided it or wait for one.
        let plugin_harnesses = harnesses::plugins::plugin_harnesses_loading(resource.kind);
        if plugin_harnesses.is_empty() {
            return Ok(());
        }
        let mut snapshot = domain::library::LibrarySnapshot {
            schema_version: domain::library::PortablePackageVersion,
            resources: Vec::new(),
            projects,
            targets: Vec::new(),
            installation_receipts: Vec::new(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: None,
        };
        self.plan_inventory(&mut snapshot, targets);
        let decided = engine::plugin_provision::plugin_targets(
            &plugins,
            &plugin_harnesses,
            resource.kind,
            &resource.bundle_digest,
            upstream.as_ref(),
            &snapshot.targets,
            &snapshot.projects,
        );
        let Some(target) = snapshot
            .targets
            .iter()
            .find(|target| target.id.as_str() == target_id)
        else {
            return Ok(());
        };
        let provided = decided
            .provided
            .iter()
            .find(|provided| provided.target_id == target_id);
        let deferred = decided
            .deferred
            .iter()
            .any(|deferred| deferred == target_id);
        if (provided.is_none() && !deferred)
            || self.copy_already_at_target(&resource, target, &receipts)
        {
            return Ok(());
        }
        let harness = harnesses::spec::display_name(target.harness).to_owned();
        Err(SqliteLibraryBackendError::Target(provided.map_or(
            engine::target_application::TargetApplicationError::AwaitingPluginCheck {
                harness: harness.clone(),
            },
            |provided| engine::target_application::TargetApplicationError::ProvidedByPlugin {
                harness: harness.clone(),
                plugin: provided.plugin.clone(),
            },
        )))
    }

    /// Whether installing at `target` would update a copy already there rather than add a
    /// second one: Kitling's own, whose receipt is at the Target and whose copy is not missing,
    /// or an adopted native source of the person's own at the Target's own location. The
    /// team's files in a repository are never a copy Kitling updates.
    fn copy_already_at_target(
        &self,
        resource: &domain::resource::Resource,
        target: &HarnessTarget,
        receipts: &[domain::installation::InstallationReceipt],
    ) -> bool {
        let missing = |status: &InstallationStatus| {
            matches!(
                status,
                InstallationStatus::Missing | InstallationStatus::NotInstalled
            )
        };
        let copy_there = receipts
            .iter()
            .filter(|receipt| receipt.target_id == target.id)
            .any(|receipt| {
                !missing(&receipt.status)
                    && !self
                        .harness_target_gateway
                        .inspect(resource, target, Some(receipt))
                        .is_ok_and(|status| missing(&status))
            });
        copy_there
            || resource.sources.iter().any(|source| {
                source.status != domain::resource::SourceStatus::Missing
                    && source.accepts_write_of(resource.bundle_digest.as_str())
                    && source.harness == target.harness
                    && harnesses::inventory::source_matches_target(
                        &self.harness_environment,
                        source,
                        target,
                        resource.kind,
                    )
            })
    }
}
