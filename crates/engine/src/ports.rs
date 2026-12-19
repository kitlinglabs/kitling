//! Application ports implemented by storage and harness adapters.

use std::error::Error;

use domain::{
    installation::{HarnessTarget, InstallPlan, InstallationReceipt, InstallationStatus},
    resource::{NativeSourceRef, Resource},
};

use crate::{
    canonical_bundle::CanonicalBundle,
    target_application::{DeliveryBundle, TargetArtifactDraft, TargetContext},
};
use domain::identifiers::ResourceId;

/// Indexed Resource, Target, and receipt lookup plus verified canonical bytes for Target work.
///
/// Adapters are bound to one library when constructed, so no port takes a library path.
pub trait LibraryRepository: Send {
    type Error: Error + Send + Sync + 'static;

    fn load_target_context(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TargetContext, Self::Error>;

    fn read_verified(&self, context: &TargetContext) -> Result<DeliveryBundle, Self::Error>;
}

pub trait HarnessTargetGateway: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn render(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        existing: Option<&InstallationReceipt>,
    ) -> Result<InstallPlan, Self::Error>;

    fn render_preview(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        existing: Option<&InstallationReceipt>,
    ) -> Result<TargetArtifactDraft, Self::Error>;

    fn read_target_preview(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        planned: TargetArtifactDraft,
        source: Option<&NativeSourceRef>,
    ) -> Result<TargetArtifactDraft, Self::Error>;

    fn apply(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
        existing: Option<&InstallationReceipt>,
        installed_at: &str,
    ) -> Result<InstallationReceipt, Self::Error>;

    fn inspect(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        receipt: Option<&InstallationReceipt>,
    ) -> Result<InstallationStatus, Self::Error>;

    fn remove(
        &self,
        target: &HarnessTarget,
        receipt: &InstallationReceipt,
    ) -> Result<(), Self::Error>;
}

#[derive(Clone, Copy, Debug)]
pub struct BundleFileRef<'a> {
    pub path: &'a str,
    pub digest: &'a str,
    pub content: &'a [u8],
}

/// The delivery rules the Harness specs define, for persistence decisions that depend on them.
///
/// They say which files ask for permissions, what a Target receives without approval, and what
/// a Harness is called. `harnesses` implements it; storage takes it where a decision needs it,
/// so storage never depends on the Harness adapter.
pub trait DeliveryRules: Send + Sync {
    fn needs_approvals(&self, resource: &Resource) -> bool;

    fn approvable(
        &self,
        kind: domain::resource::ResourceKind,
        entrypoint_path: &str,
        files: &mut dyn Iterator<Item = BundleFileRef<'_>>,
    ) -> Vec<crate::install_preview::InstallDecision>;

    fn approvable_files(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
    ) -> Vec<crate::install_preview::InstallDecision>;

    fn delivery_bundle(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        approved: &domain::trust::ApprovedFiles,
    ) -> Result<DeliveryBundle, String>;

    fn capability_fields(
        &self,
        kind: domain::resource::ResourceKind,
        entrypoint: &str,
    ) -> Vec<&'static str>;

    fn display_name(&self, harness: domain::harness::HarnessId) -> &'static str;
}
