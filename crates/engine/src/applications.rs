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

/// The typed completion state shared by every Library execution Interface.
pub enum OperationResult<T> {
    /// The capability completed and returned its owned result.
    Completed(T),
    /// The capability stopped at an interruptible operation boundary.
    Cancelled,
}

/// The result of a source observation owned by the source-observation Module.
pub struct SourceRefreshOutcome {
    /// The compact model after observation.
    pub read_model: LibraryStatusReadModel,
    /// Bounded source evidence for review and watcher-root reconciliation.
    pub result: SourceRefreshResult,
}

/// The result of an activity observation owned by the activity Module.
pub struct ActivityObservationOutcome {
    /// The compact model after activity insertion.
    pub read_model: LibraryStatusReadModel,
    /// Number of newly recorded idempotent events.
    pub events_recorded: usize,
    /// Whether persisted observations or source checkpoints changed.
    pub state_changed: bool,
    /// Source changes whose bounded work should resume in the background.
    pub pending_sources: Vec<crate::usage::UsageSourceChange>,
}

/// The committed result of a serialized mutation owned by the mutation Module.
pub struct MutationExecution {
    /// The compact model after the commit.
    pub read_model: LibraryStatusReadModel,
    /// The identity of the committed mutation.
    pub outcome: MutationOutcome,
}

/// The identity inputs required to prepare a bounded Target artifact preview.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetArtifactPreviewInput {
    /// Resource identity selected by the caller.
    pub resource_id: ResourceId,
    /// Target identity selected by the caller.
    pub target_id: String,
    /// Target root observed by the caller.
    pub expected_target_root: String,
    /// Resource head and canonical bundle observed by the caller.
    pub precondition: Precondition,
    /// Number of artifact files to skip.
    pub offset: usize,
    /// Maximum number of artifact files to return.
    pub limit: usize,
}

/// The identity inputs required to prepare a Target installation plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetInstallPlanInput {
    /// Resource identity selected by the caller.
    pub resource_id: ResourceId,
    /// Target identity selected by the caller.
    pub target_id: String,
    /// Target root observed by the caller.
    pub expected_target_root: String,
    /// Resource head and canonical bundle observed by the caller.
    pub precondition: Precondition,
    /// The Targets the caller already discovered this step; `None` discovers them.
    pub targets: Option<std::sync::Arc<[domain::installation::HarnessTarget]>>,
}

/// The identity inputs required to prepare a Resource deletion plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceDeletionInput {
    /// Resource identity selected by the caller.
    pub resource_id: ResourceId,
    /// Resource head and canonical bundle observed by the caller.
    pub precondition: Precondition,
}

/// The typed result of clearing one local-only Resource draft.
pub struct DraftClearOutcome {
    /// Draft identity requested by the caller.
    pub draft_id: DraftId,
    /// Whether a persisted row was removed.
    pub removed: bool,
}

/// Revision captured before planning one compatible linked Harness group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkedInstallPlanInput {
    pub resource_id: ResourceId,
    pub owner_target_id: String,
    pub alias_target_id: String,
    /// Resource head and canonical bundle observed by the caller.
    pub precondition: Precondition,
}

