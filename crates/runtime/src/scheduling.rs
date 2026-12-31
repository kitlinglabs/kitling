//! Per-library admission for coordinator work.
//!
//! One mailbox lock guards all pending work: FIFO mutation ordering and latest-wins observation
//! coalescing (`pending`), content reads, Harness reconciliation, and automatic work. Independent
//! wake lanes keep interactive reads, serialized writes, and background maintenance from occupying
//! one another's executor. Eval runs, which take minutes and spawn harness processes, have a
//! lane of their own (`eval_lane`): admission for one run per Library, outside the coordinator.

pub mod eval_lane;
mod pending;

use crate::errors::{CommandFailure, SupervisorError};
use crate::outcomes::LibraryMutationUpdate;
use crate::reconciliation_request::{HarnessReconciliationRequest, HarnessReconciliationScope};
use async_channel::{Receiver, Sender, TrySendError};
use domain::identifiers::ResourceId;
use engine::ids::LibraryId;
use engine::{
    contexts::{ContextCommand, ContextMutation, ContextMutationOutcome},
    library_runtime::{
        BackgroundLibraryMaintenance, InteractiveLibraryRead, ResourceDeletionPlansRequest,
        ResourceDraftReadRequest, ResourceDraftWriteRequest, ResourceHeadsRequest,
        ResourceRevisionRequest, RevisionFilesRequest, SerializedLibraryWrite,
        SourceRefreshRequest,
    },
    mutations::LibraryMutation,
    operation::Actor,
    prompts::{PromptCommand, PromptMutation, PromptMutationOutcome},
    queries::ResourcePageRequest,
    responder::Responder,
    usage::ActivityScanRequest,
};
use library_backend::awaited_delivery::SharedAwaitedDelivery;
use pending::{FairTurns, MaintenanceSlots, PendingLibraryWork};
use std::{
    collections::VecDeque,
    future::Future,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use storage::library_store::AwaitedDelivery;

pub type SubscriberId = u64;

pub const MAX_PENDING_MUTATIONS: usize = 32;
const MAX_PENDING_DRAFTS: usize = 32;
const MAX_PENDING_KEYED_READS: usize = 32;
const WORK_WAKE_CAPACITY: usize = 1;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ResourceMutationId(u64);

impl ResourceMutationId {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

static NEXT_BATCH_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn observation_span(trigger: &'static str, library: Option<&LibraryId>) -> tracing::Span {
    tracing::info_span!(
        "supervisor.observation_request",
        request_id = %uuid::Uuid::new_v4(),
        trigger,
        library = ?library,
    )
}

struct WorkBatch {
    id: u64,
    span: tracing::Span,
    queued_at: std::time::Instant,
    requests: usize,
}

const MAX_PENDING_CONTENT_READS: usize = 64;
const MAX_PENDING_HARNESS_RECONCILIATIONS: usize = 128;
const MAX_PENDING_AUTOMATIC_MUTATIONS: usize = 128;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SourceCheckProgress {
    pub operation_id: u64,
    pub running: bool,
    pub pending: bool,
    pub last_outcome: Option<SourceCheckOutcome>,
}

#[derive(Clone, Copy, Debug, Default)]
struct SourceCheckRun {
    operation_id: u64,
    running: bool,
    last_outcome: Option<SourceCheckOutcome>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceCheckOutcome {
    Completed,
    Failed,
    Discarded,
}

#[derive(Clone)]
pub struct LibraryScheduler {
    mailbox: Arc<Mutex<LibraryRuntimeMailbox>>,
    interactive_wake: Sender<()>,
    write_wake: Sender<()>,
    maintenance_wake: Sender<()>,
    // Never carries a message. Closing it is the teardown signal for tasks, such as the watch
    // task, that do not wait on a lane wake channel.
    shutdown: (Sender<()>, Receiver<()>),
    plugin_changes: library_backend::plugin_cache::PluginChanges,
    own_harness_writes: library_backend::own_writes::OwnHarnessWrites,
    awaited_delivery: SharedAwaitedDelivery,
    taken_names: library_backend::taken_names::TakenNames,
    project_changes: library_backend::project_changes::ProjectChanges,
    adopted_edits: library_backend::adopted_edits::AdoptedEdits,
    superseded_source_observations: Arc<std::sync::atomic::AtomicU32>,
    eval: eval_lane::EvalLane,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Delay {
    Elapsed,
    Shutdown,
}

/// Waits for `timer` unless the scheduler closes first (see [`LibraryScheduler::shutdown_signal`]).
///
/// Debounce and retry timers race teardown through this so a pending wait cannot keep an owned
/// task alive past its host's bounded shutdown window. The timer is any executor's future.
pub async fn delay_unless_shutdown(
    shutdown: &Receiver<()>,
    timer: impl Future<Output = ()>,
) -> Delay {
    use std::task::Poll;

    let mut stopped = std::pin::pin!(shutdown.recv());
    let mut timer = std::pin::pin!(timer);
    std::future::poll_fn(|context| {
        if stopped.as_mut().poll(context).is_ready() {
            return Poll::Ready(Delay::Shutdown);
        }
        if timer.as_mut().poll(context).is_ready() {
            return Poll::Ready(Delay::Elapsed);
        }
        Poll::Pending
    })
    .await
}

/// Watcher-driven usage observations are trailing-debounced.
///
/// They debounce separately from canonical Library refreshes. Agents append JSONL continuously while streaming, so a short debounce would rescan
/// usage evidence several times per second; the max wait still bounds staleness under a steady
/// stream of writes.
pub const ACTIVITY_DEBOUNCE_DELAY: Duration = Duration::from_secs(3);
pub const ACTIVITY_DEBOUNCE_MAX_WAIT: Duration = Duration::from_secs(30);

pub const HELD_SOURCE_QUIET_DELAY: Duration = Duration::from_secs(2);
pub const HELD_SOURCE_MAX_WAIT: Duration = Duration::from_secs(30);

pub trait DebouncedRequest {
    const QUIET: Duration;
    const MAX_WAIT: Duration;

    fn merge_into(&mut self, other: Self);
}

impl DebouncedRequest for ActivityScanRequest {
    const QUIET: Duration = ACTIVITY_DEBOUNCE_DELAY;
    const MAX_WAIT: Duration = ACTIVITY_DEBOUNCE_MAX_WAIT;

    fn merge_into(&mut self, other: Self) {
        self.merge(other);
    }
}

impl DebouncedRequest for SourceRefreshRequest {
    const QUIET: Duration = HELD_SOURCE_QUIET_DELAY;
    const MAX_WAIT: Duration = HELD_SOURCE_MAX_WAIT;

    fn merge_into(&mut self, other: Self) {
        self.merge(other);
    }
}

#[derive(Debug)]
pub struct ActivityDebounce<R = ActivityScanRequest> {
    pending: Option<PendingActivity<R>>,
}

impl<R> Default for ActivityDebounce<R> {
    fn default() -> Self {
        Self { pending: None }
    }
}

#[derive(Debug)]
struct PendingActivity<R> {
    request: R,
    first_at: Instant,
    last_at: Instant,
}

impl<R: DebouncedRequest> ActivityDebounce<R> {
    pub fn record(&mut self, request: R, now: Instant) {
        match &mut self.pending {
            Some(pending) => {
                pending.request.merge_into(request);
                pending.last_at = now;
            }
            None => {
                self.pending = Some(PendingActivity {
                    request,
                    first_at: now,
                    last_at: now,
                });
            }
        }
    }

    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    #[must_use]
    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|pending| (pending.last_at + R::QUIET).min(pending.first_at + R::MAX_WAIT))
    }

    pub fn take_due(&mut self, now: Instant) -> Option<R> {
        if self.deadline()? > now {
            return None;
        }
        self.take_pending()
    }

    pub fn take_pending(&mut self) -> Option<R> {
        self.pending.take().map(|pending| pending.request)
    }
}

#[derive(Default)]
struct AlternatingTurn {
    prefer_secondary: bool,
}

impl AlternatingTurn {
    const fn next_prefers_secondary(&mut self) -> bool {
        let prefer = self.prefer_secondary;
        self.prefer_secondary = !self.prefer_secondary;
        prefer
    }
}

struct LibraryRuntimeMailbox {
    pending: PendingLibraryWork<MutationRequest>,
    content_reads: VecDeque<ContentReadRequest>,
    harness_reconciliations: VecDeque<HarnessReconciliationRequest>,
    harness_reconciliation_generation: u64,
    automatic_mutations: VecDeque<AutomaticHarnessMutation>,
    content_read_turn: AlternatingTurn,
    reconciliation_turn: AlternatingTurn,
    write_turns: FairTurns,
    initial_observation: InitialObservationState,
    batches: [Option<WorkBatch>; 3],
    automatic_paused: bool,
    source_check: SourceCheckRun,
    automatic: MaintenanceSlots,
    initial_background: InitialBackgroundState,
    closed: bool,
    reconciliation_step: Option<HarnessReconciliationScope>,
    /// Steps to try again once their delay, spent off the maintenance lane, is over.
    held_retries: Vec<HarnessReconciliationScope>,
    automatic_install: Option<RunningAutomaticMutation>,
    committed_delivery: Option<HarnessReconciliationScope>,
    reconciliation_tally: ReconciliationTally,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReconciliationTally {
    pub delivered: u32,
    pub left_alone: u32,
    pub failed: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconciledTarget {
    Delivered,
    LeftAlone,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitialBackgroundState {
    Pending,
    Requested,
    Admitted,
}

impl LibraryRuntimeMailbox {
    fn admit_initial_background(&mut self) {
        self.initial_background = InitialBackgroundState::Admitted;
        self.merge_automatic(false, None, Some(ActivityScanRequest::full_scan()));
    }

    fn merge_automatic(
        &mut self,
        refresh: bool,
        sources: Option<SourceRefreshRequest>,
        activity: Option<ActivityScanRequest>,
    ) {
        if refresh || sources.is_some() {
            self.automatic.merge_reconcile(refresh, sources);
        }
        if let Some(activity) = activity {
            self.automatic.merge_activity(activity);
        }
    }

    fn take_automatic_maintenance(&mut self) -> Option<BackgroundLibraryMaintenance> {
        if self.automatic_paused {
            return None;
        }
        self.automatic.take()
    }

    fn take_serialized_write(&mut self) -> Option<ScheduledLibraryWork> {
        let Self {
            pending,
            automatic_mutations,
            write_turns,
            automatic_paused,
            ..
        } = self;
        write_turns.take(
            || {
                pending
                    .take_serialized_write()
                    .map(ScheduledLibraryWork::SerializedWrite)
            },
            || {
                if *automatic_paused {
                    return None;
                }
                automatic_mutations
                    .pop_front()
                    .map(ScheduledLibraryWork::AutomaticHarnessMutation)
            },
        )
    }

    /// [`LibraryScheduler::leave_to_automatic_mutation`].
    fn leave_to_automatic_mutation(&mut self, resource_id: &ResourceId, target_id: &str) -> bool {
        let running = self
            .automatic_install
            .as_mut()
            .filter(|running| {
                running.target_id == target_id && running.resource_id.as_ref() == Some(resource_id)
            })
            .map(|running| &mut running.left_by_another_pass);
        let left = running.or_else(|| {
            self.automatic_mutations
                .iter_mut()
                .find(|queued| queued.writes(resource_id, target_id))
                .map(|queued| &mut queued.left_by_another_pass)
        });
        left.map(|left| *left = true).is_some()
    }

    fn admit_harness_reconciliation(&mut self, mut request: HarnessReconciliationRequest) {
        if request
            .scheduler_generation
            .is_some_and(|generation| generation < self.harness_reconciliation_generation)
        {
            // A replacement full pass also supersedes continuations returning
            // from the write lane after that replacement has started.
            return;
        }
        if self
            .harness_reconciliations
            .iter()
            .any(|queued| queued == &request || queued.subsumes(&request))
        {
            return;
        }
        self.harness_reconciliations
            .retain(|queued| !request.subsumes(queued));
        if self
            .harness_reconciliations
            .iter_mut()
            .any(|queued| queued.merge_selected_resources(&request))
        {
            return;
        }
        if self.harness_reconciliations.len() >= MAX_PENDING_HARNESS_RECONCILIATIONS {
            // One full pass covers this request and every queued one, so no commit goes
            // undelivered.
            self.harness_reconciliations.clear();
            request = HarnessReconciliationRequest::all_active();
        }
        if request.scheduler_generation.is_none()
            && matches!(request.scope, HarnessReconciliationScope::AllActive)
        {
            self.harness_reconciliation_generation += 1;
        }
        request.scheduler_generation = Some(self.harness_reconciliation_generation);
        self.harness_reconciliations.push_back(request);
    }

    fn awaited_delivery(&self) -> AwaitedDelivery {
        if self.automatic_paused || self.closed {
            return AwaitedDelivery::Nothing;
        }
        let scopes = self
            .harness_reconciliations
            .iter()
            .map(|request| &request.scope)
            .chain(
                self.automatic_mutations
                    .iter()
                    .map(|mutation| &mutation.resume.scope),
            )
            .chain(&self.reconciliation_step)
            .chain(&self.held_retries)
            .chain(
                self.automatic_install
                    .as_ref()
                    .map(|running| &running.scope),
            )
            .chain(&self.committed_delivery);
        let mut resource_ids = Vec::new();
        for scope in scopes {
            match scope {
                HarnessReconciliationScope::Harness(_) | HarnessReconciliationScope::AllActive => {
                    return AwaitedDelivery::Everything;
                }
                HarnessReconciliationScope::Resource(resource_id) => {
                    resource_ids.push(resource_id.clone());
                }
                HarnessReconciliationScope::SelectedResources(selected) => {
                    resource_ids.extend(selected.iter().cloned());
                }
            }
        }
        if resource_ids.is_empty() {
            return AwaitedDelivery::Nothing;
        }
        resource_ids.sort();
        resource_ids.dedup();
        AwaitedDelivery::Resources(resource_ids.into())
    }

    fn reconciliation_busy(&self) -> bool {
        self.reconciliation_step.is_some()
            || self.automatic_install.is_some()
            || !self.held_retries.is_empty()
            || !self.harness_reconciliations.is_empty()
            || !self.automatic_mutations.is_empty()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryExecutionClass {
    InteractiveRead,
    SerializedWrite,
    Maintenance,
}

impl ScheduledLibraryWork {
    /// Whether this job must exclude other writers for its whole execution.
    ///
    /// The storage write session is a non-blocking file lock: a second in-process writer is
    /// rejected instead of waiting. User writes and maintenance whose commit takes that session
    /// (index refresh repair, missing-source status publication) therefore stay serialized here.
    /// Usage observations commit through `SQLite`, which serializes their short commits itself, so
    /// once the lane's one-time token-footprint initialization has run they no longer hold the
    /// gate across their long evidence scan. Harness reconciliation only plans; its installs are
    /// queued to the write lane.
    #[must_use]
    pub const fn requires_writer_gate(&self, activity_initialized: bool) -> bool {
        match self {
            Self::SerializedWrite(_)
            | Self::AutomaticHarnessMutation(_)
            | Self::Maintenance(
                BackgroundLibraryMaintenance::Reconcile(_)
                | BackgroundLibraryMaintenance::AdoptPlugins,
            ) => true,
            Self::Maintenance(BackgroundLibraryMaintenance::Activity(_)) => !activity_initialized,
            Self::InteractiveRead(_) | Self::ContentRead(_) | Self::HarnessReconciliation(_) => {
                false
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialObservationState {
    Pending,
    IndexedReady,
    Complete,
}

pub enum MutationRequest {
    Library {
        mutation: LibraryMutation,
        result_sender: Sender<LibraryMutationUpdate>,
        journal_id: Option<ResourceMutationId>,
    },
    Command {
        mutation: LibraryMutation,
        actor: Actor,
        responder: Responder<crate::outcomes::MutationAnswer, CommandFailure>,
    },
    Prompt {
        mutation: PromptMutation,
        actor: Actor,
        result_sender: Responder<PromptMutationOutcome, SupervisorError>,
    },
    Context {
        mutation: ContextMutation,
        actor: Actor,
        result_sender: Responder<ContextMutationOutcome, SupervisorError>,
    },
}

pub enum ContentReadRequest {
    Prompt {
        subscriber: SubscriberId,
        command: PromptCommand,
    },
    Context {
        subscriber: SubscriberId,
        command: ContextCommand,
    },
}

impl ContentReadRequest {
    const fn belongs_to(&self, subscriber: SubscriberId) -> bool {
        match self {
            Self::Prompt {
                subscriber: request_subscriber,
                ..
            }
            | Self::Context {
                subscriber: request_subscriber,
                ..
            } => *request_subscriber == subscriber,
        }
    }

    fn superseded_by(&self, newer: &Self) -> bool {
        match (self, newer) {
            (
                Self::Prompt {
                    subscriber: current_subscriber,
                    command: PromptCommand::ReadPage(current),
                    ..
                },
                Self::Prompt {
                    subscriber: newer_subscriber,
                    command: PromptCommand::ReadPage(newer),
                    ..
                },
            )
            | (
                Self::Context {
                    subscriber: current_subscriber,
                    command: ContextCommand::ReadCollections(current),
                    ..
                },
                Self::Context {
                    subscriber: newer_subscriber,
                    command: ContextCommand::ReadCollections(newer),
                    ..
                },
            ) => {
                current_subscriber == newer_subscriber
                    && (current.query != newer.query || newer.offset == 0)
            }
            (
                Self::Context {
                    subscriber: current_subscriber,
                    command: ContextCommand::ReadDocuments(current),
                    ..
                },
                Self::Context {
                    subscriber: newer_subscriber,
                    command: ContextCommand::ReadDocuments(newer),
                    ..
                },
            ) => {
                current_subscriber == newer_subscriber
                    && current.collection_id == newer.collection_id
                    && (current.query != newer.query || newer.offset == 0)
            }
            _ => false,
        }
    }
}

pub struct AutomaticHarnessMutation {
    pub mutation: LibraryMutation,
    pub resume: HarnessReconciliationRequest,
    pub target_id: String,
    /// The receipt this removal takes away beside a harness's own plugin, recorded for the
    /// one-time cleanup notice once the removal completes.
    pub plugin_duplicate: Option<String>,
    /// Another pass left this Target to this mutation, which was planned before what that pass
    /// follows: the Resource is looked at again once it ends.
    left_by_another_pass: bool,
}

impl AutomaticHarnessMutation {
    /// The Resource whose Target this mutation writes, if it writes one.
    fn resource_id(&self) -> Option<&ResourceId> {
        match &self.mutation {
            LibraryMutation::Install { plan } => Some(&plan.resource_id),
            LibraryMutation::RemoveAvailability { plan } => Some(&plan.resource_id),
            LibraryMutation::SyncCopies { resource_id, .. } => Some(resource_id),
            _ => None,
        }
    }

    fn writes(&self, resource_id: &ResourceId, target_id: &str) -> bool {
        self.target_id == target_id && self.resource_id() == Some(resource_id)
    }
}

/// The automatic Harness mutation the write lane is running.
struct RunningAutomaticMutation {
    scope: HarnessReconciliationScope,
    resource_id: Option<ResourceId>,
    target_id: String,
    left_by_another_pass: bool,
}

pub enum ScheduledLibraryWork {
    InteractiveRead(InteractiveLibraryRead),
    SerializedWrite(SerializedLibraryWrite<MutationRequest>),
    Maintenance(BackgroundLibraryMaintenance),
    ContentRead(ContentReadRequest),
    HarnessReconciliation(HarnessReconciliationRequest),
    AutomaticHarnessMutation(AutomaticHarnessMutation),
}

impl LibraryScheduler {
    #[must_use]
    pub fn new() -> (Self, Receiver<()>, Receiver<()>, Receiver<()>) {
        let (interactive_wake, interactive_receiver) = async_channel::bounded(WORK_WAKE_CAPACITY);
        let shutdown = async_channel::bounded(1);
        let (write_wake, write_receiver) = async_channel::bounded(WORK_WAKE_CAPACITY);
        let (maintenance_wake, maintenance_receiver) = async_channel::bounded(WORK_WAKE_CAPACITY);
        (
            Self {
                mailbox: Arc::new(Mutex::new(LibraryRuntimeMailbox {
                    pending: PendingLibraryWork::with_limits(
                        MAX_PENDING_MUTATIONS,
                        MAX_PENDING_DRAFTS,
                        MAX_PENDING_KEYED_READS,
                    ),
                    content_reads: VecDeque::new(),
                    harness_reconciliations: VecDeque::new(),
                    harness_reconciliation_generation: 0,
                    automatic_mutations: VecDeque::new(),
                    content_read_turn: AlternatingTurn::default(),
                    reconciliation_turn: AlternatingTurn::default(),
                    write_turns: FairTurns::default(),
                    initial_observation: InitialObservationState::Pending,
                    batches: [None, None, None],
                    automatic_paused: false,
                    source_check: SourceCheckRun::default(),
                    automatic: MaintenanceSlots::default(),
                    initial_background: InitialBackgroundState::Pending,
                    closed: false,
                    reconciliation_step: None,
                    held_retries: Vec::new(),
                    automatic_install: None,
                    committed_delivery: None,
                    reconciliation_tally: ReconciliationTally::default(),
                })),
                interactive_wake,
                write_wake,
                maintenance_wake,
                shutdown,
                plugin_changes: library_backend::plugin_cache::PluginChanges::default(),
                own_harness_writes: library_backend::own_writes::OwnHarnessWrites::default(),
                awaited_delivery: SharedAwaitedDelivery::default(),
                taken_names: library_backend::taken_names::TakenNames::default(),
                project_changes: library_backend::project_changes::ProjectChanges::default(),
                adopted_edits: library_backend::adopted_edits::AdoptedEdits::default(),
                superseded_source_observations: Arc::default(),
                eval: eval_lane::EvalLane::default(),
            },
            interactive_receiver,
            write_receiver,
            maintenance_receiver,
        )
    }

    /// A panic while holding the mailbox must not silently stop every lane of the Library. The
    /// mailbox only holds queues and flags, so the recovered state is still coherent.
    fn lock_mailbox(&self) -> MutexGuard<'_, LibraryRuntimeMailbox> {
        self.mailbox.lock().unwrap_or_else(|poisoned| {
            tracing::error!("Library scheduler mailbox was poisoned; recovering its queued work");
            PoisonError::into_inner(poisoned)
        })
    }

    fn publish_awaited_delivery(&self, mailbox: &LibraryRuntimeMailbox) {
        self.awaited_delivery.set(mailbox.awaited_delivery());
    }

    /// Stops admission and closes every wake channel so lane tasks and the watch task finish
    /// once their current job returns. Queued work is discarded; durable operations are
    /// recovered by the operation ledger on the next open.
    pub fn close(&self) {
        let mut mailbox = self.lock_mailbox();
        mailbox.closed = true;
        self.publish_awaited_delivery(&mailbox);
        // Dropping queued writes drops their responders, so callers blocked on an answer
        // (CLI sessions) observe cancellation instead of waiting on a closed lane.
        let discarded =
            std::iter::from_fn(|| mailbox.pending.take_serialized_write()).collect::<Vec<_>>();
        drop(mailbox);
        drop(discarded);
        self.interactive_wake.close();
        self.write_wake.close();
        self.maintenance_wake.close();
        self.shutdown.0.close();
        self.eval.close();
    }

    #[must_use]
    pub const fn eval_lane(&self) -> &eval_lane::EvalLane {
        &self.eval
    }

    #[must_use]
    pub fn shutdown_signal(&self) -> Receiver<()> {
        self.shutdown.1.clone()
    }

    #[must_use]
    pub fn automatic_paused(&self) -> bool {
        self.lock_mailbox().automatic_paused
    }

    pub fn work_span(&self, class: LibraryExecutionClass) -> tracing::Span {
        let batch = self.lock_mailbox().batches[class as usize]
            .as_ref()
            .map(|batch| {
                (
                    batch.span.clone(),
                    batch.id,
                    batch.requests,
                    batch.queued_at,
                )
            });
        let Some((parent, batch_id, batch_requests, queued_at)) = batch else {
            return tracing::Span::none();
        };
        tracing::info_span!(
            parent: &parent,
            "supervisor.work",
            batch_id,
            ?class,
            batch_requests,
            oldest_pending_age_us = queued_at.elapsed().as_micros(),
            source_check_id = tracing::field::Empty,
        )
    }

    #[must_use]
    pub fn source_check_progress(&self) -> SourceCheckProgress {
        let mailbox = self.lock_mailbox();
        let run = mailbox.source_check;
        SourceCheckProgress {
            operation_id: run.operation_id,
            running: run.running,
            pending: mailbox.pending.has_pending_sources()
                || mailbox.automatic.has_pending_sources(),
            last_outcome: run.last_outcome,
        }
    }

    /// Whether the usage history has been read through: the startup full scan was admitted and no
    /// activity scan still waits. Watcher passes over a few dirty sources can finish before the
    /// startup scan is queued or while another scan waits; a smaller pass says nothing about the
    /// rest of the history.
    #[must_use]
    pub fn usage_history_settled(&self) -> bool {
        let mailbox = self.lock_mailbox();
        mailbox.initial_background == InitialBackgroundState::Admitted
            && !mailbox.pending.has_pending_activity()
            && !mailbox.automatic.has_activity()
    }

    #[must_use]
    pub fn begin_source_check(&self) -> u64 {
        let mut mailbox = self.lock_mailbox();
        mailbox.source_check.operation_id = mailbox.source_check.operation_id.wrapping_add(1);
        mailbox.source_check.running = true;
        mailbox.source_check.operation_id
    }

    pub fn finish_source_check(&self, operation_id: u64, outcome: SourceCheckOutcome) {
        let mut mailbox = self.lock_mailbox();
        if mailbox.source_check.operation_id == operation_id {
            mailbox.source_check.running = false;
            mailbox.source_check.last_outcome = Some(outcome);
        }
    }

    pub fn set_automatic_paused(&self, paused: bool) {
        let mut mailbox = self.lock_mailbox();
        mailbox.automatic_paused = paused;
        self.publish_awaited_delivery(&mailbox);
        drop(mailbox);
        if !paused {
            self.wake(LibraryExecutionClass::Maintenance);
            self.wake(LibraryExecutionClass::SerializedWrite);
        }
    }

    #[must_use]
    pub fn enqueue_automatic_observation(
        &self,
        refresh: bool,
        sources: Option<SourceRefreshRequest>,
        activity: Option<ActivityScanRequest>,
    ) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.merge_automatic(refresh, sources, activity);
            true
        })
    }

    #[must_use]
    pub fn plugin_changes(&self) -> library_backend::plugin_cache::PluginChanges {
        self.plugin_changes.clone()
    }

    #[must_use]
    pub fn own_harness_writes(&self) -> library_backend::own_writes::OwnHarnessWrites {
        self.own_harness_writes.clone()
    }

    #[must_use]
    pub fn taken_names(&self) -> library_backend::taken_names::TakenNames {
        self.taken_names.clone()
    }

    #[must_use]
    pub fn project_changes(&self) -> library_backend::project_changes::ProjectChanges {
        self.project_changes.clone()
    }

    /// The edits taken in from a harness whose delivery to the others is still to be queued.
    #[must_use]
    pub fn adopted_edits(&self) -> library_backend::adopted_edits::AdoptedEdits {
        self.adopted_edits.clone()
    }

    #[must_use]
    pub fn awaited_delivery(&self) -> SharedAwaitedDelivery {
        self.awaited_delivery.clone()
    }

    #[must_use]
    pub fn awaits_delivery(&self) -> bool {
        self.awaited_delivery.current() != AwaitedDelivery::Nothing
    }

    /// Holds `reconciliation`, which a commit on the write lane implies, until the commit's
    /// settlement queues it ([`Self::queue_committed_delivery`]): meanwhile, and once it is
    /// queued, the copies it will update do not count as needing attention.
    pub fn hold_committed_delivery(&self, reconciliation: &HarnessReconciliationRequest) {
        let mut mailbox = self.lock_mailbox();
        mailbox.committed_delivery = Some(reconciliation.scope.clone());
        self.publish_awaited_delivery(&mailbox);
        drop(mailbox);
    }

    /// Queues the Harness reconciliation a settled commit implies, if any, in place of the hold
    /// its execution placed ([`Self::hold_committed_delivery`]), in one step so nothing it covers
    /// counts as needing attention in between. Returns `false` when the scheduler is closed.
    #[must_use]
    pub fn queue_committed_delivery(
        &self,
        reconciliation: Option<HarnessReconciliationRequest>,
    ) -> bool {
        let Some(reconciliation) = reconciliation else {
            let mut mailbox = self.lock_mailbox();
            mailbox.committed_delivery = None;
            self.publish_awaited_delivery(&mailbox);
            drop(mailbox);
            return true;
        };
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.committed_delivery = None;
            mailbox.admit_harness_reconciliation(reconciliation);
            self.publish_awaited_delivery(mailbox);
            true
        })
    }

    pub(crate) fn record_superseded_source_observation(&self) -> u32 {
        self.superseded_source_observations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1)
    }

    pub(crate) fn reset_superseded_source_observations(&self) {
        self.superseded_source_observations
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Admits a read of the harness plugin records: at open, so
    /// delivery to a harness that can load plugins never decides before the first observation.
    #[must_use]
    pub fn enqueue_plugin_observation(&self) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_plugin_observation();
            true
        })
    }

    #[must_use]
    pub fn enqueue_plugin_adoption(&self) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_plugin_adoption();
            true
        })
    }

    #[must_use]
    pub fn enqueue_refresh(&self) -> bool {
        self.enqueue_reconcile(engine::library_runtime::ReconcileRequest::refresh())
    }

    #[must_use]
    pub fn enqueue_reconcile_sources(&self, source_request: SourceRefreshRequest) -> bool {
        self.enqueue_reconcile(engine::library_runtime::ReconcileRequest::sources(
            source_request,
        ))
    }

    #[must_use]
    pub fn enqueue_reconcile(&self, request: engine::library_runtime::ReconcileRequest) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox
                .pending
                .enqueue_reconcile(request.refresh, request.sources);
            true
        })
    }

    #[must_use]
    pub fn enqueue_page(&self, request: ResourcePageRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_page(request)
        })
    }

    #[must_use]
    pub fn enqueue_activity(&self, request: ActivityScanRequest) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_activity(request);
            true
        })
    }

    #[must_use]
    pub fn enqueue_resource(&self, resource_id: ResourceId) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_resource(resource_id)
        })
    }

    #[must_use]
    pub fn enqueue_resource_revisions(&self, request: ResourceRevisionRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_resource_revisions(request)
        })
    }

    #[must_use]
    pub fn enqueue_revision_files(&self, request: RevisionFilesRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_revision_files(request)
        })
    }

    #[must_use]
    pub fn enqueue_resource_draft_read(&self, request: ResourceDraftReadRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_resource_draft_read(request)
        })
    }

    #[must_use]
    pub fn enqueue_resource_draft_write(&self, request: ResourceDraftWriteRequest) -> bool {
        self.admit(LibraryExecutionClass::SerializedWrite, |mailbox| {
            mailbox.pending.enqueue_resource_draft_write(request)
        })
    }

    #[must_use]
    pub fn enqueue_resource_deletion_plans(&self, request: ResourceDeletionPlansRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_resource_deletion_plans(request)
        })
    }

    #[must_use]
    pub fn enqueue_resource_heads(&self, request: ResourceHeadsRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox.pending.enqueue_resource_heads(request)
        })
    }

    #[must_use]
    pub fn enqueue_mutation(&self, request: MutationRequest) -> bool {
        self.admit(LibraryExecutionClass::SerializedWrite, |mailbox| {
            mailbox.pending.enqueue_mutation(request)
        })
    }

    #[must_use]
    pub fn enqueue_automatic_harness_mutation(
        &self,
        mutation: LibraryMutation,
        resume: HarnessReconciliationRequest,
        target_id: String,
    ) -> bool {
        self.enqueue_automatic(AutomaticHarnessMutation {
            mutation,
            resume,
            target_id,
            plugin_duplicate: None,
            left_by_another_pass: false,
        })
    }

    /// [`Self::enqueue_automatic_harness_mutation`] for the removal of Kitling's unedited copy
    /// `installation_id` beside a harness's own plugin.
    #[must_use]
    pub fn enqueue_plugin_duplicate_removal(
        &self,
        mutation: LibraryMutation,
        resume: HarnessReconciliationRequest,
        target_id: String,
        installation_id: String,
    ) -> bool {
        self.enqueue_automatic(AutomaticHarnessMutation {
            mutation,
            resume,
            target_id,
            plugin_duplicate: Some(installation_id),
            left_by_another_pass: false,
        })
    }

    fn enqueue_automatic(&self, mutation: AutomaticHarnessMutation) -> bool {
        self.admit(LibraryExecutionClass::SerializedWrite, |mailbox| {
            if mailbox.automatic_mutations.len() >= MAX_PENDING_AUTOMATIC_MUTATIONS {
                return false;
            }
            mailbox.automatic_mutations.push_back(mutation);
            self.publish_awaited_delivery(mailbox);
            true
        })
    }

    #[must_use]
    pub fn enqueue_harness_reconciliation(&self, harness: domain::harness::HarnessId) -> bool {
        self.enqueue_harness_reconciliation_request(HarnessReconciliationRequest::harness(harness))
    }

    #[must_use]
    pub fn enqueue_all_harness_reconciliation(&self) -> bool {
        self.enqueue_harness_reconciliation_request(HarnessReconciliationRequest::all_active())
    }

    #[must_use]
    pub fn harness_reconciliation_busy(&self) -> bool {
        self.lock_mailbox().reconciliation_busy()
    }

    /// Whether an automatic mutation writing `target_id` for `resource_id` is queued or running.
    /// Another reconciliation request leaves that Target to it: a plan made now would observe
    /// the folder before the queued write and fail once that write lands. The mutation may be
    /// for an earlier version, so however it ends, the Resource is then reconciled again.
    #[must_use]
    pub fn leave_to_automatic_mutation(&self, resource_id: &ResourceId, target_id: &str) -> bool {
        self.lock_mailbox()
            .leave_to_automatic_mutation(resource_id, target_id)
    }

    /// Ends the running automatic mutation, and queues its Resource again when another pass left
    /// the Target to it. Both in one step: a pass in between would leave the Target to it again.
    fn end_automatic_mutation(&self) {
        let _ = self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            let Some(resource_id) = mailbox
                .automatic_install
                .take()
                .filter(|ended| ended.left_by_another_pass)
                .and_then(|ended| ended.resource_id)
            else {
                return false;
            };
            mailbox
                .admit_harness_reconciliation(HarnessReconciliationRequest::resource(resource_id));
            true
        });
    }

    /// Records that the outcome of the Harness reconciliation work `lane` last ran (a step on
    /// the maintenance lane, an automatic install on the write lane) was published; a
    /// continuation it queued keeps the reconciliation busy. When nothing of the pass remains,
    /// logs its one summary line and returns its tally.
    pub fn settle_harness_reconciliation(
        &self,
        lane: LibraryExecutionClass,
    ) -> Option<ReconciliationTally> {
        if lane == LibraryExecutionClass::SerializedWrite {
            self.end_automatic_mutation();
        }
        let mut mailbox = self.lock_mailbox();
        match lane {
            LibraryExecutionClass::Maintenance => mailbox.reconciliation_step = None,
            LibraryExecutionClass::SerializedWrite => mailbox.automatic_install = None,
            LibraryExecutionClass::InteractiveRead => {}
        }
        self.publish_awaited_delivery(&mailbox);
        if mailbox.reconciliation_busy() {
            return None;
        }
        let tally = std::mem::take(&mut mailbox.reconciliation_tally);
        drop(mailbox);
        if tally == ReconciliationTally::default() {
            return None;
        }
        tracing::info!(
            delivered = tally.delivered,
            left_alone = tally.left_alone,
            failed = tally.failed,
            "harness reconciliation pass: {} delivered, {} left alone, {} failed",
            tally.delivered,
            tally.left_alone,
            tally.failed
        );
        Some(tally)
    }

    pub fn tally_reconciled_target(&self, target: ReconciledTarget) {
        let mut mailbox = self.lock_mailbox();
        let tally = &mut mailbox.reconciliation_tally;
        let count = match target {
            ReconciledTarget::Delivered => &mut tally.delivered,
            ReconciledTarget::LeftAlone => &mut tally.left_alone,
            ReconciledTarget::Failed => &mut tally.failed,
        };
        *count = count.saturating_add(1);
        drop(mailbox);
    }

    #[must_use]
    pub fn enqueue_harness_reconciliation_request(
        &self,
        request: HarnessReconciliationRequest,
    ) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.admit_harness_reconciliation(request);
            self.publish_awaited_delivery(mailbox);
            true
        })
    }

    /// Counts the step `request` tries again as still going while its delay passes off the lane:
    /// other passes run and end meanwhile, and none takes this one for finished.
    pub fn hold_reconciliation_retry(&self, request: &HarnessReconciliationRequest) {
        let mut mailbox = self.lock_mailbox();
        mailbox.held_retries.push(request.scope.clone());
        self.publish_awaited_delivery(&mailbox);
        drop(mailbox);
    }

    /// Queues the step [`Self::hold_reconciliation_retry`] held, in place of its hold.
    #[must_use]
    pub fn queue_reconciliation_retry(&self, request: HarnessReconciliationRequest) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            let held = mailbox
                .held_retries
                .iter()
                .position(|scope| *scope == request.scope);
            if let Some(held) = held {
                mailbox.held_retries.swap_remove(held);
            }
            mailbox.admit_harness_reconciliation(request);
            self.publish_awaited_delivery(mailbox);
            true
        })
    }

    #[must_use]
    pub fn enqueue_prompt_command(&self, subscriber: SubscriberId, command: PromptCommand) -> bool {
        self.enqueue_content_read(ContentReadRequest::Prompt {
            subscriber,
            command,
        })
    }

    #[must_use]
    pub fn enqueue_context_command(
        &self,
        subscriber: SubscriberId,
        command: ContextCommand,
    ) -> bool {
        self.enqueue_content_read(ContentReadRequest::Context {
            subscriber,
            command,
        })
    }

    fn enqueue_content_read(&self, request: ContentReadRequest) -> bool {
        self.admit(LibraryExecutionClass::InteractiveRead, |mailbox| {
            mailbox
                .content_reads
                .retain(|queued| !queued.superseded_by(&request));
            if mailbox.content_reads.len() >= MAX_PENDING_CONTENT_READS {
                return false;
            }
            mailbox.content_reads.push_back(request);
            true
        })
    }

    /// Drops the queued Prompt and Context reads `subscriber` asked for, returning them so the
    /// caller can release whatever waited on them.
    #[must_use]
    pub fn remove_content_reads_for_subscriber(
        &self,
        subscriber: SubscriberId,
    ) -> Vec<ContentReadRequest> {
        let mut mailbox = self.lock_mailbox();
        let (removed, kept): (VecDeque<_>, VecDeque<_>) =
            std::mem::take(&mut mailbox.content_reads)
                .into_iter()
                .partition(|request| request.belongs_to(subscriber));
        mailbox.content_reads = kept;
        drop(mailbox);
        removed.into()
    }

    #[must_use]
    pub fn take_next_maintenance(&self) -> Option<BackgroundLibraryMaintenance> {
        let mut mailbox = self.lock_mailbox();
        mailbox
            .pending
            .take_background_maintenance()
            .or_else(|| mailbox.take_automatic_maintenance())
    }

    pub fn take_next_scheduled(
        &self,
        class: LibraryExecutionClass,
    ) -> Option<ScheduledLibraryWork> {
        let mut mailbox = self.lock_mailbox();
        if mailbox.closed {
            return None;
        }
        let work = match class {
            LibraryExecutionClass::InteractiveRead => {
                if mailbox.content_read_turn.next_prefers_secondary()
                    && let Some(read) = mailbox.content_reads.pop_front()
                {
                    return Some(ScheduledLibraryWork::ContentRead(read));
                }
                mailbox
                    .pending
                    .take_interactive_read()
                    .map(ScheduledLibraryWork::InteractiveRead)
                    .or_else(|| {
                        mailbox
                            .content_reads
                            .pop_front()
                            .map(ScheduledLibraryWork::ContentRead)
                    })
            }
            LibraryExecutionClass::SerializedWrite => mailbox.take_serialized_write(),
            LibraryExecutionClass::Maintenance => {
                if mailbox.reconciliation_turn.next_prefers_secondary()
                    && !mailbox.automatic_paused
                    && let Some(request) = mailbox.harness_reconciliations.pop_front()
                {
                    Some(ScheduledLibraryWork::HarnessReconciliation(request))
                } else {
                    mailbox
                        .pending
                        .take_background_maintenance()
                        .or_else(|| mailbox.take_automatic_maintenance())
                        .map(ScheduledLibraryWork::Maintenance)
                        .or_else(|| {
                            if mailbox.automatic_paused {
                                return None;
                            }
                            mailbox
                                .harness_reconciliations
                                .pop_front()
                                .map(ScheduledLibraryWork::HarnessReconciliation)
                        })
                }
            }
        };
        // The write lane takes its next job only once the last one settled, so a commit's hold
        // left behind (its job panicked before settling) ends here.
        let hold_dropped = class == LibraryExecutionClass::SerializedWrite
            && mailbox.committed_delivery.take().is_some();
        let delivery_handed = match &work {
            Some(ScheduledLibraryWork::HarnessReconciliation(request)) => {
                mailbox.reconciliation_step = Some(request.scope.clone());
                true
            }
            Some(ScheduledLibraryWork::AutomaticHarnessMutation(mutation)) => {
                mailbox.automatic_install = Some(RunningAutomaticMutation {
                    scope: mutation.resume.scope.clone(),
                    resource_id: mutation.resource_id().cloned(),
                    target_id: mutation.target_id.clone(),
                    left_by_another_pass: mutation.left_by_another_pass,
                });
                true
            }
            _ => false,
        };
        if hold_dropped || delivery_handed {
            self.publish_awaited_delivery(&mailbox);
        }
        let automatic_pending = match class {
            LibraryExecutionClass::InteractiveRead => false,
            LibraryExecutionClass::SerializedWrite => !mailbox.automatic_mutations.is_empty(),
            LibraryExecutionClass::Maintenance => {
                !mailbox.automatic.is_empty() || !mailbox.harness_reconciliations.is_empty()
            }
        };
        if work.is_none() && !automatic_pending {
            mailbox.batches[class as usize] = None;
        }
        work
    }

    pub fn mark_initial_indexed_ready(&self) {
        let mut mailbox = self.lock_mailbox();
        if mailbox.initial_observation == InitialObservationState::Pending {
            mailbox.initial_observation = InitialObservationState::IndexedReady;
        }
    }

    #[must_use]
    pub fn admit_initial_observation(&self, include_sources: bool) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            if mailbox.initial_observation != InitialObservationState::IndexedReady {
                return false;
            }
            mailbox.merge_automatic(
                false,
                include_sources.then(SourceRefreshRequest::full_scan),
                None,
            );
            mailbox.initial_observation = InitialObservationState::Complete;
            if mailbox.initial_background == InitialBackgroundState::Requested {
                mailbox.admit_initial_background();
            }
            true
        })
    }

    /// Admits the startup usage scan once. Returns whether it was queued now: asked for before
    /// the initial observation (the first page can arrive before the first indexed refresh), it
    /// is remembered and queued with that observation.
    #[must_use]
    pub fn admit_initial_background_work(&self) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            match (mailbox.initial_observation, mailbox.initial_background) {
                (_, InitialBackgroundState::Admitted) => false,
                (InitialObservationState::Complete, _) => {
                    mailbox.admit_initial_background();
                    true
                }
                _ => {
                    mailbox.initial_background = InitialBackgroundState::Requested;
                    false
                }
            }
        })
    }

    #[must_use]
    pub fn initial_observation_state(&self) -> InitialObservationState {
        self.lock_mailbox().initial_observation
    }

    fn admit(
        &self,
        class: LibraryExecutionClass,
        operation: impl FnOnce(&mut LibraryRuntimeMailbox) -> bool,
    ) -> bool {
        let mut mailbox = self.lock_mailbox();
        if mailbox.closed {
            return false;
        }
        let admitted = operation(&mut mailbox);
        if admitted {
            let batch = mailbox.batches[class as usize].get_or_insert_with(|| {
                let id = NEXT_BATCH_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // Follow-up work is causally related, not nested execution. Inheriting
                // the current span here grows ancestry every time work changes lanes.
                let span =
                    tracing::info_span!(parent: None, "supervisor.batch", batch_id = id, ?class);
                span.follows_from(tracing::Span::current());
                WorkBatch {
                    id,
                    span,
                    queued_at: std::time::Instant::now(),
                    requests: 0,
                }
            });
            batch.requests = batch.requests.saturating_add(1);
            tracing::debug!(
                batch_id = batch.id,
                ?class,
                requests = batch.requests,
                "work request queued"
            );
        }
        drop(mailbox);
        admitted && self.wake(class)
    }

    fn wake(&self, class: LibraryExecutionClass) -> bool {
        let wake = match class {
            LibraryExecutionClass::InteractiveRead => &self.interactive_wake,
            LibraryExecutionClass::SerializedWrite => &self.write_wake,
            LibraryExecutionClass::Maintenance => &self.maintenance_wake,
        };
        Self::wake_channel(wake)
    }

    fn wake_channel(wake: &Sender<()>) -> bool {
        match wake.try_send(()) {
            Ok(()) | Err(TrySendError::Full(())) => true,
            Err(TrySendError::Closed(())) => false,
        }
    }
}

#[cfg(test)]
#[path = "scheduling_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "scheduling_properties.rs"]
mod properties;
