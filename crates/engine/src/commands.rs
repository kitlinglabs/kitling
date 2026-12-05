//! Typed application commands, their results, and use-case dispatch.
//!
//! # The command table
//!
//! Every coordinator command is declared once, in the [`library_commands!`] table below. One row
//! generates the [`LibraryCommand`] variant (with its leading `generation` field), the matching
//! [`OperationKind`], its execution class (interactive read, serialized write, or maintenance),
//! and the result family the coordinator requires the Adapter to return. The `results` section
//! generates both the public [`CommandResult`] and the Adapter-facing [`ExecutionResult`],
//! together with the rules that stamp and publish read models.
//!
//! # How to add a command
//!
//! 1. Add one row to the `commands` section of the table: `Name { fields } => Class, Result;`.
//!    If none of the existing result families fits, add one row to the `results` section too
//!    (mark a `LibraryStatusReadModel` field with `publishes field` so the coordinator republishes
//!    it, or a `ResourcePage` field with `stamps field`).
//! 2. Add one arm to [`execute_application`] that calls the capability and maps its value into the
//!    result family.
//! 3. If the work needs a new Adapter capability, add the method to
//!    [`crate::applications::LibraryBackend`].
//!
//! Nothing else changes: descriptors, kinds, result validation, and publication are generated.

use domain::{
    draft::{ResourceDraft, ResourceDraftWriteOutcome},
    harness::HarnessId,
    identifiers::{DraftId, ResourceId, RevisionId},
    installation::LinkedInstallGroupPlan,
    lineage::Precondition,
    revision::ResourceRevision,
};

use crate::{
    applications::{
        LibraryBackend, LinkedInstallPlanInput, MutationExecution, OperationResult,
        ResourceDeletionInput, TargetArtifactPreviewInput, TargetInstallPlanInput,
    },
    ids::{Generation, LibraryId},
    insights::{
        activity::{
            MAX_ACTIVITY_OBSERVATIONS_PER_SCAN, ResourceActivityReadModel, ResourceActivityRequest,
        },
        deletion::ResourceDeletionPlan,
        usage_overview::{UsageOverview, UsageOverviewRequest, build_overview},
    },
    library_runtime::{MAX_RESOURCE_REVISION_PAGE_SIZE, SourceRefreshRequest},
    mutations::{LibraryMutation, MutationOutcome},
    operation::OperationContext,
    queries::{
        MAX_RESOLUTION_CANDIDATES, MAX_RESOURCE_DRAFT_PAGE_SIZE, MAX_RESOURCE_PAGE_SIZE,
        ResourcePageRequest, ResourceSelector,
    },
    read_models::{
        LibraryStatusReadModel, ResourceDetail, ResourcePage, ResourceResolution, RevisionFiles,
        SourceRefreshResult,
    },
    recovery::RecoveryInspection,
    target_application::{TargetArtifactPreview, TargetInstallPlan},
    usage::{ActivityScanRequest, UsageSourceChange},
};

/// Where an admitted operation runs and how it is ordered against other work.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OperationExecutionClass {
    InteractiveRead,
    SerializedWrite,
    Maintenance,
}

/// Library identity and generation applied to results before they are published.
pub(crate) struct PublicationStamp<'a> {
    pub(crate) library_id: &'a LibraryId,
    pub(crate) generation: Generation,
    pub(crate) active_operation_count: usize,
}

impl PublicationStamp<'_> {
    fn read_model(&self, read_model: &mut LibraryStatusReadModel) {
        read_model.library_id = self.library_id.clone();
        read_model.generation = self.generation;
        read_model.active_operation_count = self.active_operation_count;
    }

    fn page(&self, page: &mut ResourcePage) {
        page.library_id = self.library_id.clone();
        page.generation = self.generation;
    }
}