/// Every Library capability the coordinator dispatches to the one production Adapter.
pub trait LibraryBackend: Send {
    /// The domain or persistence error returned by the Adapter.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Refreshes authoritative state and returns its compact read model.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when authoritative state cannot be read.
    fn refresh(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    /// Reads the compact read model without any durable write: no operation-ledger entry,
    /// recovery resolution, or repair. Status queries use this so observing a Library never
    /// changes it.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when authoritative state cannot be read.
    fn read_status(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    /// Observes Native sources without mutating canonical or Native files.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when source evidence cannot be observed.
    fn observe_sources(
        &mut self,
        library: &LibraryId,
        request: &SourceRefreshRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<SourceRefreshOutcome>, Self::Error>;

    /// Reads the active harnesses' plugin records and refreshes the plugin inventory delivery
    /// decisions consult. Returns whether Resources must reconcile again.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Library's Projects cannot be read.
    fn observe_plugins(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<bool>, Self::Error>;

    /// Brings in, as Library sources, the harness plugins the committed plugin inventory finds
    /// enabled at user scope from a git marketplace and not yet followed or declined, reading
    /// only the harness's own files (`crate::plugin_provision::PluginAdoptionPass`). With
    /// `update`, a source brought in from a harness takes the update that harness installed.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Library's sources or adoptions cannot be read.
    fn adopt_harness_plugins(
        &mut self,
        library: &LibraryId,
        update: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::plugin_provision::PluginAdoptionPass>, Self::Error>;

    /// Scans bounded Harness activity and records metadata-only observations.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when activity evidence cannot be recorded.
    fn observe_activity(
        &mut self,
        library: &LibraryId,
        request: &ActivityScanRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ActivityObservationOutcome>, Self::Error>;

    /// Reads one bounded Resource activity projection.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when activity history cannot be read.
    fn read_resource_activity(
        &mut self,
        library: &LibraryId,
        request: &crate::insights::activity::ResourceActivityRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceActivityReadModel>, Self::Error>;

    /// Reads the metadata-only evidence the Usage overview is classified from: per-Resource
    /// loads, deliveries and footprints, and per-harness sessions, support and coverage. The
    /// Adapter does not classify.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when activity history or Library metadata cannot be read.
    fn read_usage_evidence(
        &mut self,
        library: &LibraryId,
        request: &crate::insights::usage_overview::UsageOverviewRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::insights::usage_overview::UsageEvidenceSet>, Self::Error>;

    /// Reads at most `limit` eval runs, newest first, for `resource_id` or every Resource. The
    /// transcripts themselves stay on disk; only whether each is kept is read.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when eval history cannot be read.
    fn read_eval_runs(
        &mut self,
        library: &LibraryId,
        resource_id: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::EvalRunRecord>>, Self::Error>;

    /// Reads each skill's newest trials per (delivered files, harness, case, trial number),
    /// grouped by the run and arm that recorded them, and each skill's newest run.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when eval history cannot be read.
    fn read_eval_latest_results(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::LatestEvalResults>, Self::Error>;

    /// Reads one skill's newest trials per (delivered files, harness, case, trial number): the
    /// stored results a run's plan reuses.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when eval history cannot be read.
    fn read_eval_stored_results(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::LatestEvalArm>>, Self::Error>;

    /// Lists every skill, by name, each with whether its head Revision has `evals/` cases and
    /// whether it has runs.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Library cannot be read.
    fn read_eval_skills(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::eval_records::EvalSkill>>, Self::Error>;

    /// Reads one Revision of `resource_id` with its verified bytes.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error for an unknown Revision, one of another Resource, one without
    /// local bytes, or bytes that fail verification.
    fn read_eval_revision(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::EvalRevision>, Self::Error>;

    /// Reads `resource_id`'s waiting update, when it follows a source and one waits.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the source or its baseline files cannot be read.
    fn read_eval_incoming(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<crate::eval_records::EvalIncoming>>, Self::Error>;

    /// Records the user's checks for `resource_id`.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the choices cannot be written.
    fn set_eval_checks(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        checks: &crate::eval_records::EvalChecks,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records a run as it starts: `running`, with the trials it plans.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the run cannot be written, such as an id already used.
    fn begin_eval_run(
        &mut self,
        library: &LibraryId,
        begin: &crate::eval_records::EvalRunBegin,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records one finished trial of a running run and its bounded transcript, releasing the
    /// transcripts of that cell's older runs and pruning the oldest past
    /// [`crate::eval_records::MAX_EVAL_TRANSCRIPT_BYTES`].
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the trial or its transcript cannot be written, its run
    /// isn't running, or the run already holds
    /// [`crate::eval_records::MAX_TRIALS_PER_RUN`] trials.
    fn record_eval_trial(
        &mut self,
        library: &LibraryId,
        trial: &crate::eval_records::EvalTrialWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records how a running run ended; a run that recorded no trial is removed.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the end cannot be written, its run isn't running, or it
    /// ends before it started.
    fn finish_eval_run(
        &mut self,
        library: &LibraryId,
        end: &crate::eval_records::EvalRunEnd,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Marks each of `runs` still `running` as `interrupted`, returning how many; one that
    /// recorded no trial is removed instead.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the runs cannot be written.
    fn interrupt_eval_runs(
        &mut self,
        library: &LibraryId,
        runs: &[domain::eval_run::EvalRunId],
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    /// What agent-started eval runs spent on `day` (`YYYY-MM-DD`), all agents together.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the ledger cannot be read.
    fn read_agent_eval_spend(
        &mut self,
        library: &LibraryId,
        day: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_records::AgentEvalSpend>, Self::Error>;

    /// Records one agent-started run's spend so far on one day, replacing its earlier entry.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the entry is invalid or cannot be written.
    fn record_agent_eval_spend(
        &mut self,
        library: &LibraryId,
        entry: &crate::eval_records::AgentEvalSpendEntry,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Every skill's measured trials, infrastructure failures left out, grouped by harness,
    /// model and kind of trial.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the trials cannot be read.
    fn read_eval_trial_stats(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::eval_estimate::TrialStats>, Self::Error>;

    /// How many times each Resource was seen loaded in the 7 and the 30 days up to `now_ms`;
    /// a Resource with no load in the 30 days is left out.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when activity cannot be read.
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

    /// The harness with the most top-level sessions started at or after `since_ms`; ties go to
    /// the one with the latest session; `None` when Usage recorded none.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when Usage sessions cannot be read.
    fn read_most_used_harness(
        &mut self,
        library: &LibraryId,
        since_ms: i64,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<domain::harness::HarnessId>>, Self::Error>;

    /// One trial's kept transcript, or `None` when the Library no longer keeps it.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the transcript cannot be read.
    fn read_eval_transcript(
        &mut self,
        library: &LibraryId,
        trial: &crate::eval_records::TrialAddress,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<Vec<u8>>>, Self::Error>;

    /// Deletes every eval run and transcript, returning how many runs were removed.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when eval history cannot be deleted.
    fn clear_eval_results(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    /// Returns at most `limit` IDs in ascending binary order, strictly after the cursor.
    /// No Resource contents or display summaries are loaded.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the metadata index cannot be read.
    fn read_resource_ids(
        &mut self,
        after: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceId>>, Self::Error>;

    /// Reads one bounded Resource page.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the indexed page cannot be read.
    fn read_resource_page(
        &mut self,
        library: &LibraryId,
        request: &ResourcePageRequest,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourcePage>, Self::Error>;

    /// Hydrates one verified Resource detail.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Resource or its canonical bytes cannot be read.
    fn read_resource(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        review_plugin_copies: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDetail>, Self::Error>;

    /// Reads bounded immutable Resource revision metadata, newest first: published revisions,
    /// and unpublished attempts too (each marked) when `include_unpublished` is set.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when revision metadata cannot be read.
    fn read_resource_revisions(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        limit: usize,
        include_unpublished: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceRevision>>, Self::Error>;

    /// Reads the verified files of one revision of one Resource.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the revision is unknown, belongs to another Resource, has
    /// no local content, or its pinned bytes cannot be verified.
    fn read_revision_files(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::read_models::RevisionFiles>, Self::Error>;

    /// Reads what one revision of one Resource changed from the revision before it.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the revision is unknown, belongs to another Resource, or
    /// either side's pinned bytes cannot be read and verified.
    fn read_revision_changes(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::revision_changes::RevisionChanges>, Self::Error>;

    /// Resolves a kind plus id, slug, or name to one Resource and its head.
    ///
    /// Ambiguous candidates are bounded by [`crate::queries::MAX_RESOLUTION_CANDIDATES`].
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the metadata index cannot be read.
    fn resolve_resource(
        &mut self,
        selector: &crate::queries::ResourceSelector,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::read_models::ResourceResolution>, Self::Error>;

    /// Lists recoverable drafts newest first, optionally for one Resource.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when draft state cannot be read.
    fn read_resource_drafts(
        &mut self,
        resource_id: Option<&ResourceId>,
        limit: usize,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<ResourceDraft>>, Self::Error>;

    /// Reads the newest recoverable draft for one Resource.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when draft state cannot be read.
    fn read_resource_draft(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Option<ResourceDraft>>, Self::Error>;

    /// Persists one draft using its monotonic generation gate.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when draft state cannot be persisted.
    fn persist_resource_draft(
        &mut self,
        library: &LibraryId,
        draft: &ResourceDraft,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDraftWriteOutcome>, Self::Error>;

    /// Clears one draft idempotently.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when draft state cannot be cleared.
    fn clear_resource_draft(
        &mut self,
        library: &LibraryId,
        draft_id: &DraftId,
        operation: &OperationContext,
    ) -> Result<OperationResult<DraftClearOutcome>, Self::Error>;

    /// Builds a bounded Target artifact Files projection.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when Target evidence cannot be prepared.
    fn read_target_artifact_preview(
        &mut self,
        library: &LibraryId,
        request: &TargetArtifactPreviewInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<TargetArtifactPreview>, Self::Error>;

    /// Prepares a wire-compatible Target installation plan.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the installation plan cannot be prepared.
    fn prepare_install_plan(
        &mut self,
        library: &LibraryId,
        request: &TargetInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<TargetInstallPlan>, Self::Error>;

    /// Prepares a regular owner and every alias before native publication.
    ///
    /// # Errors
    ///
    /// Returns an Adapter error when the group cannot be reviewed safely.
    fn prepare_linked_install_plan(
        &mut self,
        library: &LibraryId,
        request: &LinkedInstallPlanInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<domain::installation::LinkedInstallGroupPlan>, Self::Error>;

    /// Builds a read-only Resource and Native artifact deletion plan.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when deletion evidence cannot be prepared.
    fn prepare_resource_deletion(
        &mut self,
        library: &LibraryId,
        request: &ResourceDeletionInput,
        operation: &OperationContext,
    ) -> Result<OperationResult<ResourceDeletionPlan>, Self::Error>;

    /// Probes one Harness and republishes the compact Library model.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when runtime evidence or the Library model cannot be read.
    fn probe_harness_runtime(
        &mut self,
        library: &LibraryId,
        harness: HarnessId,
        operation: &OperationContext,
    ) -> Result<OperationResult<LibraryStatusReadModel>, Self::Error>;

    /// Inspects one durable operation and its target/receipt evidence.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when recovery evidence cannot be read.
    fn inspect_recovery(
        &mut self,
        library: &LibraryId,
        operation_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<RecoveryInspection>, Self::Error>;

    /// Summarises what one Project's harness folders hold against its trust record.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Project is unknown or its trust cannot be read.
    fn read_project_trust(
        &mut self,
        library: &LibraryId,
        project_id: &str,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::project_trust::ProjectTrustSummary>, Self::Error>;

    /// Reads what installing from `source` into `project_id` (user scope when `None`) would do:
    /// files, that scope's Targets, trust flags, decisions.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the source cannot be read within the bundle limits, or
    /// the Project is not registered or not trusted.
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

    /// Reads the files of one Resource that wait for the user's approval.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Resource or its approvals cannot be read.
    fn read_approval_review(
        &mut self,
        library: &LibraryId,
        resource_id: &ResourceId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::install_preview::ApprovalReview>, Self::Error>;

    /// Reads every Resource whose current files wait for the user's approval.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Resources or their approvals cannot be read.
    fn read_waiting_approvals(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::install_preview::WaitingApprovals>, Self::Error>;

    /// Reads the copies an older Kitling made by mistake (byte-equal `<slug>-<n>` folders
    /// beside a Skill's own folder), or none once the person decided on them.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Resources or their history cannot be read.
    fn read_numbered_copies(
        &mut self,
        library: &LibraryId,
        operation: &OperationContext,
    ) -> Result<OperationResult<Vec<crate::read_models::NumberedCopy>>, Self::Error>;

    /// Removes the copies [`Self::read_numbered_copies`] lists when `remove` (each only while
    /// still exactly what the Library knows), else keeps them, and records the decision.
    /// Returns how many copies were removed.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when a removal or the decision cannot be written.
    fn resolve_numbered_copies(
        &mut self,
        library: &LibraryId,
        remove: bool,
        operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error>;

    /// Reads upstream sources, or what installing or resolving a snapshot would do.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when a source, its baseline, or the snapshot cannot be read.
    fn read_upstream(
        &mut self,
        library: &LibraryId,
        query: &crate::upstream::UpstreamQuery,
        operation: &OperationContext,
    ) -> Result<OperationResult<crate::upstream::UpstreamAnswer>, Self::Error>;

    /// Records one machine-local update check row (never authority).
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the source is unknown or the row cannot be written.
    fn record_update_check(
        &mut self,
        library: &LibraryId,
        source_id: &domain::identifiers::UpstreamSourceId,
        write: &crate::upstream::UpdateCheckWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records one machine-local marketplace follow row (never authority).
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the row cannot be written.
    fn record_marketplace_follow(
        &mut self,
        library: &LibraryId,
        write: &crate::marketplace_follow::MarketplaceFollowWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Records or forgets one machine-local publication row (never authority).
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the Skill is unknown or the row cannot be written.
    fn record_publication(
        &mut self,
        library: &LibraryId,
        write: &crate::publication::PublicationWrite,
        operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error>;

    /// Applies one typed mutation and returns its compact post-commit state.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error when the mutation cannot be committed.
    fn mutate(
        &mut self,
        library: &LibraryId,
        mutation: &crate::mutations::LibraryMutation,
        operation: &OperationContext,
    ) -> Result<OperationResult<MutationExecution>, Self::Error>;
}
