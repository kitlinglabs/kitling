//! The composition root of one open Library.
//!
//! [`LibraryRuntime::open`] builds the write, interactive, and maintenance backends, the engine
//! coordinator over them, the scheduler, and one execution context per lane. Hosts then choose
//! how lanes run:
//!
//! - The desktop drives each lane from its own executor: it waits on [`LibraryRuntime::wake`],
//!   takes work with [`LibraryScheduler::take_next_scheduled`], runs it with
//!   [`LibraryRuntime::execute_scheduled`] on a background thread, and publishes the outcome.
//! - A command-line host calls [`LibraryRuntime::execute`], which admits the command through the
//!   same scheduler and drives every lane synchronously until the Library is idle, including the
//!   automatic Harness delivery and reconciliation a committed mutation implies.

use crate::errors::{CommandFailure, SupervisorError};
use crate::execution::{
    ExecutionOutcome, LaneRuntime, OneShotResponse, PanicSettlement,
    content::ContentOutcome,
    execute_contained, execute_scheduled_library_work,
    harness_reconciliation::{
        ReconciliationOutcome, continue_reconciliation, resume_after_automatic_failure,
    },
    log_rejected_admission,
    maintenance::{
        MaintenanceOutcome, continue_activity, reconcile_after_plugin_change,
        requeue_plugin_observation, requeue_source_observation,
    },
    reads::ReadOutcome,
    source_check::SourceCheck,
    writes::{WriteOutcome, settle_command, settle_mutation},
};
use crate::outcomes::{LibraryMutationUpdate, LibraryStatusUpdate, MutationAnswer};
use crate::owner::OwnerGuard;
use crate::scheduling::{LibraryExecutionClass, LibraryScheduler, MutationRequest};
use async_channel::Receiver;
use engine::{
    commands::{CommandResult, LibraryCommand},
    config::CoordinatorConfig,
    contexts::{
        ContextCommand, ContextCommandResult, ContextMutation, ContextMutationOutcome,
        execute_context_command,
    },
    coordinator::LibraryCoordinator,
    errors::RequestError,
    ids::LibraryLocation,
    library_runtime::BackgroundLibraryMaintenance,
    operation::Actor,
    prompts::{
        PromptCommand, PromptCommandResult, PromptMutation, PromptMutationOutcome,
        execute_prompt_command,
    },
    responder::{self, Responder, Response},
};
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use library_backend::SqliteLibraryBackend;

/// The coordinator of an open Library, over the `SQLite` backend.
pub type BackendCoordinator = LibraryCoordinator<SqliteLibraryBackend>;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// The Library database schema this build creates and opens, as a problem report states it.
pub const LIBRARY_SCHEMA_VERSION: u32 = storage::library_store::DATABASE_SCHEMA_VERSION;

/// Direct jobs ([`LibraryRuntime::execute_direct`]) the coordinator admits concurrently, beside
/// the lanes' own slots.
const MAX_DIRECT_LIBRARY_JOBS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(3);

/// How long a direct job waits for a free slot before it fails as busy.
const DIRECT_ADMISSION_WAIT: Duration = Duration::from_secs(2);

/// Every lane, in the order a synchronous host drains them.
const LANES: [LibraryExecutionClass; 3] = [
    LibraryExecutionClass::SerializedWrite,
    LibraryExecutionClass::InteractiveRead,
    LibraryExecutionClass::Maintenance,
];

/// One open Library: coordinator, scheduler, and per-lane execution contexts.
pub struct LibraryRuntime {
    location: LibraryLocation,
    coordinator: Arc<BackendCoordinator>,
    scheduler: LibraryScheduler,
    /// Wake receivers in `interactive`, `write`, `maintenance` order.
    wake: [Receiver<()>; 3],
    /// Lane execution contexts in `interactive`, `write`, `maintenance` order.
    lanes: [LaneRuntime; 3],
    /// Serializes jobs that take the storage write session across lanes.
    writer_gate: Arc<Mutex<()>>,
    harness_configuration: HarnessConfiguration,
    harness_environment: HarnessEnvironment,
    source_references: Arc<crate::sources::SourceReferences>,
    /// The harness plugin inventory every lane shares (sources plan, Phase 8).
    plugins: library_backend::plugin_cache::PluginCache,
    /// The Evals overview's loaded heads, so a refresh doesn't read an unchanged head again.
    eval_heads: crate::evals::HeadCache,
    /// Exclusive ownership of the Library, released only when the last reference to this
    /// runtime drops, so a socket session still using it keeps the Library owned. Declared last
    /// so it outlives the backends above.
    owner: Option<OwnerGuard>,
}