/// Generates the command, kind, and result enums plus their descriptor mappings.
macro_rules! library_commands {
    (@published) => { None };
    (@published $field:ident) => { Some($field) };
    (
        commands {
            $(
                $(#[$command_meta:meta])*
                $command:ident { $($command_field:ident : $command_type:ty),* $(,)? }
                    => $class:ident, $expected:ident;
            )*
        }
        results {
            $(
                $(#[$result_meta:meta])*
                $result:ident { $($result_field:ident : $result_type:ty),* $(,)? }
                    $(publishes $published:ident)? $(stamps $stamped:ident)?;
            )*
        }
    ) => {
        /// Commands submitted to a library coordinator.
        ///
        /// Every variant carries the `generation` observed by the caller.
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum LibraryCommand {
            $(
                $(#[$command_meta])*
                $command { generation: Generation, $($command_field: $command_type),* },
            )*
        }

        /// The kind of work represented by an operation record: one per [`LibraryCommand`].
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum OperationKind {
            $(
                $(#[$command_meta])*
                $command,
            )*
        }

        impl OperationKind {
            /// Every kind, in the command table's order.
            pub const ALL: &[Self] = &[$(Self::$command,)*];

            pub(crate) const fn execution_class(self) -> OperationExecutionClass {
                match self {
                    $(Self::$command => OperationExecutionClass::$class,)*
                }
            }
        }

        impl LibraryCommand {
            /// Returns the generation and lifecycle kind for this executable use case.
            #[must_use]
            pub const fn execution_descriptor(&self) -> (Generation, OperationKind) {
                match self {
                    $(Self::$command { generation, .. } => (*generation, OperationKind::$command),)*
                }
            }

            pub(crate) const fn expected_execution_result_kind(&self) -> ExecutionResultKind {
                match self {
                    $(Self::$command { .. } => ExecutionResultKind::$expected,)*
                }
            }
        }

        /// The result family a command must produce.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(crate) enum ExecutionResultKind {
            $($result,)*
        }

        /// Result produced by an executable library command.
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum CommandResult {
            $(
                $(#[$result_meta])*
                $result { $($result_field: $result_type),* },
            )*
            /// The backend acknowledged cancellation before completion.
            Cancelled,
            /// Work completed but its result was superseded by a newer generation.
            Stale,
        }

        impl CommandResult {
            /// Returns the compact read model this result republishes, if any.
            pub(crate) const fn published_read_model(&self) -> Option<&LibraryStatusReadModel> {
                match self {
                    $(Self::$result { $($published,)? .. } => library_commands!(@published $($published)?),)*
                    Self::Cancelled | Self::Stale => None,
                }
            }
        }

        /// Result produced by executing one application use case before coordinator publication.
        #[doc(hidden)]
        pub enum ExecutionResult {
            $(
                $(#[$result_meta])*
                $result { $($result_field: $result_type),* },
            )*
            /// The capability stopped at an interruptible boundary.
            Cancelled,
        }

        impl ExecutionResult {
            pub(crate) const fn is_cancelled(&self) -> bool {
                matches!(self, Self::Cancelled)
            }

            /// Returns whether this result belongs to the family the command requires.
            pub(crate) fn satisfies(&self, expected: ExecutionResultKind) -> bool {
                match self {
                    $(Self::$result { .. } => ExecutionResultKind::$result == expected,)*
                    Self::Cancelled => true,
                }
            }

            pub(crate) fn into_command_result(
                self,
                stamp: &PublicationStamp<'_>,
            ) -> CommandResult {
                match self {
                    $(
                        Self::$result { $($result_field),* } => {
                            $(let mut $published = $published; stamp.read_model(&mut $published);)?
                            $(let mut $stamped = $stamped; stamp.page(&mut $stamped);)?
                            CommandResult::$result { $($result_field),* }
                        }
                    )*
                    Self::Cancelled => CommandResult::Cancelled,
                }
            }
        }
    };
}

library_commands! {
    commands {
        /// Refreshes the library and publishes the result only if its generation is current.
        Refresh {} => Maintenance, Completed;
        /// Reads the compact status read model without ledger, recovery, or repair writes.
        ReadStatus {} => Maintenance, Completed;
        /// Reconciles supported native source roots against authoritative library state without
        /// changing either side.
        ObserveSources { request: SourceRefreshRequest } => Maintenance, SourceRefresh;
        /// Reads the active harnesses' plugin records again (sources plan, Phase 8), outside
        /// any mutation, so delivery decisions consult a fresh plugin inventory.
        ObservePlugins {} => Maintenance, PluginsObserved;
        /// Brings into the Library, as sources with the safe one-click defaults, the plugins the
        /// last plugin observation found enabled at user scope from a git marketplace, read
        /// from the harness's own files alone, and with `update` (Update automatically) applies
        /// the update a harness installed to a plugin brought in from it; at most a few per run.
        AdoptHarnessPlugins { update: bool } => Maintenance, PluginsAdopted;
        /// Observes bounded local harness activity records without reading prompts or responses.
        ObserveActivity { request: ActivityScanRequest } => Maintenance, ActivityObserved;
        /// Reads one bounded page of resource summaries for the observed generation.
        ReadResourcePage { request: ResourcePageRequest } => InteractiveRead, Page;
        /// Scans bounded Resource identities in stable ID order, excluding the cursor.
        ReadResourceIds { after: Option<ResourceId>, limit: usize } => InteractiveRead, ResourceIds;
        /// Hydrates one verified resource for an explicit detail workflow.
        ReadResource { resource_id: ResourceId } => InteractiveRead, Resource;
        /// Hydrates one Resource for the app's detail view: also reviews Kitling's copies at
        /// plugin-provided Targets (which can be removed now, and which the user edited), which
        /// inspects those copies on disk. Reconciliation and protocol reads use
        /// [`Self::ReadResource`], which inspects nothing.
        ReadResourceReview { resource_id: ResourceId } => InteractiveRead, Resource;
        /// Resolves a kind plus id, slug, or display name to one Resource and its head.
        ResolveResource { selector: ResourceSelector } => InteractiveRead, ResourceResolution;
        /// Reads the newest recoverable local draft for one Resource.
        ReadResourceDraft { resource_id: ResourceId } => InteractiveRead, ResourceDraft;
        /// Lists recoverable drafts newest first, optionally for one Resource.
        ReadResourceDrafts {
            resource_id: Option<ResourceId>,
            limit: usize,
        } => InteractiveRead, ResourceDrafts;
        /// Persists one validated local-only Resource draft.
        PersistResourceDraft { draft: Box<ResourceDraft> } => SerializedWrite, ResourceDraftPersisted;
        /// Clears one local-only Resource draft idempotently.
        ClearResourceDraft { draft_id: DraftId } => SerializedWrite, ResourceDraftCleared;
        /// Reads a bounded immutable revision history without loading canonical bundle bytes:
        /// the published versions, and the unpublished attempts too (each marked) when
        /// `include_unpublished` is set.
        ReadResourceRevisions {
            resource_id: ResourceId,
            limit: usize,
            include_unpublished: bool,
        } => InteractiveRead, Revisions;
        /// Reads the verified files of one revision so it can be diffed against the head.
        ReadRevisionFiles {
            resource_id: ResourceId,
            revision_id: RevisionId,
        } => InteractiveRead, RevisionFiles;
        /// Reads what one revision changed from the revision before it (its first parent), as
        /// a bounded line diff per file (`revision_changes`). A first revision compares with
        /// nothing, so every file is new.
        ReadRevisionChanges {
            resource_id: ResourceId,
            revision_id: RevisionId,
        } => InteractiveRead, RevisionChanges;
        /// Reads a bounded activity summary and timeline for one Resource.
        ReadResourceActivity { request: ResourceActivityRequest } => InteractiveRead, ResourceActivity;
        /// Reads the Usage page for one window: idle context per harness and every Resource's
        /// verdict, classified by the engine from evidence storage reads in one pass.
        ReadUsageOverview { request: UsageOverviewRequest } => InteractiveRead, UsageOverview;
        /// Builds a bounded Target artifact Files projection for one Resource/Target identity.
        ReadTargetArtifactPreview {
            resource_id: ResourceId,
            target_id: String,
            expected_target_root: String,
            precondition: Precondition,
            offset: usize,
            limit: usize,
        } => InteractiveRead, TargetArtifactPreview;
        /// Prepares a wire-compatible `InstallPlan` for one Resource/Target identity.
        /// `targets` are the Targets the caller already discovered this step (a Resource
        /// detail's), so planning does not discover them again; `None` discovers them.
        PrepareInstallPlan {
            resource_id: ResourceId,
            target_id: String,
            expected_target_root: String,
            precondition: Precondition,
            targets: Option<std::sync::Arc<[domain::installation::HarnessTarget]>>,
        } => InteractiveRead, TargetInstallPlan;
        /// Reviews a compatible Instruction or Skill link group before writing either native path.
        PrepareLinkedInstallPlan {
            resource_id: ResourceId,
            owner_target_id: String,
            alias_target_id: String,
            precondition: Precondition,
        } => InteractiveRead, LinkedInstallGroupPlan;
        /// Builds a read-only deletion preview for one Resource and all native artifacts.
        PrepareResourceDeletion {
            resource_id: ResourceId,
            precondition: Precondition,
        } => InteractiveRead, ResourceDeletionPlan;
        /// Probes adapter-approved inert harness metadata and republishes the compact model.
        ProbeHarnessRuntime { harness: HarnessId } => Maintenance, Completed;
        /// Inspects one durable recovery operation without changing targets or receipts.
        InspectRecovery { operation_id: String } => InteractiveRead, RecoveryInspection;
        /// Summarises what one Project's harness folders hold and whether it needs trust.
        ReadProjectTrust { project_id: String } => InteractiveRead, ProjectTrust;
        /// Reads what installing from a source would do, for review: into `project_id`'s
        /// Targets (a trusted Project), or user scope when it is `None`. Writes nothing.
        PreviewInstall { source: crate::install_preview::InstallSource, project_id: Option<String> } => InteractiveRead, InstallPreview;
        /// Reads the files of one Resource that wait for the user's approval.
        ReadApprovalReview { resource_id: ResourceId } => InteractiveRead, ApprovalReview;
        /// Reads every Resource whose current files wait for the user's approval: a script or
        /// permissions question neither allowed nor declined at its current digest.
        ReadWaitingApprovals {} => InteractiveRead, WaitingApprovals;
        /// Reads the one-time review of copies an older Kitling made by mistake: byte-equal
        /// `<slug>-<n>` folders beside a Skill's own folder. Empty once the person decided.
        ReadNumberedCopies {} => InteractiveRead, NumberedCopies;
        /// Removes those copies (`remove`) or keeps them, and records the decision so the review
        /// never runs again.
        ResolveNumberedCopies { remove: bool } => SerializedWrite, NumberedCopiesResolved;
        /// Reads upstream sources, or what installing or resolving a snapshot would do.
        ReadUpstream { query: crate::upstream::UpstreamQuery } => InteractiveRead, Upstream;
        /// Records one update check, a skipped update, or a notification of a source: a
        /// machine-local row outside authority, so it publishes nothing and wakes nothing.
        RecordUpdateCheck {
            source_id: domain::identifiers::UpstreamSourceId,
            write: crate::upstream::UpdateCheckWrite,
        } => SerializedWrite, UpdateCheckRecorded;
        /// Follows or unfollows a marketplace, or records a read of a followed one: a
        /// machine-local row outside authority, like an update check.
        RecordMarketplaceFollow {
            write: crate::marketplace_follow::MarketplaceFollowWrite,
        } => SerializedWrite, MarketplaceFollowRecorded;
        /// Records that a Skill was published into a marketplace clone, replacing the row of the
        /// same Skill and clone: a machine-local row outside authority, like a follow.
        RecordPublication {
            publication: Box<crate::publication::Publication>,
        } => SerializedWrite, PublicationRecorded;
        /// Forgets one publication (its folder is gone and the user removed the row). The clone
        /// is never touched.
        ForgetPublication {
            resource_id: ResourceId,
            clone_path: std::path::PathBuf,
        } => SerializedWrite, PublicationRecorded;
        /// Reads the latest eval runs, newest first, for one Resource or every Resource.
        ReadEvalRuns {
            resource_id: Option<ResourceId>,
            limit: usize,
        } => InteractiveRead, EvalRuns;
        /// Reads each skill's newest trials per (delivered files, harness, case, trial number)
        /// and its newest run, for the Evals overview.
        ReadEvalLatestResults {} => InteractiveRead, EvalLatestResults;
        /// Reads one skill's newest trials per (delivered files, harness, case, trial number):
        /// what a run's plan reuses (`crate::eval_reuse`).
        ReadEvalStoredResults {
            resource_id: ResourceId,
        } => InteractiveRead, EvalStoredResults;
        /// Lists every skill for the Evals page, with their versions.
        ReadEvalSkills {} => InteractiveRead, EvalSkills;
        /// Reads one Revision with its verified bytes, to deliver into a trial home.
        ReadEvalRevision {
            resource_id: ResourceId,
            revision_id: RevisionId,
        } => InteractiveRead, EvalRevision;
        /// Reads a followed skill's waiting update: the source's files at its pin.
        ReadEvalIncoming { resource_id: ResourceId } => InteractiveRead, EvalIncoming;
        /// Records the user's per-skill checks.
        SetEvalChecks {
            resource_id: ResourceId,
            checks: crate::eval_records::EvalChecks,
        } => SerializedWrite, EvalChecksRecorded;
        /// Records a run as it starts (`running`), with the trials it plans.
        BeginEvalRun { begin: Box<crate::eval_records::EvalRunBegin> } => SerializedWrite, EvalRunBegun;
        /// Records one finished trial of a running run with its arm and bounded transcript,
        /// releasing the transcripts of that cell's older runs.
        RecordEvalTrial { trial: Box<crate::eval_records::EvalTrialWrite> } => SerializedWrite, EvalTrialRecorded;
        /// Records how a running run ended; a run that recorded no trial is removed.
        FinishEvalRun { end: crate::eval_records::EvalRunEnd } => SerializedWrite, EvalRunEnded;
        /// Marks each of `runs` still `running` as `interrupted`: runs found running that no
        /// eval lane runs, cut short by a quit or crash. One that recorded no trial is removed.
        InterruptEvalRuns { runs: Vec<domain::eval_run::EvalRunId> } => SerializedWrite, EvalRunsInterrupted;
        /// Deletes every eval result and transcript; the user's check choices stay.
        ClearEvalResults {} => SerializedWrite, EvalResultsCleared;
        /// Reads what agent-started eval runs spent on one local day (`YYYY-MM-DD`), all agents
        /// together.
        ReadAgentEvalSpend { day: String } => InteractiveRead, AgentEvalSpend;
        /// Records one agent-started run's spend so far on one day, replacing what it recorded
        /// before. Clearing eval results keeps it: it is what the budget counts.
        RecordAgentEvalSpend {
            entry: crate::eval_records::AgentEvalSpendEntry,
        } => SerializedWrite, AgentEvalSpendRecorded;
        /// Reads every skill's measured trials (infrastructure failures left out), grouped by
        /// harness, model and kind of trial: what run estimates are made from.
        ReadEvalTrialStats {} => InteractiveRead, EvalTrialStats;
        /// Reads how many times each Resource was seen loaded in the 7 and the 30 days up to
        /// `now_ms` (Unix milliseconds): the Evals picker's usage lines and suggestions.
        ReadRecentLoads { now_ms: i64 } => InteractiveRead, RecentLoads;
        /// Reads the harness with the most top-level sessions started at or after `since_ms`
        /// (Unix milliseconds): the harness Set up evals ticks first.
        ReadMostUsedHarness { since_ms: i64 } => InteractiveRead, MostUsedHarness;
        /// Reads one trial's kept transcript, or `None` when the Library no longer keeps it.
        ReadEvalTranscript {
            trial: crate::eval_records::TrialAddress,
        } => InteractiveRead, EvalTranscript;
        /// Applies one mutation against the caller's observed generation.
        Mutate { mutation: LibraryMutation } => SerializedWrite, Mutation;
    }
    results {
        /// Work completed and the result belonged to the current generation.
        Completed { read_model: LibraryStatusReadModel } publishes read_model;
        /// A read-only native-source reconciliation completed for the current generation.
        SourceRefresh {
            read_model: LibraryStatusReadModel,
            result: SourceRefreshResult,
        } publishes read_model;
        /// A plugin observation completed; `changed` when Resources must reconcile again.
        PluginsObserved { changed: bool };
        /// A plugin adoption run completed.
        PluginsAdopted { pass: crate::plugin_provision::PluginAdoptionPass };
        /// A bounded harness activity scan completed for the current generation.
        ActivityObserved {
            read_model: LibraryStatusReadModel,
            events_recorded: usize,
            state_changed: bool,
            pending_sources: Vec<UsageSourceChange>,
        } publishes read_model;
        /// A bounded resource page completed for the current generation.
        Page { page: ResourcePage } stamps page;
        /// A bounded metadata-only identity scan completed.
        ResourceIds { resource_ids: Vec<ResourceId> };
        /// A verified single-resource detail query completed for the current generation.
        Resource { detail: Box<ResourceDetail> };
        /// A selector resolution completed for the current generation.
        ResourceResolution { resolution: ResourceResolution };
        /// A local-only Resource draft read completed for the current generation.
        ResourceDraft { draft: Option<ResourceDraft> };
        /// A bounded draft listing completed for the current generation.
        ResourceDrafts { drafts: Vec<ResourceDraft> };
        /// A local-only Resource draft persist completed for the current generation.
        ResourceDraftPersisted { outcome: ResourceDraftWriteOutcome };
        /// A local-only Resource draft clear completed for the current generation.
        ResourceDraftCleared { draft_id: DraftId, removed: bool };
        /// A bounded immutable revision history completed for the current generation.
        Revisions { resource_id: ResourceId, revisions: Vec<ResourceRevision> };
        /// A bounded revision content read completed for the current generation.
        RevisionFiles { files: RevisionFiles };
        /// What one revision changed from the one before it, completed for the current
        /// generation.
        RevisionChanges { changes: Box<crate::revision_changes::RevisionChanges> };
        /// A detailed activity query completed for the current generation.
        ResourceActivity { activity: ResourceActivityReadModel };
        /// A Usage overview completed for the current generation.
        UsageOverview { overview: Box<UsageOverview> };
        /// A bounded Target artifact Files preview completed for the current generation.
        TargetArtifactPreview { preview: TargetArtifactPreview };
        /// A wire-compatible Target `InstallPlan` completed for the current generation.
        TargetInstallPlan { plan: TargetInstallPlan };
        /// A reviewed linked group completed for the current generation.
        LinkedInstallGroupPlan { plan: LinkedInstallGroupPlan };
        /// A read-only deletion preview completed for the current generation.
        ResourceDeletionPlan { plan: ResourceDeletionPlan };
        /// A bounded recovery evidence query completed for the current generation.
        RecoveryInspection { inspection: RecoveryInspection };
        /// A Project trust summary completed for the current generation.
        ProjectTrust { summary: crate::project_trust::ProjectTrustSummary };
        /// An install preview completed for the current generation.
        InstallPreview {
            preview: Box<Result<crate::install_preview::InstallPreview, crate::install_preview::InstallRefusal>>,
        };
        /// The files of one Resource that wait for approval.
        ApprovalReview { review: Box<crate::install_preview::ApprovalReview> };
        /// Every Resource whose files wait for approval, one entry each.
        WaitingApprovals { approvals: Box<crate::install_preview::WaitingApprovals> };
        /// An upstream source read completed for the current generation.
        Upstream { answer: Box<crate::upstream::UpstreamAnswer> };
        /// An update check row was written; nothing else changed.
        UpdateCheckRecorded { source_id: domain::identifiers::UpstreamSourceId };
        /// A marketplace follow write was recorded.
        MarketplaceFollowRecorded {};
        /// The copies an older Kitling made by mistake, for the one-time review.
        NumberedCopies { copies: Vec<crate::read_models::NumberedCopy> };
        /// The one-time review of those copies was decided; `removed` copies left.
        NumberedCopiesResolved { removed: usize };
        /// A publication was recorded or forgotten.
        PublicationRecorded {};
        /// The skills the Evals page lists.
        EvalSkills { skills: Vec<crate::eval_records::EvalSkill> };
        /// One Revision with its verified bytes.
        EvalRevision { revision: Box<crate::eval_records::EvalRevision> };
        /// A followed skill's waiting update, when one waits.
        EvalIncoming { incoming: Option<Box<crate::eval_records::EvalIncoming>> };
        /// The user's checks were recorded.
        EvalChecksRecorded {};
        /// Eval runs, newest first.
        EvalRuns { runs: Vec<crate::eval_records::EvalRunRecord> };
        /// Each skill's newest trials per cell, and its newest run.
        EvalLatestResults { results: crate::eval_records::LatestEvalResults };
        /// One skill's newest trials per cell.
        EvalStoredResults { arms: Vec<crate::eval_records::LatestEvalArm> };
        /// A run was recorded as running.
        EvalRunBegun { run_id: domain::eval_run::EvalRunId };
        /// A trial was recorded.
        EvalTrialRecorded {};
        /// A run's end was recorded.
        EvalRunEnded {};
        /// Runs found still running were marked interrupted.
        EvalRunsInterrupted { interrupted: usize };
        /// Eval results were cleared.
        EvalResultsCleared { removed: usize };
        /// What agent-started eval runs spent on one day.
        AgentEvalSpend { spent: crate::eval_records::AgentEvalSpend };
        /// An agent-started run's spend was recorded.
        AgentEvalSpendRecorded {};
        /// Every skill's measured trials, grouped.
        EvalTrialStats { stats: crate::eval_estimate::TrialStats };
        /// Each Resource's loads in the last 7 and 30 days; none for a Resource not loaded.
        RecentLoads {
            loads: std::collections::BTreeMap<
                domain::identifiers::ResourceId,
                crate::eval_overview::RecentLoads,
            >,
        };
        /// The harness used most; ties go to the one with the latest session; `None` when
        /// Usage recorded none.
        MostUsedHarness { harness: Option<domain::harness::HarnessId> };
        /// One trial's transcript bytes, when kept.
        EvalTranscript { transcript: Option<Vec<u8>> };
        /// A serialized mutation completed for the current generation.
        Mutation { read_model: LibraryStatusReadModel, outcome: MutationOutcome } publishes read_model;
    }
}

impl OperationKind {
    pub(crate) const fn serializes_writes(self) -> bool {
        matches!(
            self.execution_class(),
            OperationExecutionClass::SerializedWrite
        )
    }
}

/// Failure produced before the coordinator records the operation's terminal state.
#[doc(hidden)]
pub enum ExecutionError<E> {
    Backend(E),
    /// The command's own input is out of bounds; the reason says how.
    Invalid(String),
    Unexpected,
}

/// Executes one command through the production Adapter's [`LibraryBackend`] capabilities.
///
/// This is the single dispatch point of the command table: one arm per [`LibraryCommand`].
#[allow(clippy::too_many_lines)]
fn execute_application<B: LibraryBackend>(
    backend: &mut B,
    library: &LibraryId,
    command: LibraryCommand,
    operation: &OperationContext,
) -> Result<ExecutionResult, ExecutionError<B::Error>> {
    match command {
        LibraryCommand::Refresh { .. } => {
            completed(backend.refresh(library, operation), |read_model| {
                ExecutionResult::Completed { read_model }
            })
        }
        LibraryCommand::ReadStatus { .. } => {
            completed(backend.read_status(library, operation), |read_model| {
                ExecutionResult::Completed { read_model }
            })
        }
        LibraryCommand::ObserveSources { request, .. } => completed(
            backend.observe_sources(library, &request, operation),
            |outcome| ExecutionResult::SourceRefresh {
                read_model: outcome.read_model,
                result: outcome.result,
            },
        ),
        LibraryCommand::ObservePlugins { .. } => {
            completed(backend.observe_plugins(library, operation), |changed| {
                ExecutionResult::PluginsObserved { changed }
            })
        }
        LibraryCommand::AdoptHarnessPlugins { update, .. } => completed(
            backend.adopt_harness_plugins(library, update, operation),
            |pass| ExecutionResult::PluginsAdopted { pass },
        ),
        LibraryCommand::ObserveActivity { request, .. } => {
            if request.validate().is_err() {
                return Err(ExecutionError::Unexpected);
            }
            checked(
                backend.observe_activity(library, &request, operation),
                |outcome| {
                    if outcome.events_recorded > MAX_ACTIVITY_OBSERVATIONS_PER_SCAN {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ActivityObserved {
                        read_model: outcome.read_model,
                        events_recorded: outcome.events_recorded,
                        state_changed: outcome.state_changed,
                        pending_sources: outcome.pending_sources,
                    })
                },
            )
        }
        LibraryCommand::ReadResourcePage { request, .. } => completed(
            backend.read_resource_page(library, &request, operation),
            |page| ExecutionResult::Page { page },
        ),
        LibraryCommand::ReadResourceIds { after, limit, .. } => {
            let limit = limit.clamp(1, MAX_RESOURCE_PAGE_SIZE);
            checked(
                backend.read_resource_ids(after.as_ref(), limit, operation),
                |resource_ids| {
                    if resource_ids.len() > limit
                        || resource_ids
                            .windows(2)
                            .any(|pair| pair[0].as_str() >= pair[1].as_str())
                        || resource_ids.first().is_some_and(|id| {
                            after
                                .as_ref()
                                .is_some_and(|after| id.as_str() <= after.as_str())
                        })
                    {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ResourceIds { resource_ids })
                },
            )
        }
        LibraryCommand::ReadResource { resource_id, .. } => completed(
            backend.read_resource(library, &resource_id, false, operation),
            |detail| ExecutionResult::Resource {
                detail: Box::new(detail),
            },
        ),
        LibraryCommand::ReadResourceReview { resource_id, .. } => completed(
            backend.read_resource(library, &resource_id, true, operation),
            |detail| ExecutionResult::Resource {
                detail: Box::new(detail),
            },
        ),
        LibraryCommand::ResolveResource { selector, .. } => checked(
            backend.resolve_resource(&selector, operation),
            |resolution| {
                let valid = match &resolution {
                    ResourceResolution::Resolved(resolved) => resolved.kind == selector.kind,
                    ResourceResolution::NotFound => true,
                    ResourceResolution::Ambiguous(candidates) => {
                        (2..=MAX_RESOLUTION_CANDIDATES).contains(&candidates.len())
                            && candidates
                                .iter()
                                .all(|resolved| resolved.kind == selector.kind)
                    }
                };
                if !valid {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::ResourceResolution { resolution })
            },
        ),
        LibraryCommand::ReadResourceDrafts {
            resource_id, limit, ..
        } => {
            let limit = limit.clamp(1, MAX_RESOURCE_DRAFT_PAGE_SIZE);
            checked(
                backend.read_resource_drafts(resource_id.as_ref(), limit, operation),
                |drafts| {
                    if drafts.len() > limit
                        || resource_id.as_ref().is_some_and(|resource_id| {
                            drafts
                                .iter()
                                .any(|draft| draft.resource_id() != resource_id)
                        })
                    {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ResourceDrafts { drafts })
                },
            )
        }
        LibraryCommand::ReadResourceDraft { resource_id, .. } => completed(
            backend.read_resource_draft(library, &resource_id, operation),
            |draft| ExecutionResult::ResourceDraft { draft },
        ),
        LibraryCommand::PersistResourceDraft { draft, .. } => completed(
            backend.persist_resource_draft(library, &draft, operation),
            |outcome| ExecutionResult::ResourceDraftPersisted { outcome },
        ),
        LibraryCommand::ClearResourceDraft { draft_id, .. } => completed(
            backend.clear_resource_draft(library, &draft_id, operation),
            |outcome| ExecutionResult::ResourceDraftCleared {
                draft_id: outcome.draft_id,
                removed: outcome.removed,
            },
        ),
        LibraryCommand::ReadResourceRevisions {
            resource_id,
            limit,
            include_unpublished,
            ..
        } => {
            if !(1..=MAX_RESOURCE_REVISION_PAGE_SIZE).contains(&limit) {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.read_resource_revisions(
                    library,
                    &resource_id,
                    limit,
                    include_unpublished,
                    operation,
                ),
                move |revisions| ExecutionResult::Revisions {
                    resource_id,
                    revisions,
                },
            )
        }
        LibraryCommand::ReadRevisionFiles {
            resource_id,
            revision_id,
            ..
        } => checked(
            backend.read_revision_files(library, &resource_id, &revision_id, operation),
            |files| {
                if files.resource_id != resource_id || files.revision_id != revision_id {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::RevisionFiles { files })
            },
        ),
        LibraryCommand::ReadRevisionChanges {
            resource_id,
            revision_id,
            ..
        } => checked(
            backend.read_revision_changes(library, &resource_id, &revision_id, operation),
            |changes| {
                if changes.resource_id != resource_id
                    || changes.revision_id.as_ref() != Some(&revision_id)
                {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::RevisionChanges {
                    changes: Box::new(changes),
                })
            },
        ),
        LibraryCommand::ReadResourceActivity { request, .. } => {
            if request.validate().is_err() {
                return Err(ExecutionError::Unexpected);
            }
            checked(
                backend.read_resource_activity(library, &request, operation),
                |activity| {
                    if activity.validate_for(&request).is_err() {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ResourceActivity { activity })
                },
            )
        }
        LibraryCommand::ReadUsageOverview { request, .. } => {
            if request.validate().is_err() {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.read_usage_evidence(library, &request, operation),
                |evidence| ExecutionResult::UsageOverview {
                    overview: Box::new(build_overview(&evidence, &request)),
                },
            )
        }
        LibraryCommand::ReadTargetArtifactPreview {
            resource_id,
            target_id,
            expected_target_root,
            precondition,
            offset,
            limit,
            ..
        } => completed(
            backend.read_target_artifact_preview(
                library,
                &TargetArtifactPreviewInput {
                    resource_id,
                    target_id,
                    expected_target_root,
                    precondition,
                    offset,
                    limit,
                },
                operation,
            ),
            |preview| ExecutionResult::TargetArtifactPreview { preview },
        ),
        LibraryCommand::PrepareInstallPlan {
            resource_id,
            target_id,
            expected_target_root,
            precondition,
            targets,
            ..
        } => completed(
            backend.prepare_install_plan(
                library,
                &TargetInstallPlanInput {
                    resource_id,
                    target_id,
                    expected_target_root,
                    precondition,
                    targets,
                },
                operation,
            ),
            |plan| ExecutionResult::TargetInstallPlan { plan },
        ),
        LibraryCommand::PrepareLinkedInstallPlan {
            resource_id,
            owner_target_id,
            alias_target_id,
            precondition,
            ..
        } => completed(
            backend.prepare_linked_install_plan(
                library,
                &LinkedInstallPlanInput {
                    resource_id,
                    owner_target_id,
                    alias_target_id,
                    precondition,
                },
                operation,
            ),
            |plan| ExecutionResult::LinkedInstallGroupPlan { plan },
        ),
        LibraryCommand::PrepareResourceDeletion {
            resource_id,
            precondition,
            ..
        } => {
            let request = ResourceDeletionInput {
                resource_id,
                precondition,
            };
            checked(
                backend.prepare_resource_deletion(library, &request, operation),
                |plan| {
                    // The plan pins the reviewed head and bundle: exactly the request's, or,
                    // for an authored precondition, the head it was checked against.
                    let pins_request = plan.precondition == request.precondition
                        || (matches!(request.precondition, Precondition::Authored(_))
                            && matches!(plan.precondition, Precondition::HeadAndBundle { .. }));
                    if plan.resource_id != request.resource_id
                        || !pins_request
                        || plan.validate_preview().is_err()
                    {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ResourceDeletionPlan { plan })
                },
            )
        }
        LibraryCommand::ProbeHarnessRuntime { harness, .. } => completed(
            backend.probe_harness_runtime(library, harness, operation),
            |read_model| ExecutionResult::Completed { read_model },
        ),
        LibraryCommand::InspectRecovery { operation_id, .. } => completed(
            backend.inspect_recovery(library, &operation_id, operation),
            |inspection| ExecutionResult::RecoveryInspection { inspection },
        ),
        LibraryCommand::ReadProjectTrust { project_id, .. } => completed(
            backend.read_project_trust(library, &project_id, operation),
            |summary| ExecutionResult::ProjectTrust { summary },
        ),
        LibraryCommand::PreviewInstall {
            source, project_id, ..
        } => completed(
            backend.preview_install(library, &source, project_id.as_deref(), operation),
            |preview| ExecutionResult::InstallPreview {
                preview: Box::new(preview),
            },
        ),
        LibraryCommand::ReadApprovalReview { resource_id, .. } => checked(
            backend.read_approval_review(library, &resource_id, operation),
            |review| {
                if review.resource_id != resource_id {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::ApprovalReview {
                    review: Box::new(review),
                })
            },
        ),
        LibraryCommand::ReadWaitingApprovals { .. } => completed(
            backend.read_waiting_approvals(library, operation),
            |approvals| ExecutionResult::WaitingApprovals {
                approvals: Box::new(approvals),
            },
        ),
        LibraryCommand::ReadNumberedCopies { .. } => {
            completed(backend.read_numbered_copies(library, operation), |copies| {
                ExecutionResult::NumberedCopies { copies }
            })
        }
        LibraryCommand::ResolveNumberedCopies { remove, .. } => {
            // Removing or keeping the copies is the person's own decision.
            if !granted_by_user(operation) {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.resolve_numbered_copies(library, remove, operation),
                |removed| ExecutionResult::NumberedCopiesResolved { removed },
            )
        }
        LibraryCommand::ReadUpstream { query, .. } => {
            let query = match query {
                crate::upstream::UpstreamQuery::Sources { limit, offset } => {
                    crate::upstream::UpstreamQuery::Sources {
                        limit: limit.clamp(1, crate::upstream::MAX_UPSTREAM_SOURCE_PAGE),
                        offset,
                    }
                }
                query => query,
            };
            checked(
                backend.read_upstream(library, &query, operation),
                |answer| {
                    if !answer.answers(&query) {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::Upstream {
                        answer: Box::new(answer),
                    })
                },
            )
        }
        LibraryCommand::RecordUpdateCheck {
            source_id, write, ..
        } => {
            // Pausing, resuming, and skipping are the user's own decisions.
            if write.is_users_decision() && !granted_by_user(operation) {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.record_update_check(library, &source_id, &write, operation),
                move |()| ExecutionResult::UpdateCheckRecorded { source_id },
            )
        }
        LibraryCommand::RecordMarketplaceFollow { write, .. } => {
            // Following, unfollowing, and being shown a marketplace are the user's own choices.
            if write.is_users_decision() && !granted_by_user(operation) {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.record_marketplace_follow(library, &write, operation),
                move |()| ExecutionResult::MarketplaceFollowRecorded {},
            )
        }
        LibraryCommand::RecordPublication { publication, .. } => {
            // Publishing is the user's own action, in the app.
            if !granted_by_user(operation) {
                return Err(ExecutionError::Unexpected);
            }
            let write = crate::publication::PublicationWrite::Record(publication);
            completed(
                backend.record_publication(library, &write, operation),
                move |()| ExecutionResult::PublicationRecorded {},
            )
        }
        LibraryCommand::ForgetPublication {
            resource_id,
            clone_path,
            ..
        } => {
            if !granted_by_user(operation) {
                return Err(ExecutionError::Unexpected);
            }
            let write = crate::publication::PublicationWrite::Forget {
                resource_id,
                clone_path,
            };
            completed(
                backend.record_publication(library, &write, operation),
                move |()| ExecutionResult::PublicationRecorded {},
            )
        }
        LibraryCommand::ReadEvalRuns {
            resource_id, limit, ..
        } => {
            if limit == 0 || limit > crate::eval_records::MAX_EVAL_RUNS_PER_READ {
                return Err(ExecutionError::Invalid(format!(
                    "an eval read takes 1 to {} runs, not {limit}",
                    crate::eval_records::MAX_EVAL_RUNS_PER_READ
                )));
            }
            completed(
                backend.read_eval_runs(library, resource_id.as_ref(), limit, operation),
                |runs| ExecutionResult::EvalRuns { runs },
            )
        }
        LibraryCommand::ReadEvalLatestResults { .. } => completed(
            backend.read_eval_latest_results(library, operation),
            |results| ExecutionResult::EvalLatestResults { results },
        ),
        LibraryCommand::ReadEvalStoredResults { resource_id, .. } => completed(
            backend.read_eval_stored_results(library, &resource_id, operation),
            |arms| ExecutionResult::EvalStoredResults { arms },
        ),
        LibraryCommand::ReadEvalSkills { .. } => {
            completed(backend.read_eval_skills(library, operation), |skills| {
                ExecutionResult::EvalSkills { skills }
            })
        }
        LibraryCommand::ReadEvalRevision {
            resource_id,
            revision_id,
            ..
        } => completed(
            backend.read_eval_revision(library, &resource_id, &revision_id, operation),
            |revision| ExecutionResult::EvalRevision {
                revision: Box::new(revision),
            },
        ),
        LibraryCommand::ReadEvalIncoming { resource_id, .. } => completed(
            backend.read_eval_incoming(library, &resource_id, operation),
            |incoming| ExecutionResult::EvalIncoming {
                incoming: incoming.map(Box::new),
            },
        ),
        LibraryCommand::SetEvalChecks {
            resource_id,
            checks,
            ..
        } => completed(
            backend.set_eval_checks(library, &resource_id, &checks, operation),
            |()| ExecutionResult::EvalChecksRecorded {},
        ),
        // Runs, trials and ends are validated here, once; storage checks each against its run.
        LibraryCommand::BeginEvalRun { begin, .. } => {
            begin
                .validate()
                .map_err(|error| ExecutionError::Invalid(error.to_string()))?;
            let run_id = begin.run_id.clone();
            completed(
                backend.begin_eval_run(library, &begin, operation),
                move |()| ExecutionResult::EvalRunBegun { run_id },
            )
        }
        LibraryCommand::RecordEvalTrial { trial, .. } => {
            trial
                .validate()
                .map_err(|error| ExecutionError::Invalid(error.to_string()))?;
            completed(
                backend.record_eval_trial(library, &trial, operation),
                |()| ExecutionResult::EvalTrialRecorded {},
            )
        }
        LibraryCommand::FinishEvalRun { end, .. } => {
            end.validate()
                .map_err(|error| ExecutionError::Invalid(error.to_string()))?;
            completed(backend.finish_eval_run(library, &end, operation), |()| {
                ExecutionResult::EvalRunEnded {}
            })
        }
        LibraryCommand::InterruptEvalRuns { runs, .. } => completed(
            backend.interrupt_eval_runs(library, &runs, operation),
            |interrupted| ExecutionResult::EvalRunsInterrupted { interrupted },
        ),
        LibraryCommand::ClearEvalResults { .. } => {
            completed(backend.clear_eval_results(library, operation), |removed| {
                ExecutionResult::EvalResultsCleared { removed }
            })
        }
        LibraryCommand::ReadAgentEvalSpend { day, .. } => completed(
            backend.read_agent_eval_spend(library, &day, operation),
            |spent| ExecutionResult::AgentEvalSpend { spent },
        ),
        LibraryCommand::RecordAgentEvalSpend { entry, .. } => completed(
            backend.record_agent_eval_spend(library, &entry, operation),
            |()| ExecutionResult::AgentEvalSpendRecorded {},
        ),
        LibraryCommand::ReadEvalTrialStats { .. } => {
            completed(backend.read_eval_trial_stats(library, operation), |stats| {
                ExecutionResult::EvalTrialStats { stats }
            })
        }
        LibraryCommand::ReadRecentLoads { now_ms, .. } => completed(
            backend.read_recent_loads(library, now_ms, operation),
            |loads| ExecutionResult::RecentLoads { loads },
        ),
        LibraryCommand::ReadMostUsedHarness { since_ms, .. } => completed(
            backend.read_most_used_harness(library, since_ms, operation),
            |harness| ExecutionResult::MostUsedHarness { harness },
        ),
        LibraryCommand::ReadEvalTranscript { trial, .. } => completed(
            backend.read_eval_transcript(library, &trial, operation),
            |transcript| ExecutionResult::EvalTranscript { transcript },
        ),
        LibraryCommand::Mutate { mutation, .. } => {
            let executable = match &mutation {
                LibraryMutation::DeleteResource { plan } => plan.is_executable(),
                LibraryMutation::DeleteResources { plans } => {
                    deletion_batch_is_executable(plans) && granted_by_user(operation)
                }
                LibraryMutation::TurnOff { resource_ids }
                | LibraryMutation::TurnOn { resource_ids } => {
                    resource_set_is_bounded(resource_ids.iter())
                }
                LibraryMutation::KeepResources { resources } => {
                    resource_set_is_bounded(resources.iter().map(|kept| &kept.resource_id))
                        && granted_by_user(operation)
                }
                LibraryMutation::UnkeepResources { resource_ids } => {
                    resource_set_is_bounded(resource_ids.iter()) && granted_by_user(operation)
                }
                LibraryMutation::RemoveAvailability { plan } => plan.is_executable(),
                LibraryMutation::ClearActivityHistory { effective_at_ms } => *effective_at_ms >= 0,
                // Trust grants (`Access::Trust`) are the user's decisions: only the in-process
                // app may make them, so no protocol, CLI, or agent caller can trust, approve,
                // or adopt files on the user's behalf. A command-line grant waits as a trust
                // request until the user approves it in the app.
                mutation if mutation.is_trust_grant() => granted_by_user(operation),
                // Removing a source or a Project, stopping a member's updates, and declining
                // files are the user's own decisions too: no protocol request becomes one, and
                // no other caller may submit one.
                mutation if mutation.is_app_only() => granted_by_user(operation),
                _ => true,
            };
            if !executable {
                return Err(ExecutionError::Unexpected);
            }
            completed(
                backend.mutate(library, &mutation, operation),
                |MutationExecution {
                     read_model,
                     outcome,
                 }| ExecutionResult::Mutation {
                    read_model,
                    outcome,
                },
            )
        }
    }
}

/// Whether a [`LibraryMutation::DeleteResources`] run can start: a bounded set of plans
/// ([`resource_set_is_bounded`]), each executable.
fn deletion_batch_is_executable(plans: &[crate::insights::deletion::ResourceDeletionPlan]) -> bool {
    resource_set_is_bounded(plans.iter().map(|plan| &plan.resource_id))
        && plans
            .iter()
            .all(crate::insights::deletion::ResourceDeletionPlan::is_executable)
}

/// Whether an action on several Resources names one to
/// [`crate::mutations::MAX_RESOURCES_PER_ACTION`] of them, each once.
fn resource_set_is_bounded<'id>(
    mut resource_ids: impl ExactSizeIterator<Item = &'id domain::identifiers::ResourceId>,
) -> bool {
    let count = resource_ids.len();
    let mut seen = std::collections::HashSet::with_capacity(count);
    (1..=crate::mutations::MAX_RESOURCES_PER_ACTION).contains(&count)
        && resource_ids.all(|resource_id| seen.insert(resource_id))
}

/// Whether a trust grant or another decision only the user makes comes from the user: the
/// in-process app. Logs and refuses any other actor.
fn granted_by_user(operation: &crate::operation::OperationContext) -> bool {
    let app = operation.actor() == &crate::operation::Actor::app();
    if !app {
        tracing::warn!(
            actor = operation.actor().as_str(),
            "refused a decision only the user makes from a caller other than the app"
        );
    }
    app
}

/// Adapter Interface used by [`crate::coordinator::LibraryCoordinator`] after lifecycle admission.
///
/// Production Adapters get this through [`LibraryBackend`]. Focused implementations can admit
/// only the command families they support without implementing unrelated capabilities.
pub trait LibraryCommandExecutor: Send {
    /// The domain or persistence error returned by the Adapter.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Executes one already-admitted command.
    ///
    /// # Errors
    ///
    /// Returns the Adapter error or an unexpected-result contract failure.
    fn execute_library_command(
        &mut self,
        library: &LibraryId,
        command: LibraryCommand,
        operation: &OperationContext,
    ) -> Result<ExecutionResult, ExecutionError<Self::Error>>;
}

impl<B: LibraryBackend> LibraryCommandExecutor for B {
    type Error = B::Error;

    fn execute_library_command(
        &mut self,
        library: &LibraryId,
        command: LibraryCommand,
        operation: &OperationContext,
    ) -> Result<ExecutionResult, ExecutionError<Self::Error>> {
        execute_application(self, library, command, operation)
    }
}

fn completed<T, E>(
    outcome: Result<OperationResult<T>, E>,
    map: impl FnOnce(T) -> ExecutionResult,
) -> Result<ExecutionResult, ExecutionError<E>> {
    checked(outcome, |value| Ok(map(value)))
}

fn checked<T, E>(
    outcome: Result<OperationResult<T>, E>,
    map: impl FnOnce(T) -> Result<ExecutionResult, ExecutionError<E>>,
) -> Result<ExecutionResult, ExecutionError<E>> {
    match outcome.map_err(ExecutionError::Backend)? {
        OperationResult::Completed(value) => map(value),
        OperationResult::Cancelled => Ok(ExecutionResult::Cancelled),
    }
}
