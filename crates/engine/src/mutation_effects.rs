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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MutationEffects {
    pub resources: ChangedResources,
    pub footprints: Vec<ResourceId>,
    pub approvals: Vec<ResourceId>,
    /// Whether a source, a member's way of following it, or what the Library records about
    /// sources changed: the sources and the harness plugins are read again. A change to one of
    /// `resources` that is a member (a rename, a new version, a delete) changes its source too;
    /// the reader that holds the sources knows the members.
    pub sources_changed: bool,
    pub reconcile: Option<Reconcile>,
    pub rewrite_source_references: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ChangedResources {
    #[default]
    None,
    Lists,
    These(Vec<ResourceId>),
    All,
}

impl ChangedResources {
    #[must_use]
    pub fn named(&self) -> &[ResourceId] {
        match self {
            Self::These(resource_ids) => resource_ids,
            Self::None | Self::Lists | Self::All => &[],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Reconcile {
    Resource(ResourceId),
    Resources(Vec<ResourceId>),
    AllActive,
}

#[derive(Clone, Copy, Debug)]
pub enum PlannedFolders<'a> {
    None,
    Copies {
        resource_id: &'a ResourceId,
        removal: Option<&'a AvailabilityRemovalPlan>,
    },
    Deletions(&'a [ResourceDeletionPlan]),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettledApprovals {
    Unchanged,
    CarriedWhenUnchanged,
    Pruned,
    AllowedByRequest,
    All,
}

impl MutationOutcome {
    /// Leaves `removed` out of what an adoption brought in: the same mutation took them out of
    /// the Library again, so nothing may read or deliver them.
    pub fn forget_resources(&mut self, removed: &[ResourceId]) {
        if let Self::Adoption { resource_ids, .. } = self {
            *resource_ids = std::mem::take(resource_ids)
                .into_iter()
                .filter(|resource_id| !removed.contains(resource_id))
                .collect();
        }
    }

    #[must_use]
    #[expect(clippy::too_many_lines, reason = "one arm per outcome, by design")]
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
            Self::TurnedOn {
                turned_on, refused, ..
            } => MutationEffects {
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
            Self::Installed {
                resource_id,
                replaced,
                ..
            } => MutationEffects {
                resources: ChangedResources::These(
                    std::iter::once(resource_id)
                        .chain(replaced)
                        .cloned()
                        .collect(),
                ),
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
            Self::UpstreamUpdatesSet { .. } => MutationEffects {
                sources_changed: true,
                ..MutationEffects::default()
            },
            // Resources that were only in the Project left the Library or are off.
            Self::ProjectRemoved { .. } => MutationEffects {
                resources: ChangedResources::Lists,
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
            | Self::OffCopiesTrashed { .. }
            | Self::PackageExported { .. }
            | Self::Completed => MutationEffects::default(),
        }
    }
}

impl LibraryMutation {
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
            | Self::TrashOffCopies { .. }
            | Self::ImportFolder { .. }
            | Self::ReplaceWithFolder { .. }
            | Self::ApproveFiles { .. }
            | Self::DeclineFiles { .. }
            | Self::IncludeTarget { .. }
            | Self::ExcludeTarget { .. }
            | Self::RemoveLink { .. }
            | Self::ReplaceInstructionFile { .. }
            | Self::SyncCopies { .. }
            | Self::UseHarnessCopy { .. }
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

    #[must_use]
    pub const fn settled_approvals(&self) -> SettledApprovals {
        match self {
            Self::CreateResource { .. }
            | Self::CreateHarnessInstruction { .. }
            | Self::UpdateResource { .. }
            | Self::ImportResource { .. }
            | Self::RestoreRevision { .. }
            | Self::UseHarnessCopy { .. } => SettledApprovals::CarriedWhenUnchanged,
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
            | Self::TrashOffCopies { .. }
            | Self::ImportFolder { .. }
            | Self::ReplaceWithFolder { .. }
            | Self::ApproveFiles { .. }
            | Self::DeclineFiles { .. }
            | Self::IncludeTarget { .. }
            | Self::ExcludeTarget { .. }
            | Self::RemoveLink { .. }
            | Self::ReplaceInstructionFile { .. }
            | Self::SyncCopies { .. }
            | Self::InstallFromUpstream { .. }
            | Self::AddUpstreamMembers { .. }
            | Self::StopUpstreamUpdates { .. }
            | Self::SetUpstreamUpdates { .. }
            | Self::RemoveUpstreamSource { .. }
            | Self::ChangeTags { .. } => SettledApprovals::Unchanged,
        }
    }
}
