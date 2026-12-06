//! What a committed mutation changed, and which harness folders it writes.
//!
//! Everything that acts after a commit reads these: the reads every window holds, automatic
//! delivery, the git cache's references, token footprints and file approvals.
//!
//! [`MutationOutcome::effects`], [`LibraryMutation::planned_folders`] and
//! [`LibraryMutation::settled_approvals`] match every variant by name, with no fallback: a new
//! mutation or outcome does not compile until what it changes is declared here.

use crate::insights::deletion::{AvailabilityRemovalPlan, ResourceDeletionPlan};
use crate::mutations::{LibraryMutation, MutationOutcome};
use domain::identifiers::ResourceId;

/// What one committed mutation changed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MutationEffects {
    /// The Resources whose rows and details are read again. The status always is.
    pub resources: ChangedResources,
    /// The Resources whose token footprints are computed again: a new version, or a copy
    /// delivered or removed.
    pub footprints: Vec<ResourceId>,
    /// The Resources whose file approvals the commit settles, as
    /// [`LibraryMutation::settled_approvals`] says.
    pub approvals: Vec<ResourceId>,
    /// Whether a source, a member's way of following it, or what the Library records about
    /// sources changed: the sources and the harness plugins are read again. A change to one of
    /// `resources` that is a member (a rename, a new version, a delete) changes its source too;
    /// the reader that holds the sources knows the members.
    pub sources_changed: bool,
    /// The Harness delivery the commit implies, if any.
    pub reconcile: Option<Reconcile>,
    /// Whether the git URLs the Library references may have changed, so the git cache's record
    /// of them is written again.
    pub rewrite_source_references: bool,
}

/// The Resources whose cached reads a commit makes stale.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ChangedResources {
    /// No Resource's row or details.
    #[default]
    None,
    /// Every Resource list, but no Resource's details (cleared history changes every row).
    Lists,
    /// These Resources' rows and details.
    These(Vec<ResourceId>),
    /// Every Resource's rows and details: the outcome does not say which changed.
    All,
}

impl ChangedResources {
    /// The Resources named, when the change names them.
    #[must_use]
    pub fn named(&self) -> &[ResourceId] {
        match self {
            Self::These(resource_ids) => resource_ids,
            Self::None | Self::Lists | Self::All => &[],
        }
    }
}

/// The automatic Harness delivery a commit implies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reconcile {
    /// One Resource is delivered to every active Target.
    Resource(ResourceId),
    /// These Resources are delivered to every active Target.
    Resources(Vec<ResourceId>),
    /// Every Resource is delivered to every active Target.
    AllActive,
}

/// The harness folders a mutation writes, known before it applies (a delete's receipts are gone
/// after).
#[derive(Clone, Copy, Debug)]
pub enum PlannedFolders<'a> {
    /// No harness folder, or none of its own: each step of a Turn off or a Replace writes as its
    /// own mutation.
    None,
    /// Every copy of `resource_id` its receipts name, and the native paths of `removal`.
    Copies {
        resource_id: &'a ResourceId,
        removal: Option<&'a AvailabilityRemovalPlan>,
    },
    /// What deleting each Resource with its plan removes.
    Deletions(&'a [ResourceDeletionPlan]),
}

/// The file approvals a committed mutation settles for [`MutationEffects::approvals`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettledApprovals {
    /// Approvals stay as they are.
    Unchanged,
    /// Nothing written is approved anew (the app also saves agents' proposals and restores
    /// versions an agent may have written); entrypoint permissions approved before carry over
    /// when their values are the same.
    CarriedWhenUnchanged,
    /// A resolve recorded what was allowed in its own transaction: only approvals of bytes no
    /// longer present go.
    Pruned,
    /// The entrypoint permissions an agent asked for, which the user allowed.
    AllowedByRequest,
    /// Every file of the Resources, as the user reviewed them.
    All,
}

