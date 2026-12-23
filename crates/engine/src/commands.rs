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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum OperationExecutionClass {
    InteractiveRead,
    SerializedWrite,
    Maintenance,
}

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

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum OperationKind {
            $(
                $(#[$command_meta])*
                $command,
            )*
        }

        impl OperationKind {
            pub const ALL: &[Self] = &[$(Self::$command,)*];

            /// Whether this command runs on the read-only interactive lane without writing to
            /// the Library.
            pub(crate) const fn is_interactive_read(self) -> bool {
                matches!(self.execution_class(), OperationExecutionClass::InteractiveRead)
            }

            pub(crate) const fn execution_class(self) -> OperationExecutionClass {
                match self {
                    $(Self::$command => OperationExecutionClass::$class,)*
                }
            }
        }

        impl LibraryCommand {
            #[must_use]
            pub const fn execution_descriptor(&self) -> (Generation, OperationKind) {
                match self {
                    $(Self::$command { generation, .. } => (*generation, OperationKind::$command),)*
                }
            }

            /// Whether this command runs on the read-only interactive lane without writing to
            /// the Library.
            #[must_use]
            pub const fn is_interactive_read(&self) -> bool {
                self.execution_descriptor().1.is_interactive_read()
            }

            pub(crate) const fn expected_execution_result_kind(&self) -> ExecutionResultKind {
                match self {
                    $(Self::$command { .. } => ExecutionResultKind::$expected,)*
                }
            }
        }

        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub(crate) enum ExecutionResultKind {
            $($result,)*
        }

        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum CommandResult {
            $(
                $(#[$result_meta])*
                $result { $($result_field: $result_type),* },
            )*
            Cancelled,
            Stale,
        }

        impl CommandResult {
            pub(crate) const fn published_read_model(&self) -> Option<&LibraryStatusReadModel> {
                match self {
                    $(Self::$result { $($published,)? .. } => library_commands!(@published $($published)?),)*
                    Self::Cancelled | Self::Stale => None,
                }
            }
        }

        #[doc(hidden)]
        pub enum ExecutionResult {
            $(
                $(#[$result_meta])*
                $result { $($result_field: $result_type),* },
            )*
            Cancelled,
        }

        impl ExecutionResult {
            pub(crate) const fn is_cancelled(&self) -> bool {
                matches!(self, Self::Cancelled)
            }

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
        Refresh {} => Maintenance, Completed;
        ReadStatus {} => Maintenance, Completed;
        ObserveSources { request: SourceRefreshRequest } => Maintenance, SourceRefresh;
        ObservePlugins {} => Maintenance, PluginsObserved;
        AdoptHarnessPlugins { update: bool } => Maintenance, PluginsAdopted;
        ObserveActivity { request: ActivityScanRequest } => Maintenance, ActivityObserved;
        ReadResourcePage { request: ResourcePageRequest } => InteractiveRead, Page;
        ReadResourceIds { after: Option<ResourceId>, limit: usize } => InteractiveRead, ResourceIds;
        ReadResource { resource_id: ResourceId } => InteractiveRead, Resource;
        // A delivery pass's read: `targets` are the Targets the pass discovered at its start,
        // so each Resource's read does not discover them again.
        ReadResourceForDelivery {
            resource_id: ResourceId,
            targets: std::sync::Arc<[domain::installation::HarnessTarget]>,
        } => InteractiveRead, Resource;
        ReadResourceReview { resource_id: ResourceId } => InteractiveRead, Resource;
        ResolveResource { selector: ResourceSelector } => InteractiveRead, ResourceResolution;
        ReadResourceDraft { resource_id: ResourceId } => InteractiveRead, ResourceDraft;
        ReadResourceDrafts {
            resource_id: Option<ResourceId>,
            limit: usize,
        } => InteractiveRead, ResourceDrafts;
        PersistResourceDraft { draft: Box<ResourceDraft> } => SerializedWrite, ResourceDraftPersisted;
        ClearResourceDraft { draft_id: DraftId } => SerializedWrite, ResourceDraftCleared;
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
        ReadRevisionChanges {
            resource_id: ResourceId,
            revision_id: RevisionId,
        } => InteractiveRead, RevisionChanges;
        /// Compares the copy a taken copy line names with what Kitling would deliver there.
        ReadTakenCopyChanges {
            resource_id: ResourceId,
            target_id: String,
        } => InteractiveRead, RevisionChanges;
        ReadResourceActivity { request: ResourceActivityRequest } => InteractiveRead, ResourceActivity;
        ReadUsageOverview { request: UsageOverviewRequest } => InteractiveRead, UsageOverview;
        ReadTargetArtifactPreview {
            resource_id: ResourceId,
            target_id: String,
            expected_target_root: String,
            precondition: Precondition,
            offset: usize,
            limit: usize,
        } => InteractiveRead, TargetArtifactPreview;
        PrepareInstallPlan {
            resource_id: ResourceId,
            target_id: String,
            expected_target_root: String,
            precondition: Precondition,
            targets: Option<std::sync::Arc<[domain::installation::HarnessTarget]>>,
        } => InteractiveRead, TargetInstallPlan;
        PrepareLinkedInstallPlan {
            resource_id: ResourceId,
            owner_target_id: String,
            alias_target_id: String,
            precondition: Precondition,
        } => InteractiveRead, LinkedInstallGroupPlan;
        PrepareResourceDeletion {
            resource_id: ResourceId,
            precondition: Precondition,
        } => InteractiveRead, ResourceDeletionPlan;
        ProbeHarnessRuntime { harness: HarnessId } => Maintenance, Completed;
        /// Inspects one durable recovery operation without changing targets or receipts.
        InspectRecovery { operation_id: String } => InteractiveRead, RecoveryInspection;
        ReadProjectTrust { project_id: String } => InteractiveRead, ProjectTrust;
        PreviewInstall { source: crate::install_preview::InstallSource, project_id: Option<String> } => InteractiveRead, InstallPreview;
        ReadApprovalReview { resource_id: ResourceId } => InteractiveRead, ApprovalReview;
        ReadWaitingApprovals {} => InteractiveRead, WaitingApprovals;
        ReadNumberedCopies {} => InteractiveRead, NumberedCopies;
        /// Removes those copies (`remove`) or keeps them, and records the decision so the review
        /// never runs again.
        ResolveNumberedCopies { remove: bool } => SerializedWrite, NumberedCopiesResolved;
        /// What the cleanup of copies beside a harness's own plugin did; `None` once dismissed.
        ReadPluginDuplicateCleanup {} => InteractiveRead, PluginDuplicateCleanup;
        /// Records that the person saw that cleanup, so its notice never shows again.
        DismissPluginDuplicateCleanup {} => SerializedWrite, PluginDuplicateCleanupDismissed;
        /// Whether undoing Setup would change anything.
        ReadSetupUndo {} => InteractiveRead, SetupUndo;
        /// Gives the harness folders back as they were before Kitling, but for copies edited
        /// since.
        UndoSetup {} => SerializedWrite, SetupUndone;
        /// Records the answers given in Setup, before the harnesses are saved.
        RecordSetupChoices { choices: Vec<crate::setup::SetupChoice> } => SerializedWrite, SetupChoicesRecorded;
        ReadUpstream { query: crate::upstream::UpstreamQuery } => InteractiveRead, Upstream;
        RecordUpdateCheck {
            source_id: domain::identifiers::UpstreamSourceId,
            write: crate::upstream::UpdateCheckWrite,
        } => SerializedWrite, UpdateCheckRecorded;
        RecordMarketplaceFollow {
            write: crate::marketplace_follow::MarketplaceFollowWrite,
        } => SerializedWrite, MarketplaceFollowRecorded;
        RecordPublication {
            publication: Box<crate::publication::Publication>,
        } => SerializedWrite, PublicationRecorded;
        /// Forgets one publication (its folder is gone and the user removed the row). The clone
        /// is never touched.
        ForgetPublication {
            resource_id: ResourceId,
            clone_path: std::path::PathBuf,
        } => SerializedWrite, PublicationRecorded;
        ReadEvalRuns {
            resource_id: Option<ResourceId>,
            limit: usize,
        } => InteractiveRead, EvalRuns;
        ReadEvalLatestResults {} => InteractiveRead, EvalLatestResults;
        ReadEvalStoredResults {
            resource_id: ResourceId,
        } => InteractiveRead, EvalStoredResults;
        ReadEvalSkills {} => InteractiveRead, EvalSkills;
        ReadEvalRevision {
            resource_id: ResourceId,
            revision_id: RevisionId,
        } => InteractiveRead, EvalRevision;
        ReadEvalRevisions {
            revisions: Vec<(ResourceId, RevisionId)>,
        } => InteractiveRead, EvalRevisions;
        ReadEvalIncoming { resource_id: ResourceId } => InteractiveRead, EvalIncoming;
        SetEvalChecks {
            resource_id: ResourceId,
            checks: crate::eval_records::EvalChecks,
        } => SerializedWrite, EvalChecksRecorded;
        BeginEvalRun { begin: Box<crate::eval_records::EvalRunBegin> } => SerializedWrite, EvalRunBegun;
        RecordEvalTrial { trial: Box<crate::eval_records::EvalTrialWrite> } => SerializedWrite, EvalTrialRecorded;
        FinishEvalRun { end: crate::eval_records::EvalRunEnd } => SerializedWrite, EvalRunEnded;
        /// Marks each of `runs` still `running` as `interrupted`: runs found running that no
        /// eval lane runs, cut short by a quit or crash. One that recorded no trial is removed.
        InterruptEvalRuns { runs: Vec<domain::eval_run::EvalRunId> } => SerializedWrite, EvalRunsInterrupted;
        ClearEvalResults {} => SerializedWrite, EvalResultsCleared;
        ReadAgentEvalSpend { day: String } => InteractiveRead, AgentEvalSpend;
        RecordAgentEvalSpend {
            entry: crate::eval_records::AgentEvalSpendEntry,
        } => SerializedWrite, AgentEvalSpendRecorded;
        ReadEvalTrialStats {} => InteractiveRead, EvalTrialStats;
        ReadRecentLoads { now_ms: i64 } => InteractiveRead, RecentLoads;
        ReadMostUsedHarness { since_ms: i64 } => InteractiveRead, MostUsedHarness;
        ReadEvalTranscript {
            trial: crate::eval_records::TrialAddress,
        } => InteractiveRead, EvalTranscript;
        Mutate { mutation: LibraryMutation } => SerializedWrite, Mutation;
    }
    results {
        Completed { read_model: LibraryStatusReadModel } publishes read_model;
        SourceRefresh {
            read_model: LibraryStatusReadModel,
            result: SourceRefreshResult,
        } publishes read_model;
        PluginsObserved { changed: bool };
        PluginsAdopted { pass: crate::plugin_provision::PluginAdoptionPass };
        ActivityObserved {
            read_model: LibraryStatusReadModel,
            events_recorded: usize,
            state_changed: bool,
            pending_sources: Vec<UsageSourceChange>,
        } publishes read_model;
        Page { page: ResourcePage } stamps page;
        ResourceIds { resource_ids: Vec<ResourceId> };
        Resource { detail: Box<ResourceDetail> };
        ResourceResolution { resolution: ResourceResolution };
        ResourceDraft { draft: Option<ResourceDraft> };
        ResourceDrafts { drafts: Vec<ResourceDraft> };
        ResourceDraftPersisted { outcome: ResourceDraftWriteOutcome };
        ResourceDraftCleared { draft_id: DraftId, removed: bool };
        Revisions { resource_id: ResourceId, revisions: Vec<ResourceRevision> };
        RevisionFiles { files: RevisionFiles };
        RevisionChanges { changes: Box<crate::revision_changes::RevisionChanges> };
        ResourceActivity { activity: ResourceActivityReadModel };
        UsageOverview { overview: Box<UsageOverview> };
        TargetArtifactPreview { preview: TargetArtifactPreview };
        TargetInstallPlan { plan: TargetInstallPlan };
        LinkedInstallGroupPlan { plan: LinkedInstallGroupPlan };
        ResourceDeletionPlan { plan: ResourceDeletionPlan };
        RecoveryInspection { inspection: RecoveryInspection };
        ProjectTrust { summary: crate::project_trust::ProjectTrustSummary };
        InstallPreview {
            preview: Box<Result<crate::install_preview::InstallPreview, crate::install_preview::InstallRefusal>>,
        };
        ApprovalReview { review: Box<crate::install_preview::ApprovalReview> };
        WaitingApprovals { approvals: Box<crate::install_preview::WaitingApprovals> };
        Upstream { answer: Box<crate::upstream::UpstreamAnswer> };
        UpdateCheckRecorded { source_id: domain::identifiers::UpstreamSourceId };
        MarketplaceFollowRecorded {};
        NumberedCopies { copies: Vec<crate::read_models::NumberedCopy> };
        NumberedCopiesResolved { removed: usize };
        PluginDuplicateCleanup { cleanup: Option<crate::read_models::PluginDuplicateCleanup> };
        PluginDuplicateCleanupDismissed {};
        SetupUndo { available: bool };
        SetupUndone { undone: crate::setup::SetupUndone };
        SetupChoicesRecorded {};
        PublicationRecorded {};
        EvalSkills { skills: Vec<crate::eval_records::EvalSkill> };
        EvalRevision { revision: Box<crate::eval_records::EvalRevision> };
        EvalRevisions { revisions: crate::eval_records::EvalRevisionBatch };
        EvalIncoming { incoming: Option<Box<crate::eval_records::EvalIncoming>> };
        EvalChecksRecorded {};
        EvalRuns { runs: Vec<crate::eval_records::EvalRunRecord> };
        EvalLatestResults { results: crate::eval_records::LatestEvalResults };
        EvalStoredResults { arms: Vec<crate::eval_records::LatestEvalArm> };
        EvalRunBegun { run_id: domain::eval_run::EvalRunId };
        EvalTrialRecorded {};
        EvalRunEnded {};
        EvalRunsInterrupted { interrupted: usize };
        EvalResultsCleared { removed: usize };
        AgentEvalSpend { spent: crate::eval_records::AgentEvalSpend };
        AgentEvalSpendRecorded {};
        EvalTrialStats { stats: crate::eval_estimate::TrialStats };
        RecentLoads {
            loads: std::collections::BTreeMap<
                domain::identifiers::ResourceId,
                crate::eval_overview::RecentLoads,
            >,
        };
        MostUsedHarness { harness: Option<domain::harness::HarnessId> };
        EvalTranscript { transcript: Option<Vec<u8>> };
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

#[doc(hidden)]
pub enum ExecutionError<E> {
    Backend(E),
    Invalid(String),
    Unexpected,
}

#[allow(clippy::too_many_lines)]
fn execute_application<B: LibraryBackend>(
    backend: &mut B,
    library: &LibraryId,
    command: LibraryCommand,
    operation: &OperationContext,
) -> Result<ExecutionResult, ExecutionError<B::Error>> {
    check_actor(&command, operation)?;
    if operation.is_cancelled() {
        return Ok(ExecutionResult::Cancelled);
    }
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
            request.validate().map_err(invalid)?;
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
        LibraryCommand::ReadResourceForDelivery {
            resource_id,
            targets,
            ..
        } => completed(
            backend.read_resource_for_delivery(library, &resource_id, &targets, operation),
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
            backend.read_resource_draft(&resource_id, operation),
            |draft| ExecutionResult::ResourceDraft { draft },
        ),
        LibraryCommand::PersistResourceDraft { draft, .. } => completed(
            backend.persist_resource_draft(&draft, operation),
            |outcome| ExecutionResult::ResourceDraftPersisted { outcome },
        ),
        LibraryCommand::ClearResourceDraft { draft_id, .. } => completed(
            backend.clear_resource_draft(&draft_id, operation),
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
                return Err(invalid(format!(
                    "revision page limit must be between 1 and {MAX_RESOURCE_REVISION_PAGE_SIZE}, not {limit}"
                )));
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
        LibraryCommand::ReadTakenCopyChanges {
            resource_id,
            target_id,
            ..
        } => checked(
            backend.read_taken_copy_changes(library, &resource_id, &target_id, operation),
            |changes| {
                if changes.resource_id != resource_id {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::RevisionChanges {
                    changes: Box::new(changes),
                })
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
            request.validate().map_err(invalid)?;
            checked(
                backend.read_resource_activity(&request, operation),
                |activity| {
                    if activity.validate_for(&request).is_err() {
                        return Err(ExecutionError::Unexpected);
                    }
                    Ok(ExecutionResult::ResourceActivity { activity })
                },
            )
        }
        LibraryCommand::ReadUsageOverview { request, .. } => {
            request.validate().map_err(invalid)?;
            completed(
                backend.read_usage_evidence(&request, operation),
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
                backend.prepare_resource_deletion(&request, operation),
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
            backend.inspect_recovery(&operation_id, operation),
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
            backend.read_approval_review(&resource_id, operation),
            |review| {
                if review.resource_id != resource_id {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::ApprovalReview {
                    review: Box::new(review),
                })
            },
        ),
        LibraryCommand::ReadWaitingApprovals { .. } => {
            completed(backend.read_waiting_approvals(operation), |approvals| {
                ExecutionResult::WaitingApprovals {
                    approvals: Box::new(approvals),
                }
            })
        }
        LibraryCommand::ReadNumberedCopies { .. } => {
            completed(backend.read_numbered_copies(operation), |copies| {
                ExecutionResult::NumberedCopies { copies }
            })
        }
        LibraryCommand::ResolveNumberedCopies { remove, .. } => completed(
            backend.resolve_numbered_copies(library, remove, operation),
            |removed| ExecutionResult::NumberedCopiesResolved { removed },
        ),
        LibraryCommand::ReadPluginDuplicateCleanup { .. } => completed(
            backend.read_plugin_duplicate_cleanup(operation),
            |cleanup| ExecutionResult::PluginDuplicateCleanup { cleanup },
        ),
        LibraryCommand::DismissPluginDuplicateCleanup { .. } => {
            completed(backend.dismiss_plugin_duplicate_cleanup(operation), |()| {
                ExecutionResult::PluginDuplicateCleanupDismissed {}
            })
        }
        LibraryCommand::ReadSetupUndo { .. } => {
            completed(backend.read_setup_undo(operation), |available| {
                ExecutionResult::SetupUndo { available }
            })
        }
        LibraryCommand::UndoSetup { .. } => completed(backend.undo_setup(operation), |undone| {
            ExecutionResult::SetupUndone { undone }
        }),
        LibraryCommand::RecordSetupChoices { choices, .. } => {
            completed(backend.record_setup_choices(&choices, operation), |()| {
                ExecutionResult::SetupChoicesRecorded {}
            })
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
            checked(backend.read_upstream(&query, operation), |answer| {
                if !answer.answers(&query) {
                    return Err(ExecutionError::Unexpected);
                }
                Ok(ExecutionResult::Upstream {
                    answer: Box::new(answer),
                })
            })
        }
        LibraryCommand::RecordUpdateCheck {
            source_id, write, ..
        } => completed(
            backend.record_update_check(&source_id, &write, operation),
            move |()| ExecutionResult::UpdateCheckRecorded { source_id },
        ),
        LibraryCommand::RecordMarketplaceFollow { write, .. } => completed(
            backend.record_marketplace_follow(&write, operation),
            move |()| ExecutionResult::MarketplaceFollowRecorded {},
        ),
        LibraryCommand::RecordPublication { publication, .. } => {
            let write = crate::publication::PublicationWrite::Record(publication);
            completed(backend.record_publication(&write, operation), move |()| {
                ExecutionResult::PublicationRecorded {}
            })
        }
        LibraryCommand::ForgetPublication {
            resource_id,
            clone_path,
            ..
        } => {
            let write = crate::publication::PublicationWrite::Forget {
                resource_id,
                clone_path,
            };
            completed(backend.record_publication(&write, operation), move |()| {
                ExecutionResult::PublicationRecorded {}
            })
        }
        LibraryCommand::ReadEvalRuns {
            resource_id, limit, ..
        } => {
            if limit == 0 || limit > crate::eval_records::MAX_EVAL_RUNS_PER_READ {
                return Err(invalid(format!(
                    "an eval read takes 1 to {} runs, not {limit}",
                    crate::eval_records::MAX_EVAL_RUNS_PER_READ
                )));
            }
            completed(
                backend.read_eval_runs(resource_id.as_ref(), limit, operation),
                |runs| ExecutionResult::EvalRuns { runs },
            )
        }
        LibraryCommand::ReadEvalLatestResults { .. } => {
            completed(backend.read_eval_latest_results(operation), |results| {
                ExecutionResult::EvalLatestResults { results }
            })
        }
        LibraryCommand::ReadEvalStoredResults { resource_id, .. } => completed(
            backend.read_eval_stored_results(&resource_id, operation),
            |arms| ExecutionResult::EvalStoredResults { arms },
        ),
        LibraryCommand::ReadEvalSkills { .. } => {
            completed(backend.read_eval_skills(operation), |skills| {
                ExecutionResult::EvalSkills { skills }
            })
        }
        LibraryCommand::ReadEvalRevision {
            resource_id,
            revision_id,
            ..
        } => completed(
            backend.read_eval_revision(&resource_id, &revision_id, operation),
            |revision| ExecutionResult::EvalRevision {
                revision: Box::new(revision),
            },
        ),
        LibraryCommand::ReadEvalRevisions { revisions, .. } => completed(
            backend.read_eval_revisions(&revisions, operation),
            |revisions| ExecutionResult::EvalRevisions { revisions },
        ),
        LibraryCommand::ReadEvalIncoming { resource_id, .. } => completed(
            backend.read_eval_incoming(&resource_id, operation),
            |incoming| ExecutionResult::EvalIncoming {
                incoming: incoming.map(Box::new),
            },
        ),
        LibraryCommand::SetEvalChecks {
            resource_id,
            checks,
            ..
        } => completed(
            backend.set_eval_checks(&resource_id, &checks, operation),
            |()| ExecutionResult::EvalChecksRecorded {},
        ),
        // Runs, trials and ends are validated here, once; storage checks each against its run.
        LibraryCommand::BeginEvalRun { begin, .. } => {
            begin.validate().map_err(invalid)?;
            let run_id = begin.run_id.clone();
            completed(backend.begin_eval_run(&begin, operation), move |()| {
                ExecutionResult::EvalRunBegun { run_id }
            })
        }
        LibraryCommand::RecordEvalTrial { trial, .. } => {
            trial.validate().map_err(invalid)?;
            completed(backend.record_eval_trial(&trial, operation), |()| {
                ExecutionResult::EvalTrialRecorded {}
            })
        }
        LibraryCommand::FinishEvalRun { end, .. } => {
            end.validate().map_err(invalid)?;
            completed(backend.finish_eval_run(&end, operation), |()| {
                ExecutionResult::EvalRunEnded {}
            })
        }
        LibraryCommand::InterruptEvalRuns { runs, .. } => completed(
            backend.interrupt_eval_runs(&runs, operation),
            |interrupted| ExecutionResult::EvalRunsInterrupted { interrupted },
        ),
        LibraryCommand::ClearEvalResults { .. } => {
            completed(backend.clear_eval_results(operation), |removed| {
                ExecutionResult::EvalResultsCleared { removed }
            })
        }
        LibraryCommand::ReadAgentEvalSpend { day, .. } => {
            completed(backend.read_agent_eval_spend(&day, operation), |spent| {
                ExecutionResult::AgentEvalSpend { spent }
            })
        }
        LibraryCommand::RecordAgentEvalSpend { entry, .. } => {
            completed(backend.record_agent_eval_spend(&entry, operation), |()| {
                ExecutionResult::AgentEvalSpendRecorded {}
            })
        }
        LibraryCommand::ReadEvalTrialStats { .. } => {
            completed(backend.read_eval_trial_stats(operation), |stats| {
                ExecutionResult::EvalTrialStats { stats }
            })
        }
        LibraryCommand::ReadRecentLoads { now_ms, .. } => {
            completed(backend.read_recent_loads(now_ms, operation), |loads| {
                ExecutionResult::RecentLoads { loads }
            })
        }
        LibraryCommand::ReadMostUsedHarness { since_ms, .. } => completed(
            backend.read_most_used_harness(since_ms, operation),
            |harness| ExecutionResult::MostUsedHarness { harness },
        ),
        LibraryCommand::ReadEvalTranscript { trial, .. } => completed(
            backend.read_eval_transcript(&trial, operation),
            |transcript| ExecutionResult::EvalTranscript { transcript },
        ),
        LibraryCommand::Mutate { mutation, .. } => {
            let executable = match &mutation {
                LibraryMutation::DeleteResource { plan } => plan.is_executable(),
                LibraryMutation::DeleteResources { plans } => deletion_batch_is_executable(plans),
                LibraryMutation::TurnOff { resource_ids }
                | LibraryMutation::TurnOn { resource_ids }
                | LibraryMutation::TrashOffCopies { resource_ids }
                | LibraryMutation::UnkeepResources { resource_ids } => {
                    resource_set_is_bounded(resource_ids.iter())
                }
                LibraryMutation::KeepResources { resources } => {
                    resource_set_is_bounded(resources.iter().map(|kept| &kept.resource_id))
                }
                LibraryMutation::RemoveAvailability { plan } => plan.is_executable(),
                LibraryMutation::ClearActivityHistory { effective_at_ms } => *effective_at_ms >= 0,
                _ => true,
            };
            if !executable {
                return Err(invalid(MUTATION_REFUSED));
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

fn deletion_batch_is_executable(plans: &[crate::insights::deletion::ResourceDeletionPlan]) -> bool {
    resource_set_is_bounded(plans.iter().map(|plan| &plan.resource_id))
        && plans
            .iter()
            .all(crate::insights::deletion::ResourceDeletionPlan::is_executable)
}

fn resource_set_is_bounded<'id>(
    mut resource_ids: impl ExactSizeIterator<Item = &'id domain::identifiers::ResourceId>,
) -> bool {
    let count = resource_ids.len();
    let mut seen = std::collections::HashSet::with_capacity(count);
    (1..=crate::mutations::MAX_RESOURCES_PER_ACTION).contains(&count)
        && resource_ids.all(|resource_id| seen.insert(resource_id))
}

fn invalid<E>(error: impl std::fmt::Display) -> ExecutionError<E> {
    ExecutionError::Invalid(error.to_string())
}

const MUTATION_REFUSED: &str = "mutation is not executable for this input or actor";

/// Refuses the user's own decisions from every caller but the in-process app, before the backend
/// runs. Trust grants (`Access::Trust`) are among them, so no protocol, CLI, or agent caller can
/// trust, approve, or adopt files on the user's behalf: a command-line grant waits as a trust
/// request until the user approves it in the app. No protocol request becomes one of the others.
fn check_actor<E>(
    command: &LibraryCommand,
    operation: &OperationContext,
) -> Result<(), ExecutionError<E>> {
    let refusal = match command {
        LibraryCommand::ResolveNumberedCopies { .. } => "only the app may resolve numbered copies",
        LibraryCommand::DismissPluginDuplicateCleanup { .. } => {
            "only the app may dismiss the plugin duplicate cleanup"
        }
        LibraryCommand::UndoSetup { .. } => "only the app may undo Setup",
        LibraryCommand::RecordSetupChoices { .. } => "only the app may answer for Setup",
        LibraryCommand::RecordUpdateCheck { write, .. } if write.is_users_decision() => {
            "only the app may change source update preferences"
        }
        LibraryCommand::RecordMarketplaceFollow { write, .. } if write.is_users_decision() => {
            "only the app may change followed marketplaces"
        }
        LibraryCommand::RecordPublication { .. } => "only the app may record a publication",
        LibraryCommand::ForgetPublication { .. } => "only the app may forget a publication",
        LibraryCommand::Mutate { mutation, .. }
            if mutation.is_trust_grant() || mutation.is_app_only() =>
        {
            MUTATION_REFUSED
        }
        // Moving a changed copy to the Trash is the person's own confirmed decision.
        LibraryCommand::Mutate {
            mutation: LibraryMutation::RemoveAvailability { plan },
            ..
        } if plan.is_changed_copy_trash() => MUTATION_REFUSED,
        _ => return Ok(()),
    };
    if operation.actor() == &crate::operation::Actor::app() {
        return Ok(());
    }
    tracing::warn!(
        actor = operation.actor().as_str(),
        "refused a decision only the user makes from a caller other than the app"
    );
    Err(invalid(refusal))
}

/// Adapter Interface used by [`crate::coordinator::LibraryCoordinator`] after lifecycle admission.
///
/// Production Adapters get this through [`LibraryBackend`]. Focused implementations can admit
/// only the command families they support without implementing unrelated capabilities.
pub trait LibraryCommandExecutor: Send {
    type Error: std::error::Error + Send + Sync + 'static;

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

#[cfg(test)]
#[path = "actor_gate_tests.rs"]
mod actor_gate_tests;

#[cfg(test)]
mod tests {
    use super::OperationKind;

    /// The reads `LibraryRuntime::execute_direct` runs without the writer gate, so a CLI or MCP
    /// read never waits behind a write or a long scan. Every other command takes the gate: one
    /// classed as an interactive read would write ungated beside the write lane.
    const SKIP_THE_WRITER_GATE: &[OperationKind] = &[
        OperationKind::ReadResourcePage,
        OperationKind::ReadResourceIds,
        OperationKind::ReadResource,
        OperationKind::ReadResourceForDelivery,
        OperationKind::ReadResourceReview,
        OperationKind::ResolveResource,
        OperationKind::ReadResourceDraft,
        OperationKind::ReadResourceDrafts,
        OperationKind::ReadResourceRevisions,
        OperationKind::ReadRevisionFiles,
        OperationKind::ReadRevisionChanges,
        OperationKind::ReadTakenCopyChanges,
        OperationKind::ReadResourceActivity,
        OperationKind::ReadUsageOverview,
        OperationKind::ReadTargetArtifactPreview,
        OperationKind::PrepareInstallPlan,
        OperationKind::PrepareLinkedInstallPlan,
        OperationKind::PrepareResourceDeletion,
        OperationKind::InspectRecovery,
        OperationKind::ReadProjectTrust,
        OperationKind::PreviewInstall,
        OperationKind::ReadApprovalReview,
        OperationKind::ReadWaitingApprovals,
        OperationKind::ReadNumberedCopies,
        OperationKind::ReadPluginDuplicateCleanup,
        OperationKind::ReadSetupUndo,
        OperationKind::ReadUpstream,
        OperationKind::ReadEvalRuns,
        OperationKind::ReadEvalLatestResults,
        OperationKind::ReadEvalStoredResults,
        OperationKind::ReadEvalSkills,
        OperationKind::ReadEvalRevision,
        OperationKind::ReadEvalRevisions,
        OperationKind::ReadEvalIncoming,
        OperationKind::ReadAgentEvalSpend,
        OperationKind::ReadEvalTrialStats,
        OperationKind::ReadRecentLoads,
        OperationKind::ReadMostUsedHarness,
        OperationKind::ReadEvalTranscript,
    ];

    #[test]
    fn exactly_the_interactive_reads_skip_the_writer_gate() {
        for kind in OperationKind::ALL {
            assert_eq!(
                kind.is_interactive_read(),
                SKIP_THE_WRITER_GATE.contains(kind),
                "{kind:?}"
            );
        }
    }
}
