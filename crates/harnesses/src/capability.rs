//! Focused native Harness capability Adapters.

use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    resource::{NativeSourceRef, Resource},
};
use engine::{
    canonical_bundle::CanonicalBundle,
    ports::HarnessTargetGateway,
    target_application::{
        TargetArtifactDraft, TargetArtifactDraftFile, TargetPresence, TargetRepresentation,
    },
};

use crate::{
    error::HarnessError,
    filesystem::paths_equivalent,
    inventory::HarnessEnvironment,
    workflow::{TargetObservation, inspect_installation},
};
use crate::{linked_delivery, shared_delivery};

/// Native target rendering and receipt-constrained delivery Adapter.
#[derive(Clone, Debug)]
pub struct NativeHarnessTargetGateway {
    environment: HarnessEnvironment,
}

impl NativeHarnessTargetGateway {
    /// Creates a target-delivery Adapter over the supplied Harness environment.
    #[must_use]
    pub const fn new(environment: HarnessEnvironment) -> Self {
        Self { environment }
    }

    /// Plans a new Skill bundle composed for the participating Harnesses.
    ///
    /// # Errors
    ///
    /// Returns an error if policies conflict or the destination is unsafe.
    pub fn plan_shared_skill(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        harnesses: &[HarnessId],
    ) -> Result<InstallPlan, HarnessError> {
        Self::ensure_supported(target)?;
        crate::workflow::plan_shared_skill_install(resource, bundle, target, harnesses)
    }

    /// Returns the committed shared physical files after revalidating the binding and plan.
    ///
    /// # Errors
    ///
    /// Returns an error if the source binding, target content, or transaction cannot be verified.
    pub fn shared_delivery_files(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
    ) -> Result<Vec<crate::catalog::TargetArtifactFile>, HarnessError> {
        shared_delivery::shared_delivery_files(&self.environment, resource, bundle, target, plan)
    }

    /// Inspects a plan, resolving shared physical delivery through the binding when present.
    ///
    /// # Errors
    ///
    /// Returns an error if the source binding, target content, or transaction cannot be verified.
    pub fn inspect_install_plan(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
    ) -> Result<TargetObservation, HarnessError> {
        if plan.linked_alias.is_some() {
            linked_delivery::inspect_linked_install_plan(
                resource,
                bundle,
                target,
                &self.environment,
                plan,
            )
        } else if plan.shared_source.is_some() {
            shared_delivery::inspect_shared_install_plan(
                &self.environment,
                resource,
                bundle,
                target,
                plan,
            )
        } else {
            crate::workflow::inspect_install_plan(resource, bundle, target, plan)
        }
    }

    /// Inspects a plan's transaction journal, resolving shared physical delivery when present.
    ///
    /// # Errors
    ///
    /// Returns an error if the source binding, target content, or transaction cannot be verified.
    pub fn inspect_install_recovery(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
    ) -> Result<crate::filesystem::JournalInspection, HarnessError> {
        if plan.linked_alias.is_some() {
            Ok(crate::filesystem::JournalInspection {
                observation: crate::filesystem::JournalObservation::None,
                phase: None,
                plan: crate::filesystem::JournalRecoveryPlan::None,
            })
        } else if plan.shared_source.is_some() {
            shared_delivery::inspect_shared_install_recovery(
                &self.environment,
                resource,
                bundle,
                target,
                plan,
            )
        } else {
            crate::workflow::inspect_install_recovery(resource, bundle, target, plan)
        }
    }

    /// Resolves a reviewed transaction, resolving shared physical delivery when present.
    ///
    /// # Errors
    ///
    /// Returns an error if the source binding, target content, or transaction cannot be verified.
    pub fn resolve_install_recovery(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
        recovery_plan: crate::filesystem::JournalRecoveryPlan,
    ) -> Result<(), HarnessError> {
        if plan.linked_alias.is_some() {
            if recovery_plan == crate::filesystem::JournalRecoveryPlan::None {
                Ok(())
            } else {
                Err(HarnessError::RenderedResourceChanged)
            }
        } else if plan.shared_source.is_some() {
            shared_delivery::resolve_shared_install_recovery(
                &self.environment,
                resource,
                bundle,
                target,
                plan,
                recovery_plan,
            )
        } else {
            crate::workflow::resolve_install_recovery(resource, bundle, target, plan, recovery_plan)
        }
    }