/// How edits to Kitling's copies flow back: after the quiet period, unless agent writes are off
/// (Settings › Agent access), as saved in the support directory under the harnesses' `home`
/// (the process `HOME` in the app; a verify frame's own home under test, so a frame never reads
/// the real user's setting). The runtime's own tests observe without a clock to advance and
/// read no preference file, so there an edit is taken in on the observation that finds it.
fn runtime_edit_flow(home: Option<&Path>) -> library_backend::edit_flow::EditFlow {
    let flow = library_backend::edit_flow::EditFlow::default();
    if cfg!(test) {
        return flow.with_quiet_period(std::time::Duration::ZERO);
    }
    let home = home.map(Path::to_path_buf);
    flow.with_agent_writes(move || {
        let policy = home.as_deref().map_or_else(
            crate::preferences::load_agent_write_policy,
            crate::preferences::load_agent_write_policy_in,
        );
        policy == crate::preferences::AgentWritePolicy::On
    })
}

impl LibraryRuntime {
    /// Opens the Library at `location` for automatic delivery into the Harnesses
    /// `harness_configuration` enables under `harness_environment`.
    ///
    /// Opening does no Library I/O; the first refresh reads and, when needed, migrates the index.
    /// It reads no plugin record either: the host that drives delivery asks for the plugin
    /// observation ([`Self::request_plugin_observation`]) when it needs it.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError::CoordinatorUnavailable`] when the coordinator cannot be
    /// configured.
    pub fn open(
        location: LibraryLocation,
        harness_configuration: HarnessConfiguration,
        harness_environment: HarnessEnvironment,
    ) -> Result<Self, SupervisorError> {
        let (scheduler, interactive_wake, write_wake, maintenance_wake) = LibraryScheduler::new();
        let backend = SqliteLibraryBackend::with_harness_configuration(
            location.root.clone(),
            harness_environment.clone(),
            harness_configuration.clone(),
        )
        .with_plugin_changes(scheduler.plugin_changes())
        .with_own_harness_writes(scheduler.own_harness_writes())
        .with_awaited_delivery(scheduler.awaited_delivery())
        // Kitling can't tell a person's edit to a harness copy from an agent's, so with agent
        // writes off (Settings › Agent access) an edit asks instead of being taken in.
        .with_edit_flow(runtime_edit_flow(harness_environment.home_dir()));
        let plugins = backend.plugin_cache();
        let source_references = Arc::new(crate::sources::SourceReferences::default());
        let lane = || LaneRuntime {
            content_backend: Arc::new(Mutex::new(backend.fork_execution_lane())),
            harness_configuration: harness_configuration.clone(),
            harness_environment: harness_environment.clone(),
            source_references: Arc::clone(&source_references),
            library_root: location.root.clone(),
        };
        let lanes = [lane(), lane(), lane()];
        let interactive_backend = backend.fork_execution_lane();
        let maintenance_backend = backend.fork_execution_lane();
        // Never executes: a lane whose Adapter panicked continues on a fresh fork of it, with new
        // connections and the caches a reopen would start with.
        let unused_lane = backend.fork_execution_lane();
        // One reserved slot per lane, since each lane runs one job at a time.
        let config = CoordinatorConfig::new(LANES.len())
            .map_err(|error| SupervisorError::CoordinatorUnavailable(error.to_string()))?
            .with_direct_admission(MAX_DIRECT_LIBRARY_JOBS, DIRECT_ADMISSION_WAIT);
        let coordinator = Arc::new(
            LibraryCoordinator::with_runtime_backends(
                location.id.clone(),
                backend,
                interactive_backend,
                maintenance_backend,
                config,
            )
            .with_lane_reopen(move || unused_lane.fork_execution_lane()),
        );
        Ok(Self {
            location,
            coordinator,
            scheduler,
            wake: [interactive_wake, write_wake, maintenance_wake],
            lanes,
            writer_gate: Arc::new(Mutex::new(())),
            harness_configuration,
            harness_environment,
            source_references,
            plugins,
            eval_heads: crate::evals::HeadCache::default(),
            owner: None,
        })
    }