impl MutationOutcome {
    /// What this commit changed, for everything that acts after it.
    #[must_use]
    #[allow(clippy::too_many_lines)] // One arm per outcome, by design.
    pub fn effects(&self) -> MutationEffects {
        let one = |resource_id: &ResourceId| vec![resource_id.clone()];
        match self {
            Self::Resource { resource_id } | Self::ResourceCommitted { resource_id, .. } => {
                MutationEffects {
                    resources: ChangedResources::These(one(resource_id)),
                    footprints: one(resource_id),
                    approvals: one(resource_id),
                    reconcile: Some(Reconcile::Resource(resource_id.clone())),
                    ..MutationEffects::default()
                }
            }
            // The head did not move: nothing is delivered.
            Self::AttemptSaved { resource_id, .. } => MutationEffects {
                resources: ChangedResources::These(one(resource_id)),
                ..MutationEffects::default()
            },
            Self::SharedSourceUpdated { resource_id }
            | Self::AvailabilityRemoved { resource_id, .. } => MutationEffects {
                resources: ChangedResources::These(one(resource_id)),
                footprints: one(resource_id),
                ..MutationEffects::default()
            },
            Self::ResourceDeleted { resource_id, .. } => MutationEffects {
                resources: ChangedResources::These(one(resource_id)),
                rewrite_source_references: true,
                ..MutationEffects::default()
            },
            // The Resources a run skipped or stopped at are read again too.
            Self::ResourcesDeleted {
                deleted,
                skipped,
                stopped,
            } => MutationEffects {
                resources: ChangedResources::These(
                    deleted
                        .iter()
                        .map(|deleted| deleted.resource_id.clone())
                        .chain(skipped.iter().map(|skipped| skipped.resource_id.clone()))
                        .chain(stopped.iter().map(|stopped| stopped.resource_id.clone()))
                        .collect(),
                ),
                rewrite_source_references: true,
                ..MutationEffects::default()
            },
            Self::Adoption { resource_ids, .. } => MutationEffects {
                resources: ChangedResources::These(resource_ids.to_vec()),
                reconcile: Some(Reconcile::Resources(resource_ids.to_vec())),
                ..MutationEffects::default()
            },
            Self::Retagged { resource_ids } => MutationEffects {
                resources: ChangedResources::These(resource_ids.to_vec()),
                ..MutationEffects::default()
            },
            Self::TurnedOff {
                turned_off,
                refused,
            } => MutationEffects {
                resources: ChangedResources::These(
                    turned_off
                        .iter()
                        .map(|off| off.resource_id.clone())
                        .chain(refused.iter().map(|refused| refused.resource_id.clone()))
                        .collect(),
                ),
                ..MutationEffects::default()
            },
            // Automatic delivery puts back the copies Turn off removed.
            Self::TurnedOn { turned_on, refused } => MutationEffects {
                resources: ChangedResources::These(
                    turned_on
                        .iter()
                        .cloned()
                        .chain(refused.iter().map(|refused| refused.resource_id.clone()))
                        .collect(),
                ),
                reconcile: Some(Reconcile::Resources(turned_on.clone())),
                ..MutationEffects::default()
            },
            Self::ActivityHistoryCleared { .. } => MutationEffects {
                resources: ChangedResources::Lists,
                ..MutationEffects::default()
            },
            Self::Project { .. } => MutationEffects {
                resources: ChangedResources::All,
                reconcile: Some(Reconcile::AllActive),
                ..MutationEffects::default()
            },
            // The Resources it took in follow the sources they came with.
            Self::PackageImported { .. } => MutationEffects {
                resources: ChangedResources::All,
                sources_changed: true,
                reconcile: Some(Reconcile::AllActive),
                ..MutationEffects::default()
            },
            Self::Installed { resource_id, .. } => MutationEffects {
                resources: ChangedResources::All,
                footprints: one(resource_id),
                ..MutationEffects::default()
            },
            Self::LinkedGroupInstalled { resource_id, .. } => MutationEffects {
                footprints: one(resource_id),
                ..MutationEffects::default()
            },
            // A resolved operation may have been any change, a source's included.
            Self::RecoveryResolved { .. } => MutationEffects {
                resources: ChangedResources::All,
                sources_changed: true,
                ..MutationEffects::default()
            },
            Self::UpstreamCommitted { resource_ids, .. } => MutationEffects {
                approvals: resource_ids.to_vec(),
                sources_changed: true,
                reconcile: Some(Reconcile::Resources(resource_ids.to_vec())),
                rewrite_source_references: true,
                ..MutationEffects::default()
            },
            Self::UpstreamUpdatesStopped { .. } | Self::UpstreamSourceRemoved { .. } => {
                MutationEffects {
                    sources_changed: true,
                    rewrite_source_references: true,
                    ..MutationEffects::default()
                }
            }
            // A Project's Resources can follow a source installed into it.
            Self::UpstreamUpdatesSet { .. } | Self::ProjectRemoved { .. } => MutationEffects {
                sources_changed: true,
                ..MutationEffects::default()
            },
            Self::ProjectTrusted { resource_ids, .. } => MutationEffects {
                approvals: resource_ids.to_vec(),
                reconcile: Some(Reconcile::Resources(resource_ids.to_vec())),
                ..MutationEffects::default()
            },
            Self::ResourcesKept { .. }
            | Self::ResourcesUnkept { .. }
            | Self::PackageExported { .. }
            | Self::Completed => MutationEffects::default(),
        }
    }
}