    /// Recovers one native transaction, including a physical shared source when discoverable.
    ///
    /// # Errors
    ///
    /// Returns an error if the source binding, target content, or transaction cannot be verified.
    pub fn recover_install_transactions(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
    ) -> Result<usize, HarnessError> {
        if let Some(recovered) = shared_delivery::recover_shared_install_transactions(
            &self.environment,
            resource,
            bundle,
            target,
        )? {
            return Ok(recovered);
        }
        crate::workflow::recover_install_transactions(resource, bundle, target)
    }

    pub(crate) fn ensure_supported(target: &HarnessTarget) -> Result<(), HarnessError> {
        if !crate::spec::registry::HarnessRegistry::current()
            .harnesses()
            .any(|harness| harness == target.harness)
        {
            return Err(HarnessError::TargetUnavailable(target.id.to_string()));
        }
        Ok(())
    }

    fn source_read_location<'a>(
        source: Option<&'a NativeSourceRef>,
        target: &HarnessTarget,
        kind: domain::resource::ResourceKind,
        environment: &HarnessEnvironment,
        artifact_root: &std::path::Path,
    ) -> Result<
        (
            std::path::PathBuf,
            std::path::PathBuf,
            Option<&'a std::path::Path>,
        ),
        HarnessError,
    > {
        let Some(source) = source else {
            return Ok((
                artifact_root
                    .parent()
                    .ok_or_else(|| HarnessError::PathEscapesRoot {
                        root: artifact_root.to_path_buf(),
                        path: artifact_root.to_path_buf(),
                    })?
                    .to_path_buf(),
                artifact_root.to_path_buf(),
                None,
            ));
        };
        if !crate::inventory::source_matches_target(environment, source, target, kind) {
            return Err(HarnessError::TargetUnavailable(format!(
                "native source {} does not belong to target {}",
                source.id, target.id
            )));
        }
        if paths_equivalent(std::path::Path::new(&source.logical_path), artifact_root)
            || paths_equivalent(std::path::Path::new(&source.real_path), artifact_root)
        {
            return Ok((
                artifact_root
                    .parent()
                    .ok_or_else(|| HarnessError::PathEscapesRoot {
                        root: artifact_root.to_path_buf(),
                        path: artifact_root.to_path_buf(),
                    })?
                    .to_path_buf(),
                artifact_root.to_path_buf(),
                Some(std::path::Path::new(&source.real_path)),
            ));
        }

        let source_path = if std::fs::symlink_metadata(&source.logical_path).is_ok() {
            std::path::PathBuf::from(&source.logical_path)
        } else {
            std::path::PathBuf::from(&source.real_path)
        };
        let source_root = source_path
            .parent()
            .ok_or_else(|| HarnessError::PathEscapesRoot {
                root: source_path.clone(),
                path: source_path.clone(),
            })?
            .to_path_buf();
        let allowed_link_target = std::fs::symlink_metadata(&source_path)
            .ok()
            .filter(|metadata| metadata.file_type().is_symlink())
            .map(|_| std::path::Path::new(&source.real_path));
        Ok((source_root, source_path, allowed_link_target))
    }
}

fn draft_file(file: crate::catalog::TargetArtifactFile) -> TargetArtifactDraftFile {
    TargetArtifactDraftFile {
        relative_path: file.relative_path,
        target_relative_path: file.target_relative_path,
        content: file.content,
        executable: file.executable,
        media_type: file.media_type,
    }
}

impl HarnessTargetGateway for NativeHarnessTargetGateway {
    type Error = HarnessError;

    fn render(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        existing: Option<&InstallationReceipt>,
    ) -> Result<InstallPlan, Self::Error> {
        // Routing between managed and shared destinations must not weaken
        // receipt identity checks on either path.
        if existing.is_some_and(|receipt| {
            receipt.resource_id != resource.id
                || receipt.target_id != target.id
                || receipt.harness != target.harness
                || receipt.scope != target.scope
        }) {
            return Err(HarnessError::ReceiptTargetMismatch);
        }
        if let Some(link) = existing.and_then(|receipt| receipt.linked_alias.clone()) {
            return linked_delivery::plan_linked_delivery(
                resource,
                bundle,
                target,
                &self.environment,
                existing,
                link,
            );
        }
        if let Some(shared_source) =
            shared_delivery::inferred_shared_delivery(&self.environment, resource, target)
            && existing.is_none_or(|receipt| {
                paths_equivalent(
                    std::path::Path::new(&receipt.artifact_root),
                    std::path::Path::new(&shared_source.artifact_path),
                )
            })
        {
            return shared_delivery::plan_shared_install(
                &self.environment,
                resource,
                bundle,
                target,
                &shared_source,
                existing,
            );
        }
        // An existing separate managed destination remains authoritative. The
        // native planner still validates its receipt before preparing any writes.
        Self::ensure_supported(target)?;
        crate::workflow::plan_install(resource, bundle, target, existing)
    }