    /// Records this Library's git references in `git`'s cache whenever an install, resolve,
    /// Stop updates, or removal commits (see `crate::sources::SourceReferences`).
    pub fn track_source_references(&self, git: Arc<crate::git::sources::GitSources>) {
        self.source_references.track(git);
    }

    /// Ties the Library's ownership to this runtime: `owner` is released when the last
    /// reference to the runtime drops, not when whoever opened it lets go.
    #[must_use]
    pub fn with_owner(mut self, owner: OwnerGuard) -> Self {
        self.owner = Some(owner);
        self
    }

    /// Whether this runtime holds the Library's ownership lock.
    #[cfg(test)]
    #[must_use]
    pub(crate) const fn is_owner(&self) -> bool {
        self.owner.is_some()
    }

    #[must_use]
    pub const fn location(&self) -> &LibraryLocation {
        &self.location
    }

    #[must_use]
    pub const fn coordinator(&self) -> &Arc<BackendCoordinator> {
        &self.coordinator
    }

    #[must_use]
    pub const fn scheduler(&self) -> &LibraryScheduler {
        &self.scheduler
    }

    pub(crate) const fn eval_heads(&self) -> &crate::evals::HeadCache {
        &self.eval_heads
    }

    /// Admits a read of the harness plugin records, which a lane runs outside any mutation.
    /// Delivery to a harness that can load plugins waits for the first one, so a host that
    /// drives delivery asks for it before any mutation can deliver: the app when it opens the
    /// Library, a command-line host before each mutation.
    pub fn request_plugin_observation(&self) {
        log_rejected_admission(
            self.scheduler.enqueue_plugin_observation(),
            "plugin_observation",
        );
    }

    /// Whether a plugin observation has committed. Reads no file.
    #[must_use]
    pub fn plugins_observed(&self) -> bool {
        self.plugins.is_observed()
    }

    #[must_use]
    pub const fn harness_configuration(&self) -> &HarnessConfiguration {
        &self.harness_configuration
    }

    #[must_use]
    pub const fn harness_environment(&self) -> &HarnessEnvironment {
        &self.harness_environment
    }

    /// The channel that signals `class` has admitted work. A lane driver waits on it, then takes
    /// work until the class is empty.
    #[must_use]
    pub fn wake(&self, class: LibraryExecutionClass) -> Receiver<()> {
        self.wake[class as usize].clone()
    }

    /// Executes one job taken from `class` on the calling thread, holding the writer gate when
    /// the job needs the storage write session. A panic is contained into the outcome that
    /// settles what the job owed (see `PanicSettlement`), or [`ExecutionOutcome::Panicked`].
    ///
    /// `activity_initialized` is whether this lane already completed a usage observation; the
    /// first one may initialize token footprints under the write session.
    #[must_use]
    pub fn execute_scheduled(
        &self,
        class: LibraryExecutionClass,
        work: crate::scheduling::ScheduledLibraryWork,
        activity_initialized: bool,
    ) -> ExecutionOutcome {
        let _writer_guard = work.requires_writer_gate(activity_initialized).then(|| {
            self.writer_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        });
        execute_contained(PanicSettlement::for_work(&work), || {
            execute_scheduled_library_work(
                &self.coordinator,
                work,
                &self.scheduler,
                &self.lanes[class as usize],
            )
        })
    }

    /// Executes `command` and returns its result once the Library is idle again.
    ///
    /// A `Mutate` command is admitted through the serialized write FIFO like any desktop
    /// mutation: its generation field is ignored in favor of the generation current when the
    /// write runs, a committed create delivers the new Resource into every enabled, detected
    /// Harness, and the Harness reconciliation the commit implies runs before this returns. Any
    /// other command runs on the write backend under the writer gate. The caller's thread drives
    /// every lane; nothing else may drive this runtime's lanes concurrently.
    ///
    /// # Errors
    ///
    /// Returns the request's failure, [`RequestError::Busy`] when the write queue is full, or
    /// [`RequestError::Cancelled`] when the runtime closed before answering.
    pub fn execute(&self, command: LibraryCommand) -> Result<CommandResult, CommandFailure> {
        self.execute_as(command, Actor::app())
    }

