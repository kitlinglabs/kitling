//! Coherent execution Interfaces for one local Library.

use domain::{
    draft::ResourceDraft,
    harness::HarnessId,
    identifiers::{DraftId, ResourceId},
    lineage::Precondition,
    revision::ResourceRevision,
};

use crate::{
    ids::LibraryId,
    insights::{activity::ResourceActivityReadModel, deletion::ResourceDeletionPlan},
    library_runtime::SourceRefreshRequest,
    mutations::MutationOutcome,
    operation::OperationContext,
    queries::ResourcePageRequest,
    read_models::{LibraryStatusReadModel, ResourceDetail, ResourcePage, SourceRefreshResult},
    recovery::RecoveryInspection,
    target_application::{TargetArtifactPreview, TargetInstallPlan},
    usage::ActivityScanRequest,
};
use domain::draft::ResourceDraftWriteOutcome;

pub enum OperationResult<T> {
    Completed(T),
    Cancelled,
}

pub struct SourceRefreshOutcome {
    pub read_model: LibraryStatusReadModel,
    pub result: SourceRefreshResult,
}

pub struct ActivityObservationOutcome {
    pub read_model: LibraryStatusReadModel,
    /// Number of newly recorded idempotent events.
    pub events_recorded: usize,
    pub state_changed: bool,
    pub pending_sources: Vec<crate::usage::UsageSourceChange>,
}

