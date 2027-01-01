//! Resource deletion plans and execution-time validation.

use std::collections::HashSet;

use domain::{
    harness::HarnessId,
    identifiers::{ProjectId, ResourceId},
    lineage::Precondition,
    resource::Scope,
};

pub const MAX_DELETION_PLAN_ARTIFACTS: usize = 512;
pub const MAX_DELETION_ARTIFACT_ID_BYTES: usize = 512;
pub const MAX_DELETION_DISPLAY_PATH_BYTES: usize = 4_096;
pub const MAX_DELETION_FINGERPRINT_BYTES: usize = 1_024;
pub const MAX_DELETION_PRECONDITION_BYTES: usize = 4_096;
pub const MAX_DELETION_PLAN_AGE_MS: u64 = 15 * 60 * 1_000;
pub const DEFAULT_DELETION_PLAN_MAX_AGE_MS: u64 = 5 * 60 * 1_000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeletionArtifactState {
    Clean,
    Missing,
    Modified,
    /// The artifact changed in the harness and the person confirmed deleting it anyway
    /// ([`ResourceDeletionPlan::confirm_changed_copies`]): it goes to the Trash with the bytes
    /// the plan recorded, never removed outright.
    ConfirmedChanged,
    Blocked,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeletionBlock {
    OutsideAllowedRoots,
    EscapesProject,
    BadLink,
    CantInspect,
    /// The copy holds content the Library can't give back: it changed in the harness. The person
    /// may delete it anyway, to the Trash ([`DeletionArtifactState::ConfirmedChanged`]).
    ChangedInHarness,
}

/// Begins the source id of a copy that nothing in the Library records: only deleting the whole
/// Resource takes it along.
pub const UNRECORDED_SOURCE: &str = "unrecorded:";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletionArtifactPlan {
    pub artifact_id: String,
    pub display_path: String,
    pub harnesses: Vec<HarnessId>,
    pub scopes: Vec<Scope>,
    pub installation_ids: Vec<String>,
    pub source_ids: Vec<String>,
    /// Logical native paths represented by the source contributors.
    ///
    /// These paths are retained so execution can reject a stale plan before removing a tracked
    /// symlink alias whose destination changed after review.
    pub source_paths: Vec<String>,
    /// Whether each source path was a symlink when the plan was reviewed.
    pub source_aliases: Vec<bool>,
    pub project_ids: Vec<ProjectId>,
    pub state: DeletionArtifactState,
    /// Why a Modified or Blocked artifact stops the deletion; `None` otherwise.
    pub reason: Option<DeletionBlock>,
    pub expected_fingerprint: Option<String>,
}

impl DeletionArtifactPlan {
    /// This artifact as the Library records it; `None` when it records none of it.
    fn recorded(&self) -> Option<Self> {
        let mut recorded = self.clone();
        let mut kept = self
            .source_ids
            .iter()
            .map(|id| !id.starts_with(UNRECORDED_SOURCE));
        let mut kept_paths = kept.clone();
        let mut kept_aliases = kept.clone();
        recorded.source_ids.retain(|_| kept.next().unwrap_or(true));
        recorded
            .source_paths
            .retain(|_| kept_paths.next().unwrap_or(true));
        recorded
            .source_aliases
            .retain(|_| kept_aliases.next().unwrap_or(true));
        (!recorded.source_ids.is_empty() || !recorded.installation_ids.is_empty())
            .then_some(recorded)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletedLink {
    /// The link's own path, never the copy's.
    pub display_path: String,
    pub harnesses: Vec<HarnessId>,
    pub project_ids: Vec<ProjectId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDeletionPlan {
    pub resource_id: ResourceId,
    pub precondition: Precondition,
    pub artifacts: Vec<DeletionArtifactPlan>,
    /// The alias side of each linked pair (Claude Code's link to the Codex copy) as its own
    /// artifact: the link alone, authorised by the alias's receipt. Its owner's artifact in
    /// [`Self::artifacts`] still accounts for both, so deleting the Resource removes the link
    /// before the copy it points at; these entries are only for removing the link on its own.
    pub linked_aliases: Vec<DeletionArtifactPlan>,
    /// Every link that leaves with the copy it leads to: a location of its own, though no copy.
    /// Shown and counted only; [`Self::artifacts`] accounts for removing them.
    pub links: Vec<DeletedLink>,
    /// Harnesses that load the Resource from one of their own plugins: deleting it leaves
    /// them loading it. Shown only; nothing is removed or checked through it.
    pub plugin_loads: Vec<crate::read_models::PluginLoad>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AvailabilityRemovalPlan {
    pub resource_id: ResourceId,
    pub precondition: Precondition,
    pub artifact: DeletionArtifactPlan,
    pub created_at_ms: i64,
}

/// Why a Resource deletion plan cannot be previewed or executed safely.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ResourceDeletionPlanError {
    #[error("deletion Resource identity is empty")]
    EmptyResourceId,
    #[error("deletion precondition does not pin a bounded Resource bundle digest")]
    InvalidBundleDigest,
    #[error("deletion plan has {actual} artifacts; limit is {limit}")]
    TooManyArtifacts { actual: usize, limit: usize },
    #[error("deletion artifact {index} has an invalid identity")]
    InvalidArtifactId { index: usize },
    #[error("deletion artifact identity is duplicated: {0}")]
    DuplicateArtifactId(String),
    #[error("deletion artifact {index} has an invalid path label")]
    InvalidDisplayPath { index: usize },
    #[error("deletion artifact {index} requires a bounded fingerprint")]
    InvalidCleanFingerprint { index: usize },
    #[error("confirmed deletion artifact {index} did not change in the harness")]
    InvalidConfirmation { index: usize },
    #[error("deletion artifact {index} fingerprint is too long")]
    FingerprintTooLong { index: usize },
    #[error("deletion artifact {index} has no availability contributor")]
    MissingArtifactContributor { index: usize },
    #[error("deletion artifact {index} has an invalid contributor")]
    InvalidContributorId { index: usize },
    #[error("deletion artifact {index} has an invalid source path")]
    InvalidSourcePath { index: usize },
    #[error("deletion artifact {index} has mismatched source identities and paths")]
    MismatchedSourcePathCount { index: usize },
    #[error("deletion artifact {index} has mismatched source identities and alias states")]
    MismatchedSourceAliasCount { index: usize },
    #[error("deletion contributor identity is duplicated: {0}")]
    DuplicateContributorId(String),
    /// Modified content must be reviewed before deletion can execute.
    #[error("deletion artifact {index} is modified")]
    ModifiedArtifact { index: usize },
    /// A blocked artifact cannot be removed safely.
    #[error("deletion artifact {index} is blocked")]
    BlockedArtifact { index: usize },
    /// The caller selected a plan lifetime above the hard safety bound.
    #[error("deletion plan max age {actual_ms}ms exceeds {limit_ms}ms")]
    MaxAgeExceedsLimit { actual_ms: u64, limit_ms: u64 },
    #[error("deletion plan timestamp is invalid or in the future")]
    CreatedInFuture,
    #[error("deletion plan is {age_ms}ms old; maximum is {max_age_ms}ms")]
    Expired { age_ms: u64, max_age_ms: u64 },
}

impl ResourceDeletionPlan {
    /// The copies the plan removes: one that is already missing is nowhere to remove.
    pub fn present(&self) -> impl Iterator<Item = &DeletionArtifactPlan> {
        self.artifacts
            .iter()
            .filter(|artifact| artifact.state != DeletionArtifactState::Missing)
    }

    /// How many places a delete removes something from: each copy, and each link beside it.
    #[must_use]
    pub fn location_count(&self) -> usize {
        self.present().count() + self.links.len()
    }

    pub fn validate_preview(&self) -> Result<(), ResourceDeletionPlanError> {
        self.validate_common(Review::Preview)
    }

    pub fn validate(&self, now_ms: i64, max_age_ms: u64) -> Result<(), ResourceDeletionPlanError> {
        self.validate_common(Review::Execution { trash: true })?;
        validate_plan_age(self.created_at_ms, now_ms, max_age_ms)
    }

    #[must_use]
    pub fn is_executable(&self) -> bool {
        self.validate_common(Review::Execution { trash: true })
            .is_ok()
    }

    /// The person confirmed deleting the Resource anyway: every copy that changed in a harness
    /// ([`DeletionBlock::ChangedInHarness`]) goes to the Trash with the bytes this plan recorded
    /// instead of stopping the deletion. Blocked copies stay blocked. Only the person's own
    /// confirmation in the app calls this; every other caller's plan still stops at a changed
    /// copy.
    pub fn confirm_changed_copies(&mut self) {
        for artifact in &mut self.artifacts {
            if artifact.state == DeletionArtifactState::Modified
                && artifact.reason == Some(DeletionBlock::ChangedInHarness)
            {
                artifact.state = DeletionArtifactState::ConfirmedChanged;
            }
        }
    }

    #[must_use]
    pub fn availability_removal(&self, artifact_id: &str) -> Option<AvailabilityRemovalPlan> {
        let artifact = self
            .artifacts
            .iter()
            .find(|artifact| artifact.artifact_id == artifact_id)?
            .recorded()?;
        Some(AvailabilityRemovalPlan {
            resource_id: self.resource_id.clone(),
            precondition: self.precondition.clone(),
            artifact,
            created_at_ms: self.created_at_ms,
        })
    }

    /// The removal of the one copy Kitling installed under `installation_id`, authorised by its
    /// receipt: the artifact that receipt alone accounts for, or the link alone when the receipt
    /// is a linked alias. `None` when the copy is shared with another receipt (including a copy
    /// a linked alias points at, so removing it never breaks the harness that links to it) or a
    /// native source, or is not part of this plan, so removing it never takes anything else
    /// with it. Whether it can run now is [`AvailabilityRemovalPlan::is_executable`]: a
    /// modified or blocked copy is never removed.
    #[must_use]
    pub fn receipt_removal(&self, installation_id: &str) -> Option<AvailabilityRemovalPlan> {
        let sole = |artifact: &DeletionArtifactPlan| {
            artifact.source_ids.is_empty()
                && matches!(artifact.installation_ids.as_slice(), [only] if only == installation_id)
        };
        let artifact = self
            .artifacts
            .iter()
            .chain(&self.linked_aliases)
            .filter_map(DeletionArtifactPlan::recorded)
            .find(sole)?;
        Some(AvailabilityRemovalPlan {
            resource_id: self.resource_id.clone(),
            precondition: self.precondition.clone(),
            artifact,
            created_at_ms: self.created_at_ms,
        })
    }

    /// Moving the one copy Kitling installed under `installation_id` to the Trash after the
    /// person changed it, as they confirmed: that copy alone (never a native source or a copy
    /// shared with another receipt), at the bytes this plan recorded. `None` when the copy is
    /// not changed in the harness or not Kitling's alone.
    #[must_use]
    pub fn changed_copy_trash(&self, installation_id: &str) -> Option<AvailabilityRemovalPlan> {
        let mut removal = self.receipt_removal(installation_id)?;
        (removal.artifact.state == DeletionArtifactState::Modified
            && removal.artifact.reason == Some(DeletionBlock::ChangedInHarness)
            && removal.artifact.expected_fingerprint.is_some())
        .then(|| {
            removal.artifact.state = DeletionArtifactState::ConfirmedChanged;
            removal
        })
    }

    fn validate_common(&self, review: Review) -> Result<(), ResourceDeletionPlanError> {
        validate_plan_identity(&self.resource_id, &self.precondition, self.created_at_ms)?;
        if self.artifacts.len() > MAX_DELETION_PLAN_ARTIFACTS {
            return Err(ResourceDeletionPlanError::TooManyArtifacts {
                actual: self.artifacts.len(),
                limit: MAX_DELETION_PLAN_ARTIFACTS,
            });
        }
        validate_artifacts(&self.artifacts, review)
    }
}

impl AvailabilityRemovalPlan {
    pub fn validate(&self, now_ms: i64, max_age_ms: u64) -> Result<(), ResourceDeletionPlanError> {
        self.validate_common()?;
        validate_plan_age(self.created_at_ms, now_ms, max_age_ms)
    }

    #[must_use]
    pub fn is_executable(&self) -> bool {
        self.validate_common().is_ok()
    }

    /// A changed copy goes to the Trash only as the person confirmed, with the whole Resource or
    /// alone ([`ResourceDeletionPlan::changed_copy_trash`]): a confirmed copy Kitling installed
    /// and nothing else shares.
    fn validate_common(&self) -> Result<(), ResourceDeletionPlanError> {
        validate_plan_identity(&self.resource_id, &self.precondition, self.created_at_ms)?;
        validate_artifacts(
            std::slice::from_ref(&self.artifact),
            Review::Execution {
                trash: self.is_changed_copy_trash(),
            },
        )
    }

    /// Whether this moves one confirmed changed copy, Kitling's alone, to the Trash.
    #[must_use]
    pub fn is_changed_copy_trash(&self) -> bool {
        self.artifact.state == DeletionArtifactState::ConfirmedChanged
            && self.artifact.source_ids.is_empty()
            && self.artifact.installation_ids.len() == 1
    }
}

#[derive(Clone, Copy)]
enum Review {
    Preview,
    /// About to run: every artifact must be removable, and `trash` admits the confirmed
    /// changed copies that go to the Trash.
    Execution {
        trash: bool,
    },
}

fn validate_plan_identity(
    resource_id: &ResourceId,
    precondition: &Precondition,
    created_at_ms: i64,
) -> Result<(), ResourceDeletionPlanError> {
    if resource_id.as_str().is_empty() {
        return Err(ResourceDeletionPlanError::EmptyResourceId);
    }
    if created_at_ms < 0 {
        return Err(ResourceDeletionPlanError::CreatedInFuture);
    }
    // Deletion removes bytes, so the reviewed bundle must be pinned alongside the head.
    if precondition
        .bundle_digest()
        .is_none_or(|digest| digest.as_str().len() > MAX_DELETION_PRECONDITION_BYTES)
    {
        return Err(ResourceDeletionPlanError::InvalidBundleDigest);
    }
    Ok(())
}

fn validate_artifacts(
    artifacts: &[DeletionArtifactPlan],
    review: Review,
) -> Result<(), ResourceDeletionPlanError> {
    let mut artifact_ids = HashSet::with_capacity(artifacts.len());
    let mut installation_ids = HashSet::new();
    let mut source_ids = HashSet::new();
    for (index, artifact) in artifacts.iter().enumerate() {
        if !bounded_nonempty(&artifact.artifact_id, MAX_DELETION_ARTIFACT_ID_BYTES) {
            return Err(ResourceDeletionPlanError::InvalidArtifactId { index });
        }
        if !artifact_ids.insert(artifact.artifact_id.as_str()) {
            return Err(ResourceDeletionPlanError::DuplicateArtifactId(
                artifact.artifact_id.clone(),
            ));
        }
        if !bounded_nonempty(&artifact.display_path, MAX_DELETION_DISPLAY_PATH_BYTES) {
            return Err(ResourceDeletionPlanError::InvalidDisplayPath { index });
        }
        if artifact
            .expected_fingerprint
            .as_ref()
            .is_some_and(|fingerprint| fingerprint.len() > MAX_DELETION_FINGERPRINT_BYTES)
        {
            return Err(ResourceDeletionPlanError::FingerprintTooLong { index });
        }
        if artifact.installation_ids.is_empty() && artifact.source_ids.is_empty() {
            return Err(ResourceDeletionPlanError::MissingArtifactContributor { index });
        }
        if artifact.source_ids.len() != artifact.source_paths.len() {
            return Err(ResourceDeletionPlanError::MismatchedSourcePathCount { index });
        }
        if artifact.source_ids.len() != artifact.source_aliases.len() {
            return Err(ResourceDeletionPlanError::MismatchedSourceAliasCount { index });
        }
        for contributor_id in &artifact.installation_ids {
            if !bounded_nonempty(contributor_id, MAX_DELETION_ARTIFACT_ID_BYTES) {
                return Err(ResourceDeletionPlanError::InvalidContributorId { index });
            }
            if !installation_ids.insert(contributor_id.as_str()) {
                return Err(ResourceDeletionPlanError::DuplicateContributorId(
                    contributor_id.clone(),
                ));
            }
        }
        for contributor_id in &artifact.source_ids {
            if !bounded_nonempty(contributor_id, MAX_DELETION_ARTIFACT_ID_BYTES) {
                return Err(ResourceDeletionPlanError::InvalidContributorId { index });
            }
            if !source_ids.insert(contributor_id.as_str()) {
                return Err(ResourceDeletionPlanError::DuplicateContributorId(
                    contributor_id.clone(),
                ));
            }
        }
        for source_path in &artifact.source_paths {
            if !bounded_nonempty(source_path, MAX_DELETION_DISPLAY_PATH_BYTES) {
                return Err(ResourceDeletionPlanError::InvalidSourcePath { index });
            }
        }
        let fingerprinted = artifact
            .expected_fingerprint
            .as_deref()
            .is_some_and(|fingerprint| {
                bounded_nonempty(fingerprint, MAX_DELETION_FINGERPRINT_BYTES)
            });
        let execution = matches!(review, Review::Execution { .. });
        match artifact.state {
            DeletionArtifactState::Clean | DeletionArtifactState::ConfirmedChanged
                if !fingerprinted =>
            {
                return Err(ResourceDeletionPlanError::InvalidCleanFingerprint { index });
            }
            DeletionArtifactState::ConfirmedChanged
                if artifact.reason != Some(DeletionBlock::ChangedInHarness) =>
            {
                return Err(ResourceDeletionPlanError::InvalidConfirmation { index });
            }
            DeletionArtifactState::Modified if execution => {
                return Err(ResourceDeletionPlanError::ModifiedArtifact { index });
            }
            DeletionArtifactState::ConfirmedChanged
                if matches!(review, Review::Execution { trash: false }) =>
            {
                return Err(ResourceDeletionPlanError::ModifiedArtifact { index });
            }
            DeletionArtifactState::Blocked if execution => {
                return Err(ResourceDeletionPlanError::BlockedArtifact { index });
            }
            DeletionArtifactState::Clean
            | DeletionArtifactState::Missing
            | DeletionArtifactState::Modified
            | DeletionArtifactState::ConfirmedChanged
            | DeletionArtifactState::Blocked => {}
        }
    }
    Ok(())
}

fn validate_plan_age(
    created_at_ms: i64,
    now_ms: i64,
    max_age_ms: u64,
) -> Result<(), ResourceDeletionPlanError> {
    if max_age_ms > MAX_DELETION_PLAN_AGE_MS {
        return Err(ResourceDeletionPlanError::MaxAgeExceedsLimit {
            actual_ms: max_age_ms,
            limit_ms: MAX_DELETION_PLAN_AGE_MS,
        });
    }
    if created_at_ms < 0 || created_at_ms > now_ms {
        return Err(ResourceDeletionPlanError::CreatedInFuture);
    }
    let age_ms = u64::try_from(now_ms - created_at_ms)
        .map_err(|_| ResourceDeletionPlanError::CreatedInFuture)?;
    if age_ms > max_age_ms {
        return Err(ResourceDeletionPlanError::Expired { age_ms, max_age_ms });
    }
    Ok(())
}

fn bounded_nonempty(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn executable_deletion_plan() -> ResourceDeletionPlan {
        ResourceDeletionPlan {
            resource_id: ResourceId::try_new("resource")
                .unwrap_or_else(|error| panic!("fixture id: {error}")),
            precondition: Precondition::HeadAndBundle {
                head: domain::identifiers::RevisionId::try_new("head")
                    .unwrap_or_else(|error| panic!("fixture head: {error}")),
                bundle_digest: domain::identifiers::BundleDigest::try_new("digest")
                    .unwrap_or_else(|error| panic!("fixture digest: {error}")),
            },
            artifacts: vec![DeletionArtifactPlan {
                artifact_id: "artifact".into(),
                display_path: "~/.agents/skills/resource".into(),
                harnesses: vec![HarnessId::Codex],
                scopes: vec![Scope::User],
                installation_ids: vec!["installation".into()],
                source_ids: Vec::new(),
                source_paths: Vec::new(),
                source_aliases: Vec::new(),
                project_ids: Vec::new(),
                state: DeletionArtifactState::Clean,
                reason: None,
                expected_fingerprint: Some("fingerprint".into()),
            }],
            linked_aliases: Vec::new(),
            links: Vec::new(),
            plugin_loads: Vec::new(),
            created_at_ms: 1_000,
        }
    }

    #[test]
    fn deletion_plan_validation_enforces_identity_state_and_freshness() {
        let plan = executable_deletion_plan();
        assert_eq!(plan.validate(1_100, 200), Ok(()));

        let mut duplicate = plan.clone();
        duplicate.artifacts.push(duplicate.artifacts[0].clone());
        assert!(matches!(
            duplicate.validate(1_100, 200),
            Err(ResourceDeletionPlanError::DuplicateArtifactId(_))
        ));

        let mut missing_fingerprint = plan.clone();
        missing_fingerprint.artifacts[0].expected_fingerprint = None;
        assert_eq!(
            missing_fingerprint.validate(1_100, 200),
            Err(ResourceDeletionPlanError::InvalidCleanFingerprint { index: 0 })
        );

        let mut modified = plan.clone();
        modified.artifacts[0].state = DeletionArtifactState::Modified;
        assert_eq!(modified.validate_preview(), Ok(()));
        assert_eq!(
            modified.validate(1_100, 200),
            Err(ResourceDeletionPlanError::ModifiedArtifact { index: 0 })
        );

        assert_eq!(
            plan.validate(1_500, 200),
            Err(ResourceDeletionPlanError::Expired {
                age_ms: 500,
                max_age_ms: 200,
            })
        );
        assert_eq!(
            plan.validate(900, 200),
            Err(ResourceDeletionPlanError::CreatedInFuture)
        );
        assert!(matches!(
            plan.validate(1_100, MAX_DELETION_PLAN_AGE_MS + 1),
            Err(ResourceDeletionPlanError::MaxAgeExceedsLimit { .. })
        ));
    }

    #[test]
    fn availability_removal_selects_one_complete_physical_group() {
        let plan = executable_deletion_plan();
        let removal = plan
            .availability_removal("artifact")
            .unwrap_or_else(|| panic!("artifact availability removal missing"));
        assert_eq!(removal.artifact.harnesses, vec![HarnessId::Codex]);
        assert_eq!(removal.validate(1_100, 200), Ok(()));

        let mut missing_contributor = removal;
        missing_contributor.artifact.installation_ids.clear();
        assert_eq!(
            missing_contributor.validate(1_100, 200),
            Err(ResourceDeletionPlanError::MissingArtifactContributor { index: 0 })
        );
    }

    #[test]
    fn receipt_removal_takes_a_sole_copy_or_a_link_never_the_copy_a_link_points_at() {
        let mut plan = executable_deletion_plan();
        plan.artifacts[0].installation_ids = vec!["alias".into(), "owner".into()];
        plan.artifacts[0].harnesses = vec![HarnessId::ClaudeCode, HarnessId::Codex];
        let mut link = plan.artifacts[0].clone();
        link.artifact_id = "link".into();
        link.display_path = "~/.claude/skills/resource".into();
        link.harnesses = vec![HarnessId::ClaudeCode];
        link.installation_ids = vec!["alias".into()];
        plan.linked_aliases.push(link);

        assert!(
            plan.receipt_removal("owner").is_none(),
            "the link would break"
        );
        let removal = plan
            .receipt_removal("alias")
            .unwrap_or_else(|| panic!("the link is removable on its own"));
        assert_eq!(removal.artifact.artifact_id, "link");
        assert!(removal.is_executable());

        plan.linked_aliases[0].state = DeletionArtifactState::Modified;
        assert!(
            !plan
                .receipt_removal("alias")
                .is_some_and(|removal| removal.is_executable()),
            "a changed link is never removed"
        );

        let mut shared = executable_deletion_plan();
        shared.artifacts[0].source_ids = vec!["source".into()];
        shared.artifacts[0].source_paths = vec!["/native".into()];
        shared.artifacts[0].source_aliases = vec![false];
        assert!(shared.receipt_removal("installation").is_none());
    }

    #[test]
    fn confirming_admits_changed_copies_only_for_the_whole_deletion() {
        let mut plan = executable_deletion_plan();
        plan.artifacts[0].state = DeletionArtifactState::Modified;
        plan.artifacts[0].reason = Some(DeletionBlock::ChangedInHarness);
        let mut blocked = plan.artifacts[0].clone();
        blocked.artifact_id = "blocked".into();
        blocked.installation_ids = vec!["blocked".into()];
        blocked.state = DeletionArtifactState::Blocked;
        blocked.reason = Some(DeletionBlock::CantInspect);
        plan.artifacts.push(blocked);
        assert_eq!(
            plan.validate(1_100, 200),
            Err(ResourceDeletionPlanError::ModifiedArtifact { index: 0 }),
            "an unconfirmed changed copy stops the deletion"
        );

        plan.confirm_changed_copies();
        assert_eq!(
            plan.artifacts[0].state,
            DeletionArtifactState::ConfirmedChanged
        );
        assert_eq!(plan.artifacts[1].state, DeletionArtifactState::Blocked);
        assert_eq!(
            plan.validate(1_100, 200),
            Err(ResourceDeletionPlanError::BlockedArtifact { index: 1 }),
            "a blocked copy stays blocked"
        );
        assert_eq!(
            plan.availability_removal("artifact")
                .map(|removal| removal.validate(1_100, 200)),
            Some(Ok(())),
            "the one confirmed changed copy may go to the Trash on its own (app only)"
        );

        plan.artifacts.pop();
        assert_eq!(plan.validate(1_100, 200), Ok(()));
        assert!(plan.is_executable());

        plan.artifacts[0].expected_fingerprint = None;
        assert_eq!(
            plan.validate(1_100, 200),
            Err(ResourceDeletionPlanError::InvalidCleanFingerprint { index: 0 }),
            "the Trash move is checked against the recorded bytes"
        );
    }
}