    /// [`Self::execute`] on behalf of `actor`, which the ledger records for every mutation.
    ///
    /// # Errors
    ///
    /// See [`Self::execute`].
    pub fn execute_as(
        &self,
        command: LibraryCommand,
        actor: Actor,
    ) -> Result<CommandResult, CommandFailure> {
        let result = match command {
            LibraryCommand::Mutate { mutation, .. } => {
                let response = self.submit_mutation(mutation, actor)?;
                self.run_until_idle();
                response
                    .try_recv()
                    .unwrap_or_else(|| Err(RequestError::Cancelled.into()))
                    .map(|answer| answer.result)
            }
            command => self.execute_direct(command, actor),
        };
        self.run_until_idle();
        result
    }

    /// Runs a non-mutation command on the calling thread without driving any lane. Safe while
    /// another host drives the lanes. Interactive reads run on the interactive backend without
    /// the writer gate, so they never wait behind a write or a long scan; anything else (a
    /// draft write) takes the gate.
    ///
    /// Direct commands have their own admission budget, apart from the lanes' slots. When it is
    /// full the call blocks for up to [`DIRECT_ADMISSION_WAIT`] for a slot, so it must run on a
    /// background thread, never a UI thread.
    ///
    /// # Errors
    ///
    /// Returns the command's classified failure, `busy` when no direct slot freed in time.
    pub fn execute_direct(
        &self,
        command: LibraryCommand,
        actor: Actor,
    ) -> Result<CommandResult, CommandFailure> {
        let _writer_guard = (!is_interactive_read(&command)).then(|| {
            self.writer_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
        });
        // A gated command waits for its slot while holding the gate. That cannot deadlock: lane
        // and direct jobs alike take the gate, if at all, before their slot, so no slot holder
        // waits for the gate. The wait is bounded besides.
        self.coordinator
            .execute_direct_as(command, actor)
            .map_err(|error| CommandFailure::from_coordinator(&error))
    }

    /// Admits a Library, Prompt or Context mutation to the serialized write FIFO on behalf of
    /// `actor` and returns the pending answer. Whoever drives the write lane answers it.
    ///
    /// # Errors
    ///
    /// Returns a `busy` failure when the write queue is full or closed.
    pub fn submit_mutation<T: SubmittedMutation>(
        &self,
        mutation: T,
        actor: Actor,
    ) -> Result<Response<T::Answer, T::Error>, T::Error> {
        let (responder, response) = responder::channel();
        if self
            .scheduler
            .enqueue_mutation(mutation.into_request(actor, responder))
        {
            Ok(response)
        } else {
            Err(write_queue_full().into())
        }
    }

    /// Runs a Prompt read on the calling thread against the interactive lane's content backend.
    ///
    /// # Errors
    ///
    /// Returns the classified content failure.
    pub fn read_prompts(
        &self,
        command: PromptCommand,
    ) -> Result<PromptCommandResult, SupervisorError> {
        let mut backend = self.lanes[0]
            .content_backend
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        execute_prompt_command(&mut *backend, command)
            .map_err(|error| SupervisorError::content(&error))
    }

    /// Runs a Context read on the calling thread against the interactive lane's content backend.
    ///
    /// # Errors
    ///
    /// Returns the classified content failure.
    pub fn read_contexts(
        &self,
        command: ContextCommand,
    ) -> Result<ContextCommandResult, SupervisorError> {
        let mut backend = self.lanes[0]
            .content_backend
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        execute_context_command(&mut *backend, command)
            .map_err(|error| SupervisorError::content(&error))
    }

    /// Drives every lane on the calling thread until no admitted work remains, settling each
    /// outcome's scheduler follow-ups. Outcomes that only feed UI observers are dropped.
    pub fn run_until_idle(&self) {
        let mut activity_initialized = false;
        loop {
            let mut progressed = false;
            for class in LANES {
                while let Some(work) = self.scheduler.take_next_scheduled(class) {
                    progressed = true;
                    let source_check = SourceCheck::begin(&self.scheduler, &work);
                    let is_activity = matches!(
                        &work,
                        crate::scheduling::ScheduledLibraryWork::Maintenance(
                            BackgroundLibraryMaintenance::Activity(_)
                        )
                    );
                    let outcome = self.execute_scheduled(class, work, activity_initialized);
                    activity_initialized |= is_activity && outcome.is_activity();
                    if let Some(source_check) = source_check {
                        source_check.finish(&self.scheduler, &tracing::Span::none(), &outcome);
                    }
                    self.settle_headless(outcome);
                }
            }
            if !progressed {
                return;
            }
        }
    }

