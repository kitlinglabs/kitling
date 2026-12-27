//! Focused native Harness capability Adapters.

use domain::{
    harness::HarnessId,
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    resource::Resource,
};
use engine::{
    canonical_bundle::CanonicalBundle,
    ports::HarnessTargetGateway,
    target_application::{TargetArtifactDraft, TargetArtifactDraftFile},
};

use crate::{
    error::HarnessError,
    filesystem::paths_equivalent,
    inventory::HarnessEnvironment,
    workflow::{TargetObservation, inspect_installation},
};
use crate::{linked_delivery, shared_delivery};

#[derive(Clone, Debug)]
pub struct NativeHarnessTargetGateway {
    environment: HarnessEnvironment,
}

impl NativeHarnessTargetGateway {
    #[must_use]
    pub const fn new(environment: HarnessEnvironment) -> Self {
        Self { environment }
    }

    /// The folder `resource` was found in, when delivery to `target` keeps that one up to date (a
    /// folder several harnesses read) rather than writing a folder of the Target's own.
    #[must_use]
    pub fn in_place_folder(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
    ) -> Option<std::path::PathBuf> {
        shared_delivery::inferred_shared_delivery(&self.environment, resource, target)
            .map(|shared| shared.artifact_path.into())
    }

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

    pub fn shared_delivery_files(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
    ) -> Result<Vec<crate::catalog::TargetArtifactFile>, HarnessError> {
        shared_delivery::shared_delivery_files(&self.environment, resource, bundle, target, plan)
    }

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
            receipt.resource_id != resource.id || !crate::receipt_targets(receipt, target)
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
            files: rendered.files.into_iter().map(draft_file).collect(),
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