pub struct MutationExecution {
    pub read_model: LibraryStatusReadModel,
    pub outcome: MutationOutcome,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactPreviewInput {
    pub resource_id: ResourceId,
    pub target_id: String,
    pub expected_target_root: String,
    pub precondition: Precondition,
    pub offset: usize,
    pub limit: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetInstallPlanInput {
    pub resource_id: ResourceId,
    pub target_id: String,
    pub expected_target_root: String,
    pub precondition: Precondition,
    pub targets: Option<std::sync::Arc<[domain::installation::HarnessTarget]>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDeletionInput {
    pub resource_id: ResourceId,
    pub precondition: Precondition,
}

pub struct DraftClearOutcome {
    pub draft_id: DraftId,
    pub removed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedInstallPlanInput {
    pub resource_id: ResourceId,
    pub owner_target_id: String,
    pub alias_target_id: String,
    pub precondition: Precondition,
}

pub trait LibraryBackend: Send {
    type Error: std::error::Error + Send + Sync + 'static;

    fn refresh(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    /// Reads the compact read model without any durable write: no operation-ledger entry,
    /// recovery resolution, or repair. Status queries use this so observing a Library never
    /// changes it.
    fn read_status(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    fn observe_sources(
        &mut self,
        library: &LibraryId,
        request: &SourceRefreshRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<SourceRefreshOutcome>, Self::Error>;

    fn observe_plugins(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<bool>, Self::Error>;

    fn adopt_harness_plugins(
        &mut self,
        library: &LibraryId,
        update: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::plugin_provision::PluginAdoptionPass>, Self::Error>;

    fn observe_activity(
        &mut self,
        library: &LibraryId,
        request: &ActivityScanRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ActivityObservationOutcome>, Self::Error>;

    fn read_resource_activity(
        &mut self,
        library: &LibraryId,
        request: &crate::insights::activity::ResourceActivityRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceActivityReadModel>, Self::Error>;

    fn read_usage_evidence(
        &mut self,
        library: &LibraryId,
        request: &crate::insights::usage_overview::UsageOverviewRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::insights::usage_overview::UsageEvidenceSet>, Self::Error>;

    fn read_eval_runs(
        &mut self,
        library: &LibraryId,
        resource_id: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::EvalRunRecord>>, Self::Error>;

    fn read_eval_latest_results(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::LatestEvalResults>, Self::Error>;

    fn read_eval_stored_results(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::LatestEvalArm>>, Self::Error>;

    fn read_eval_skills(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::EvalSkill>>, Self::Error>;

    fn read_eval_revision(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::EvalRevision>, Self::Error>;

    fn read_eval_incoming(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<crate::eval_records::EvalIncoming>>, Self::Error>;

    fn set_eval_checks(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        checks: &crate::eval_records::EvalChecks,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn begin_eval_run(
        &mut self,
        library: &LibraryId,
        begin: &crate::eval_records::EvalRunBegin,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn record_eval_trial(
        &mut self,
        library: &LibraryId,
        trial: &crate::eval_records::EvalTrialWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn finish_eval_run(
        &mut self,
        library: &LibraryId,
        end: &crate::eval_records::EvalRunEnd,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn interrupt_eval_runs(
        &mut self,
        library: &LibraryId,
        runs: &[domain::eval_run::EvalRunId],
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    fn read_agent_eval_spend(
        &mut self,
        library: &LibraryId,
        day: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::AgentEvalSpend>, Self::Error>;

    fn record_agent_eval_spend(
        &mut self,
        library: &LibraryId,
        entry: &crate::eval_records::AgentEvalSpendEntry,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn read_eval_trial_stats(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_estimate::TrialStats>, Self::Error>;

    fn read_recent_loads(
        &mut self,
        library: &LibraryId,
        now_ms: i64,
        operation: &OperationContext,
    ) -> Result<
        OperationResult<
            std::collections::BTreeMap<
                domain::identifiers::ResourceId,
                crate::eval_overview::RecentLoads,
            >,
        >,
        Self::Error,
    >;

    fn read_most_used_harness(
        &mut self,
        library: &LibraryId,
        since_ms: i64,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<domain::harness::HarnessId>>, Self::Error>;

    fn read_eval_transcript(
        &mut self,
        library: &LibraryId,
        trial: &crate::eval_records::TrialAddress,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<Vec<u8>>>, Self::Error>;

    fn clear_eval_results(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    fn read_resource_ids(
        &mut self,
        after: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceId>>, Self::Error>;

    fn read_resource_page(
        &mut self,
        library: &LibraryId,
        request: &ResourcePageRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourcePage>, Self::Error>;

    fn read_resource(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        review_plugin_copies: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, Self::Error>;

    /// [`Self::read_resource`] for a delivery pass, with the Targets it already discovered.
    fn read_resource_for_delivery(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        targets: &[domain::installation::HarnessTarget],
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, Self::Error> {
        let _ = targets;
        self.read_resource(library, resource_id, false, operation)
    }

    fn read_resource_revisions(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        limit: usize,
        include_unpublished: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceRevision>>, Self::Error>;

    fn read_revision_files(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::read_models::RevisionFiles>, Self::Error>;

    fn read_revision_changes(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::revision_changes::RevisionChanges>, Self::Error>;

    fn resolve_resource(
        &mut self,
        selector: &crate::queries::ResourceSelector,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::read_models::ResourceResolution>, Self::Error>;

    fn read_resource_drafts(
        &mut self,
        resource_id: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceDraft>>, Self::Error>;

    fn read_resource_draft(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<ResourceDraft>>, Self::Error>;

    fn persist_resource_draft(
        &mut self,
        library: &LibraryId,
        draft: &ResourceDraft,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDraftWriteOutcome>, Self::Error>;

    fn clear_resource_draft(
        &mut self,
        library: &LibraryId,
        draft_id: &DraftId,
        operation: &OperationContext,
    ) -> Result<OperationResult<DraftClearOutcome>, Self::Error>;

    fn read_target_artifact_preview(
        &mut self,
        library: &LibraryId,
        request: &TargetArtifactPreviewInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<TargetArtifactPreview>, Self::Error>;

    fn prepare_install_plan(
        &mut self,
        library: &LibraryId,
        request: &TargetInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<TargetInstallPlan>, Self::Error>;

    fn prepare_linked_install_plan(
        &mut self,
        library: &LibraryId,
        request: &LinkedInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<domain::installation::LinkedInstallGroupPlan>, Self::Error>;

    fn prepare_resource_deletion(
        &mut self,
        library: &LibraryId,
        request: &ResourceDeletionInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDeletionPlan>, Self::Error>;

    fn probe_harness_runtime(
        &mut self,
        library: &LibraryId,
        harness: HarnessId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    /// Inspects one durable operation and its target/receipt evidence.
    fn inspect_recovery(
        &mut self,
        library: &LibraryId,
        operation_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<RecoveryInspection>, Self::Error>;

    fn read_project_trust(
        &mut self,
        library: &LibraryId,
        project_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::project_trust::ProjectTrustSummary>, Self::Error>;

    fn preview_install(
        &mut self,
        library: &LibraryId,
        source: &crate::install_preview::InstallSource,
        project_id: Option<&str>,
        operation: &OperationContext,
    ) -> Result<
        OperationResult<
            Result<crate::install_preview::InstallPreview, crate::install_preview::InstallRefusal>,
        >,
        Self::Error,
    >;

    fn read_approval_review(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::install_preview::ApprovalReview>, Self::Error>;

    fn read_waiting_approvals(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::install_preview::WaitingApprovals>, Self::Error>;

    fn read_numbered_copies(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::read_models::NumberedCopy>>, Self::Error>;

    fn resolve_numbered_copies(
        &mut self,
        library: &LibraryId,
        remove: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    fn read_upstream(
        &mut self,
        library: &LibraryId,
        query: &crate::upstream::UpstreamQuery,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::upstream::UpstreamAnswer>, Self::Error>;

    /// Records one machine-local update check row (never authority).
    fn record_update_check(
        &mut self,
        library: &LibraryId,
        source_id: &domain::identifiers::UpstreamSourceId,
        write: &crate::upstream::UpdateCheckWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records one machine-local marketplace follow row (never authority).
    fn record_marketplace_follow(
        &mut self,
        library: &LibraryId,
        write: &crate::marketplace_follow::MarketplaceFollowWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records or forgets one machine-local publication row (never authority).
    fn record_publication(
        &mut self,
        library: &LibraryId,
        write: &crate::publication::PublicationWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    fn mutate(
        &mut self,
        library: &LibraryId,
        mutation: &crate::mutations::LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, Self::Error>;
}