    /// Settles an outcome without UI observers: answers responders and queues continuations.
    fn settle_headless(&self, outcome: ExecutionOutcome) {
        match outcome {
            ExecutionOutcome::Read(ReadOutcome::Response(response))
            | ExecutionOutcome::Write(WriteOutcome::Response(response)) => {
                OneShotResponse::deliver(response);
            }
            ExecutionOutcome::Write(WriteOutcome::Mutation {
                result_sender,
                update,
                inline_delivery,
                ..
            }) => settle_mutation(&self.scheduler, &result_sender, update, inline_delivery),
            ExecutionOutcome::Write(WriteOutcome::Command {
                responder,
                result,
                delivery,
                reconciliation,
            }) => settle_command(&self.scheduler, responder, result, delivery, reconciliation),
            ExecutionOutcome::Content(outcome) => settle_content(outcome),
            ExecutionOutcome::Maintenance(outcome) => self.settle_maintenance(outcome),
            ExecutionOutcome::Reconciliation(outcome) => self.settle_reconciliation(outcome),
            ExecutionOutcome::Read(_)
            | ExecutionOutcome::Superseded
            | ExecutionOutcome::Panicked => {}
        }
    }

    fn settle_maintenance(&self, outcome: MaintenanceOutcome) {
        // A headless host shows nothing to refresh.
        let _ = reconcile_after_plugin_change(&self.scheduler);
        match outcome {
            MaintenanceOutcome::Reconciled {
                read_model,
                source,
                plugin_failed,
            } => {
                if source.is_some() {
                    crate::execution::maintenance::source_observation_completed(&self.scheduler);
                }
                if matches!(read_model, Some(LibraryStatusUpdate::Updated(_))) {
                    self.scheduler.mark_initial_indexed_ready();
                }
                if plugin_failed
                    && let Some(delay) =
                        crate::execution::maintenance::plugin_retry(&self.scheduler)
                {
                    // Retries are bounded: the plugin cache stops waiting after a few.
                    std::thread::sleep(delay);
                    requeue_plugin_observation(&self.scheduler);
                }
            }
            MaintenanceOutcome::Activity {
                pending_sources, ..
            } => continue_activity(&self.scheduler, pending_sources),
            MaintenanceOutcome::SourceObservationSuperseded(request) => {
                // Backs off while writes keep superseding it (250 ms doubling to 2 s).
                std::thread::sleep(crate::execution::maintenance::source_observation_retry(
                    &self.scheduler,
                ));
                requeue_source_observation(&self.scheduler, request);
            }
            MaintenanceOutcome::PluginObservationSuperseded => {
                requeue_plugin_observation(&self.scheduler);
            }
            // Its delivery and any further run were admitted as it ran.
            MaintenanceOutcome::PluginsAdopted { .. } => {}
        }
    }

    fn settle_reconciliation(&self, outcome: ReconciliationOutcome) {
        let lane = outcome.lane();
        match outcome {
            ReconciliationOutcome::Step { next } => {
                if let Some(next) = next {
                    continue_reconciliation(&self.scheduler, next);
                }
            }
            ReconciliationOutcome::Retry { request, delay } => {
                // Bounded per position: `MAX_STALE_READS` stale reads at 50 ms, then the transient
                // budget's three backoffs (250 ms to 1 s), then the position is skipped.
                std::thread::sleep(delay);
                log_rejected_admission(
                    self.scheduler
                        .enqueue_harness_reconciliation_request(request),
                    "reconciliation_retry",
                );
            }
            ReconciliationOutcome::AutomaticMutation {
                update,
                resume,
                target_id,
            } => match *update {
                LibraryMutationUpdate::Completed { .. } => {
                    continue_reconciliation(
                        &self.scheduler,
                        resume.after_automatic_target(target_id),
                    );
                }
                LibraryMutationUpdate::Error(error) => continue_reconciliation(
                    &self.scheduler,
                    resume_after_automatic_failure(&error, &resume, target_id),
                ),
            },
        }
        // After any continuation or retry is queued, so the pass ends (and logs its summary)
        // only once nothing of it remains.
        self.scheduler.settle_harness_reconciliation(lane);
    }

    /// Holds the writer gate, as a long write or scan does.
    #[cfg(test)]
    pub(crate) fn hold_writer_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.writer_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Closes the scheduler so lane drivers and pending waits stop, and closes the coordinator:
    /// active operations are asked to cancel and no new one is admitted.
    pub fn close(&self) {
        self.coordinator.close();
        self.scheduler.close();
    }
}