    fn render_preview(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        _existing: Option<&InstallationReceipt>,
    ) -> Result<TargetArtifactDraft, Self::Error> {
        Self::ensure_supported(target)?;
        let rendered = crate::catalog::render(resource, bundle, target)?;
        Ok(TargetArtifactDraft {
            root_path: rendered.root_path,
            artifact_relative_path: rendered.artifact_relative_path,
            primary_relative_path: rendered.primary_relative_path,
            directory: rendered.directory,
            compatibility: rendered.compatibility,
            compatibility_note: rendered.note,
            current_target_fingerprint: None,
            files: rendered.files.into_iter().map(draft_file).collect(),
            presence: TargetPresence::Missing,
            representation: TargetRepresentation::Planned,
        })
    }

    fn read_target_preview(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        planned: TargetArtifactDraft,
        source: Option<&NativeSourceRef>,
    ) -> Result<TargetArtifactDraft, Self::Error> {
        let artifact_root =
            std::path::Path::new(&planned.root_path).join(&planned.artifact_relative_path);
        let (read_root, read_artifact, allowed_link_target) = Self::source_read_location(
            source,
            target,
            resource.kind,
            &self.environment,
            &artifact_root,
        )?;
        let observed = crate::filesystem::read_artifact(
            &read_root,
            &read_artifact,
            planned.directory,
            allowed_link_target,
        )?;
        let Some(observed) = observed else {
            return Ok(planned);
        };
        let representation = match observed.representation {
            crate::filesystem::ObservedArtifactRepresentation::Regular => {
                TargetRepresentation::Regular
            }
            crate::filesystem::ObservedArtifactRepresentation::Symlink => {
                TargetRepresentation::Symlink
            }
        };
        let current_target_fingerprint =
            Some(crate::fingerprint::target_fingerprint(&observed.entries));
        Ok(TargetArtifactDraft {
            current_target_fingerprint,
            files: observed.files.into_iter().map(draft_file).collect(),
            presence: TargetPresence::Present,
            representation,
            ..planned
        })
    }

    fn apply(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
        existing: Option<&InstallationReceipt>,
        installed_at: &str,
    ) -> Result<InstallationReceipt, Self::Error> {
        if plan.linked_alias.is_some() {
            return linked_delivery::apply_linked_delivery(
                resource,
                bundle,
                target,
                &self.environment,
                plan,
                existing,
                installed_at,
            );
        }
        if plan.shared_source.is_some() {
            return shared_delivery::apply_shared_install(
                &self.environment,
                resource,
                bundle,
                target,
                plan,
                existing,
                installed_at,
            );
        }
        Self::ensure_supported(target)?;
        crate::kitling_plugin::ensure(&self.environment, target, resource.kind)?;
        crate::workflow::apply_install(resource, bundle, target, plan, existing, installed_at)
    }

    fn inspect(
        &self,
        _resource: &Resource,
        target: &HarnessTarget,
        receipt: Option<&InstallationReceipt>,
    ) -> Result<InstallationStatus, Self::Error> {
        let Some(receipt) = receipt else {
            return Ok(InstallationStatus::NotInstalled);
        };
        let observation = if receipt.linked_alias.is_some() {
            linked_delivery::inspect_linked_installation(target, &self.environment, receipt)?
        } else {
            inspect_installation(target, receipt)?
        };
        match observation {
            TargetObservation::InSync => Ok(InstallationStatus::InSync),
            TargetObservation::Modified => Ok(InstallationStatus::Modified),
            TargetObservation::Missing => Ok(InstallationStatus::Missing),
        }
    }

    fn remove(
        &self,
        target: &HarnessTarget,
        receipt: &InstallationReceipt,
    ) -> Result<(), Self::Error> {
        if receipt.linked_alias.is_some() {
            linked_delivery::remove_linked_installation(target, &self.environment, receipt)
        } else {
            Self::ensure_supported(target)?;
            crate::workflow::remove_installation(target, receipt)
        }
    }
}
