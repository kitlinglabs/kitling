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
    /// Adapter-specific failure type.
    type Error: Error + Send + Sync + 'static;

    /// Resolves one Resource, its verified canonical bytes, Target, and matching Installation
    /// receipt for Target work.
    ///
    /// A storage Adapter should implement this as a lazy indexed lookup that does not hydrate
    /// or verify unrelated Resources.
    ///
    /// # Errors
    ///
    /// Returns the repository error when the Resource or Target cannot be resolved safely.
    fn load_target_context(
        &mut self,
        resource_id: &ResourceId,
        target_id: &str,
    ) -> Result<TargetContext, Self::Error>;

    /// Applies the Resource's file approvals to the bytes [`Self::load_target_context`] already
    /// verified, so the bundle is what harnesses receive. Reads no files.
    ///
    /// # Errors
    ///
    /// Returns the bundle-store error when the bytes cannot be delivered as they are.
    fn read_verified(&self, context: &TargetContext) -> Result<DeliveryBundle, Self::Error>;
}

/// Focused target-delivery seam for callers that already hold a canonical Resource.
pub trait HarnessTargetGateway: Send + Sync {
    /// Adapter-specific failure type.
    type Error: Error + Send + Sync + 'static;

    /// Renders a canonical Resource for a Target without writing it.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when the Target is unsupported or rendering fails.
    fn render(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        existing: Option<&InstallationReceipt>,
    ) -> Result<InstallPlan, Self::Error>;

    /// Renders one bounded Target artifact projection.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when Target rendering fails.
    fn render_preview(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        existing: Option<&InstallationReceipt>,
    ) -> Result<TargetArtifactDraft, Self::Error>;

    /// Reads one existing Target artifact or returns the generated fallback draft.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when Target evidence cannot be observed safely.
    fn read_target_preview(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        planned: TargetArtifactDraft,
        source: Option<&NativeSourceRef>,
    ) -> Result<TargetArtifactDraft, Self::Error>;

    /// Applies a reviewed Target artifact.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when the Target precondition or write fails.
    fn apply(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        target: &HarnessTarget,
        plan: &InstallPlan,
        existing: Option<&InstallationReceipt>,
        installed_at: &str,
    ) -> Result<InstallationReceipt, Self::Error>;

    /// Reports the relationship between a Target and its receipt.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when Target evidence cannot be inspected safely.
    fn inspect(
        &self,
        resource: &Resource,
        target: &HarnessTarget,
        receipt: Option<&InstallationReceipt>,
    ) -> Result<InstallationStatus, Self::Error>;

    /// Removes only a receipt-matching Target artifact.
    ///
    /// # Errors
    ///
    /// Returns the gateway error when the receipt does not match or removal fails safely.
    fn remove(
        &self,
        target: &HarnessTarget,
        receipt: &InstallationReceipt,
    ) -> Result<(), Self::Error>;
}

/// One file of a bundle, as the delivery rules read it.
#[derive(Clone, Copy, Debug)]
pub struct BundleFileRef<'a> {
    pub path: &'a str,
    pub digest: &'a str,
    pub content: &'a [u8],
}

/// The delivery rules the Harness specs define, for persistence decisions that depend on them.
///
/// They say which files ask for permissions, what a Target receives without approval, and what
/// a Harness is called. `harnesses` implements it; storage takes it where a decision needs it, so storage
/// never depends on the Harness adapter.
pub trait DeliveryRules: Send + Sync {
    /// Whether `resource` has a file whose permissions need the user's approval.
    fn needs_approvals(&self, resource: &Resource) -> bool;

    /// The permission questions `files` of a Resource of `kind` raise.
    fn approvable(
        &self,
        kind: domain::resource::ResourceKind,
        entrypoint_path: &str,
        files: &mut dyn Iterator<Item = BundleFileRef<'_>>,
    ) -> Vec<crate::install_preview::InstallDecision>;

    /// The permission questions `bundle`'s files raise for `resource`.
    fn approvable_files(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
    ) -> Vec<crate::install_preview::InstallDecision>;

    /// What a Target receives of `resource`: every approved permission kept, the rest left out.
    ///
    /// # Errors
    ///
    /// Why the Resource cannot be delivered: a repository-shaped bundle, or permissions that
    /// cannot be read or left out.
    fn delivery_bundle(
        &self,
        resource: &Resource,
        bundle: &CanonicalBundle,
        approved: &domain::trust::ApprovedFiles,
    ) -> Result<DeliveryBundle, String>;

    /// The capability fields in an entrypoint's frontmatter.
    fn capability_fields(
        &self,
        kind: domain::resource::ResourceKind,
        entrypoint: &str,
    ) -> Vec<&'static str>;

    /// The display name a Harness's spec declares.
    fn display_name(&self, harness: domain::harness::HarnessId) -> &'static str;
}