/// Whether `command` only reads through the interactive adapter. The list is explicit so a
/// command added later takes the writer gate until it is known to be a read.
const fn is_interactive_read(command: &LibraryCommand) -> bool {
    matches!(
        command,
        LibraryCommand::ReadResourcePage { .. }
            | LibraryCommand::ReadResourceIds { .. }
            | LibraryCommand::ReadResource { .. }
            | LibraryCommand::ReadResourceReview { .. }
            | LibraryCommand::ResolveResource { .. }
            | LibraryCommand::ReadResourceDraft { .. }
            | LibraryCommand::ReadResourceDrafts { .. }
            | LibraryCommand::ReadResourceRevisions { .. }
            | LibraryCommand::ReadRevisionFiles { .. }
            | LibraryCommand::ReadRevisionChanges { .. }
            | LibraryCommand::ReadResourceActivity { .. }
            | LibraryCommand::ReadUsageOverview { .. }
            | LibraryCommand::ReadEvalRuns { .. }
            | LibraryCommand::ReadEvalLatestResults { .. }
            | LibraryCommand::ReadEvalStoredResults { .. }
            | LibraryCommand::ReadEvalSkills { .. }
            | LibraryCommand::ReadEvalRevision { .. }
            | LibraryCommand::ReadEvalIncoming { .. }
            | LibraryCommand::ReadEvalTranscript { .. }
            | LibraryCommand::ReadMostUsedHarness { .. }
            | LibraryCommand::ReadRecentLoads { .. }
            | LibraryCommand::ReadTargetArtifactPreview { .. }
            | LibraryCommand::PrepareInstallPlan { .. }
            | LibraryCommand::PrepareLinkedInstallPlan { .. }
            | LibraryCommand::PrepareResourceDeletion { .. }
            | LibraryCommand::InspectRecovery { .. }
            // An install preview reads the Library and the snapshot it is given; it writes
            // nothing, so it never queues behind a long write or scan.
            | LibraryCommand::ReadUpstream {
                query: engine::upstream::UpstreamQuery::PreviewInstall { .. },
                ..
            }
    )
}

/// A mutation [`LibraryRuntime::submit_mutation`] admits, and the answer it resolves to.
pub trait SubmittedMutation {
    type Answer;
    type Error: From<RequestError>;

    /// Wraps the mutation as the write-lane request that answers `responder`.
    fn into_request(
        self,
        actor: Actor,
        responder: Responder<Self::Answer, Self::Error>,
    ) -> MutationRequest;
}

impl SubmittedMutation for engine::mutations::LibraryMutation {
    type Answer = MutationAnswer;
    type Error = CommandFailure;

    fn into_request(
        self,
        actor: Actor,
        responder: Responder<MutationAnswer, CommandFailure>,
    ) -> MutationRequest {
        MutationRequest::Command {
            mutation: self,
            actor,
            responder,
        }
    }
}

impl SubmittedMutation for PromptMutation {
    type Answer = PromptMutationOutcome;
    type Error = SupervisorError;

    fn into_request(
        self,
        actor: Actor,
        result_sender: Responder<PromptMutationOutcome, SupervisorError>,
    ) -> MutationRequest {
        MutationRequest::Prompt {
            mutation: self,
            actor,
            result_sender,
        }
    }
}

impl SubmittedMutation for ContextMutation {
    type Answer = ContextMutationOutcome;
    type Error = SupervisorError;

    fn into_request(
        self,
        actor: Actor,
        result_sender: Responder<ContextMutationOutcome, SupervisorError>,
    ) -> MutationRequest {
        MutationRequest::Context {
            mutation: self,
            actor,
            result_sender,
        }
    }
}

fn write_queue_full() -> RequestError {
    RequestError::Busy {
        reason: "the library write queue is full".to_owned(),
    }
}

/// Answers content mutations; content reads only feed UI query observers.
fn settle_content(outcome: ContentOutcome) {
    match outcome {
        ContentOutcome::PromptMutation {
            result_sender,
            result,
        } => crate::execution::answer(result_sender, result),
        ContentOutcome::ContextMutation {
            result_sender,
            result,
        } => crate::execution::answer(result_sender, result),
        ContentOutcome::PromptCommand(_) | ContentOutcome::ContextCommand(_) => {}
    }
}