impl LibraryMutation {
    /// The harness folders this mutation writes, read before it applies.
    #[must_use]
    pub fn planned_folders(&self) -> PlannedFolders<'_> {
        match self {
            Self::Install { plan } => PlannedFolders::Copies {
                resource_id: &plan.resource_id,
                removal: None,
            },
            Self::InstallLinkedGroup { plan } => PlannedFolders::Copies {
                resource_id: &plan.resource_id,
                removal: None,
            },
            Self::RemoveAvailability { plan } => PlannedFolders::Copies {
                resource_id: &plan.resource_id,
                removal: Some(plan),
            },
            Self::DeleteResource { plan } => PlannedFolders::Deletions(std::slice::from_ref(plan)),
            Self::DeleteResources { plans } => PlannedFolders::Deletions(plans),
            Self::CreateHarnessInstruction { .. }
            | Self::CreateResource { .. }
            | Self::UpdateResource { .. }
            | Self::SaveAttempt { .. }
            | Self::PublishAttempt { .. }
            | Self::SaveEvalSuite { .. }
            | Self::RestoreRevision { .. }
            | Self::ImportResource { .. }
            | Self::AddProject { .. }
            | Self::RemoveProject { .. }
            | Self::TrustProject { .. }
            | Self::AdoptNativeResources { .. }
            | Self::ResolveRecovery { .. }
            | Self::ExportPortablePackage { .. }
            | Self::ImportPortablePackage { .. }
            | Self::ClearActivityHistory { .. }
            | Self::KeepResources { .. }
            | Self::UnkeepResources { .. }
            | Self::TurnOff { .. }
            | Self::TurnOn { .. }
            | Self::ImportFolder { .. }
            | Self::ReplaceWithFolder { .. }
            | Self::ApproveFiles { .. }
            | Self::DeclineFiles { .. }
            | Self::IncludeTarget { .. }
            | Self::ExcludeTarget { .. }
            | Self::ReplaceInstructionFile { .. }
            | Self::SyncCopies { .. }
            | Self::DismissAutoSyncNotice
            | Self::InstallFromUpstream { .. }
            | Self::ResolveUpstream { .. }
            | Self::AddUpstreamMembers { .. }
            | Self::StopUpstreamUpdates { .. }
            | Self::SetUpstreamUpdates { .. }
            | Self::UseSourceVersion { .. }
            | Self::RemoveUpstreamSource { .. }
            | Self::AllowRequestedPermissions { .. }
            | Self::ChangeTags { .. } => PlannedFolders::None,
        }
    }

    /// The file approvals this mutation settles once it commits, for the Resources its outcome
    /// names ([`MutationEffects::approvals`]).
    #[must_use]
    pub const fn settled_approvals(&self) -> SettledApprovals {
        match self {
            Self::CreateResource { .. }
            | Self::CreateHarnessInstruction { .. }
            | Self::UpdateResource { .. }
            | Self::ImportResource { .. }
            | Self::RestoreRevision { .. } => SettledApprovals::CarriedWhenUnchanged,
            Self::ResolveUpstream { .. } | Self::UseSourceVersion { .. } => {
                SettledApprovals::Pruned
            }
            Self::AllowRequestedPermissions { .. } => SettledApprovals::AllowedByRequest,
            Self::TrustProject { .. } => SettledApprovals::All,
            Self::SaveAttempt { .. }
            | Self::PublishAttempt { .. }
            | Self::SaveEvalSuite { .. }
            | Self::AddProject { .. }
            | Self::RemoveProject { .. }
            | Self::AdoptNativeResources { .. }
            | Self::Install { .. }
            | Self::InstallLinkedGroup { .. }
            | Self::RemoveAvailability { .. }
            | Self::DeleteResource { .. }
            | Self::DeleteResources { .. }
            | Self::ResolveRecovery { .. }
            | Self::ExportPortablePackage { .. }
            | Self::ImportPortablePackage { .. }
            | Self::ClearActivityHistory { .. }
            | Self::KeepResources { .. }
            | Self::UnkeepResources { .. }
            | Self::TurnOff { .. }
            | Self::TurnOn { .. }
            | Self::ImportFolder { .. }
            | Self::ReplaceWithFolder { .. }
            | Self::ApproveFiles { .. }
            | Self::DeclineFiles { .. }
            | Self::IncludeTarget { .. }
            | Self::ExcludeTarget { .. }
            | Self::ReplaceInstructionFile { .. }
            | Self::SyncCopies { .. }
            | Self::DismissAutoSyncNotice
            | Self::InstallFromUpstream { .. }
            | Self::AddUpstreamMembers { .. }
            | Self::StopUpstreamUpdates { .. }
            | Self::SetUpstreamUpdates { .. }
            | Self::RemoveUpstreamSource { .. }
            | Self::ChangeTags { .. } => SettledApprovals::Unchanged,
        }
    }
}
