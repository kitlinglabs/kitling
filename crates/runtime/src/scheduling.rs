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

/// Identifies one window subscriber whose queued content reads can be purged together.
pub type SubscriberId = u64;

/// Pending Library mutations one scheduler admits before refusing more.
pub const MAX_PENDING_MUTATIONS: usize = 32;
/// Pending Resource draft writes one scheduler admits before refusing more.
const MAX_PENDING_DRAFTS: usize = 32;
/// Distinct reads each keyed read queue (draft, revision, revision-file, heads and deletion-plan
/// reads) admits before refusing more; an identical request joins a waiting read instead.
const MAX_PENDING_KEYED_READS: usize = 32;
/// Lane wake channels hold one signal: a full channel already guarantees a drain.
const WORK_WAKE_CAPACITY: usize = 1;

/// The owner's journal identity for an admitted Resource mutation, returned with its outcome.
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

/// The latest source check, as the mailbox stores it; whether sources still wait is derived on
/// read from the queues.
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
    /// Plugin inventory changes not yet reconciled (sources plan, Phase 8).
    plugin_changes: library_backend::plugin_cache::PluginChanges,
    /// Harness folders this Library's delivery mutations just wrote (the backend records them).
    own_harness_writes: library_backend::own_writes::OwnHarnessWrites,
    /// What automatic Harness delivery is about to update, which this keeps current for the
    /// backend's attention counts ([`LibraryRuntimeMailbox::awaited_delivery`]).
    awaited_delivery: SharedAwaitedDelivery,
    /// Source observations superseded in a row since one last completed, for their backoff.
    superseded_source_observations: Arc<std::sync::atomic::AtomicU32>,
    /// The one eval run this Library may have going.
    eval: eval_lane::EvalLane,
}

/// Outcome of a timer raced against scheduler teardown.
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

/// Source refreshes held while a Harness reconciliation is queued or running: its own deliveries
/// keep reporting changes, so one trailing scan follows once they go quiet.
pub const HELD_SOURCE_QUIET_DELAY: Duration = Duration::from_secs(2);
pub const HELD_SOURCE_MAX_WAIT: Duration = Duration::from_secs(30);

/// Work a [`ActivityDebounce`] holds: requests of one burst merge into one.
pub trait DebouncedRequest {
    /// The quiet period after the most recent change before the burst is released.
    const QUIET: Duration;
    /// The longest a burst is held, measured from its first change.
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

/// A trailing debounce: a burst of requests merges into one, released after its quiet period
/// or its max wait.
#[derive(Debug)]
pub struct ActivityDebounce<R = ActivityScanRequest> {
    pending: Option<PendingActivity<R>>,
}

impl<R> Default for ActivityDebounce<R> {
    fn default() -> Self {
        Self { pending: None }
    }
}

/// A burst of changes waiting for its quiet period.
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

    /// Whether a burst is held.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The instant at which pending work becomes due: the trailing delay after the most recent
    /// change, capped by the max wait measured from the first change of the burst.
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

    /// Takes pending work whether or not it is due, as a watcher being replaced hands it over.
    pub fn take_pending(&mut self) -> Option<R> {
        self.pending.take().map(|pending| pending.request)
    }
}

#[allow(clippy::struct_excessive_bools)]
struct LibraryRuntimeMailbox {
    pending: PendingLibraryWork<MutationRequest>,
    content_reads: VecDeque<ContentReadRequest>,
    harness_reconciliations: VecDeque<HarnessReconciliationRequest>,
    harness_reconciliation_generation: u64,
    automatic_mutations: VecDeque<AutomaticHarnessMutation>,
    prefer_content_read: bool,
    prefer_harness_reconciliation: bool,
    /// User writes are primary; automatic Harness mutations are secondary.
    write_turns: FairTurns,
    initial_observation: InitialObservationState,
    batches: [Option<WorkBatch>; 3],
    automatic_paused: bool,
    source_check: SourceCheckRun,
    automatic: MaintenanceSlots,
    initial_background: InitialBackgroundState,
    closed: bool,
    /// The scope of the Harness reconciliation step handed to the maintenance lane, until its
    /// outcome is published (see [`LibraryScheduler::settle_harness_reconciliation`]).
    reconciliation_step: Option<HarnessReconciliationScope>,
    /// The scope of the pass whose automatic install was handed to the write lane, until its
    /// outcome is published.
    automatic_install: Option<HarnessReconciliationScope>,
    /// The scope of the Harness reconciliation the write lane's last commit implies, from the
    /// commit until its settlement queues it (see [`LibraryScheduler::hold_committed_delivery`]).
    committed_delivery: Option<HarnessReconciliationScope>,
    /// What the current Harness reconciliation pass did with its Targets so far.
    reconciliation_tally: ReconciliationTally,
}

/// What one Harness reconciliation pass did with its Targets, summarised in one line when it
/// ends; each Target's own line is at debug.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReconciliationTally {
    pub delivered: u32,
    pub left_alone: u32,
    pub failed: u32,
}

/// What a reconciliation did with one Target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReconciledTarget {
    Delivered,
    /// Expected: the copy is the user's, or files there hold content Kitling has no receipt for.
    LeftAlone,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InitialBackgroundState {
    Pending,
    /// Asked for before the initial observation was admitted; it is admitted with it.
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

    /// Queues `request` unless a queued pass already covers it. Returns whether it is covered
    /// now; `false` when the queue is full.
    fn admit_harness_reconciliation(&mut self, mut request: HarnessReconciliationRequest) -> bool {
        if request
            .scheduler_generation
            .is_some_and(|generation| generation < self.harness_reconciliation_generation)
        {
            // A replacement full pass also supersedes continuations returning
            // from the write lane after that replacement has started.
            return true;
        }
        if self
            .harness_reconciliations
            .iter()
            .any(|queued| queued == &request || queued.subsumes(&request))
        {
            return true;
        }
        self.harness_reconciliations
            .retain(|queued| !request.subsumes(queued));
        if self
            .harness_reconciliations
            .iter_mut()
            .any(|queued| queued.merge_selected_resources(&request))
        {
            return true;
        }
        if self.harness_reconciliations.len() >= MAX_PENDING_HARNESS_RECONCILIATIONS {
            return false;
        }
        if request.scheduler_generation.is_none()
            && matches!(request.scope, HarnessReconciliationScope::AllActive)
        {
            self.harness_reconciliation_generation += 1;
        }
        request.scheduler_generation = Some(self.harness_reconciliation_generation);
        self.harness_reconciliations.push_back(request);
        true
    }

    /// What automatic Harness delivery is about to update: every queued reconciliation and
    /// automatic install, the work handed to a lane, and the delivery a commit holds until it is
    /// queued. Nothing while automatic work is paused, since then none of it runs.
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
            .chain(&self.automatic_install)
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
    /// A Library mutation submitted as an engine command by a synchronous host; it answers with
    /// the coordinator's full command result.
    Command {
        mutation: LibraryMutation,
        /// Recorded on every ledger row the mutation writes.
        actor: Actor,
        responder: Responder<crate::outcomes::MutationAnswer, CommandFailure>,
    },
    Prompt {
        mutation: PromptMutation,
        /// Recorded on every ledger row the mutation writes.
        actor: Actor,
        result_sender: Responder<PromptMutationOutcome, SupervisorError>,
    },
    Context {
        mutation: ContextMutation,
        /// Recorded on every ledger row the mutation writes.
        actor: Actor,
        result_sender: Responder<ContextMutationOutcome, SupervisorError>,
    },
}

/// Content reads publish through the query store; they have no per-request response channel.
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
                    prefer_content_read: false,
                    prefer_harness_reconciliation: false,
                    write_turns: FairTurns::default(),
                    initial_observation: InitialObservationState::Pending,
                    batches: [None, None, None],
                    automatic_paused: false,
                    source_check: SourceCheckRun::default(),
                    automatic: MaintenanceSlots::default(),
                    initial_background: InitialBackgroundState::Pending,
                    closed: false,
                    reconciliation_step: None,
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

    /// Records what automatic Harness delivery is about to update now, for the backend's
    /// attention counts. Called with the mailbox locked after each change that can move it.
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

    /// The eval lane: at most one eval run for this Library, cancelled when it closes.
    #[must_use]
    pub const fn eval_lane(&self) -> &eval_lane::EvalLane {
        &self.eval
    }

    /// Resolves when the scheduler is closed.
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

    /// Pauses or resumes automatic work. While it is paused no automatic delivery runs, so an
    /// `Outdated` copy counts as needing attention at once ([`Self::awaits_delivery`]).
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

    /// The handle a Library's plugin cache records its changes in.
    #[must_use]
    pub fn plugin_changes(&self) -> library_backend::plugin_cache::PluginChanges {
        self.plugin_changes.clone()
    }

    /// The journal a Library's backend records the harness folders it writes in, which the
    /// watcher reads to drop the echo of those writes.
    #[must_use]
    pub fn own_harness_writes(&self) -> library_backend::own_writes::OwnHarnessWrites {
        self.own_harness_writes.clone()
    }

    /// The handle a Library's backend reads what automatic delivery is about to update from:
    /// it leaves those `Outdated` copies out of what needs attention.
    #[must_use]
    pub fn awaited_delivery(&self) -> SharedAwaitedDelivery {
        self.awaited_delivery.clone()
    }

    /// Whether automatic delivery is queued or running for some Resource now, so a status may
    /// leave copies it is about to update out of attention.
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
    /// counts as needing attention in between. Returns `false` when admission refused it.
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
            let admitted = mailbox.admit_harness_reconciliation(reconciliation);
            self.publish_awaited_delivery(mailbox);
            admitted
        })
    }

    /// Counts one more source observation superseded since the last completed one, and returns
    /// how many there have been in a row.
    pub(crate) fn record_superseded_source_observation(&self) -> u32 {
        self.superseded_source_observations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .saturating_add(1)
    }

    /// A source observation completed: the next superseded one retries without waiting long.
    pub(crate) fn reset_superseded_source_observations(&self) {
        self.superseded_source_observations
            .store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Admits a read of the harness plugin records (sources plan, Phase 8): at open, so
    /// delivery to a harness that can load plugins never decides before the first observation.
    #[must_use]
    pub fn enqueue_plugin_observation(&self) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_plugin_observation();
            true
        })
    }

    /// Admits a run that brings in the harness plugins a committed plugin observation found
    /// (auto-adoption); one already waiting covers it.
    #[must_use]
    pub fn enqueue_plugin_adoption(&self) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_plugin_adoption();
            true
        })
    }

    #[must_use]
    pub fn enqueue_reconcile(&self, refresh: bool, sources: bool) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox.pending.enqueue_reconcile(refresh, sources);
            true
        })
    }

    #[must_use]
    pub fn enqueue_reconcile_with_sources(
        &self,
        refresh: bool,
        source_request: SourceRefreshRequest,
    ) -> bool {
        self.admit(LibraryExecutionClass::Maintenance, |mailbox| {
            mailbox
                .pending
                .enqueue_reconcile_with_sources(refresh, source_request);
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
        self.admit(LibraryExecutionClass::SerializedWrite, |mailbox| {
            if mailbox.automatic_mutations.len() >= MAX_PENDING_AUTOMATIC_MUTATIONS {
                return false;
            }
            mailbox
                .automatic_mutations
                .push_back(AutomaticHarnessMutation {
                    mutation,
                    resume,
                    target_id,
                });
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

    /// Whether a Harness reconciliation is queued, or one of its steps or automatic mutations is
    /// running or awaiting publication. Its deliveries keep changing harness folders meanwhile.
    #[must_use]
    pub fn harness_reconciliation_busy(&self) -> bool {
        let mailbox = self.lock_mailbox();
        mailbox.reconciliation_step.is_some()
            || mailbox.automatic_install.is_some()
            || !mailbox.harness_reconciliations.is_empty()
            || !mailbox.automatic_mutations.is_empty()
    }

    /// Records that the outcome of the Harness reconciliation work `lane` last ran (a step on
    /// the maintenance lane, an automatic install on the write lane) was published; a
    /// continuation it queued keeps the reconciliation busy. When nothing of the pass remains,
    /// logs its one summary line and returns its tally.
    pub fn settle_harness_reconciliation(
        &self,
        lane: LibraryExecutionClass,
    ) -> Option<ReconciliationTally> {
        let mut mailbox = self.lock_mailbox();
        match lane {
            LibraryExecutionClass::Maintenance => mailbox.reconciliation_step = None,
            LibraryExecutionClass::SerializedWrite => mailbox.automatic_install = None,
            LibraryExecutionClass::InteractiveRead => {}
        }
        self.publish_awaited_delivery(&mailbox);
        if mailbox.reconciliation_step.is_some()
            || mailbox.automatic_install.is_some()
            || !mailbox.harness_reconciliations.is_empty()
            || !mailbox.automatic_mutations.is_empty()
        {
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

    /// Counts what the running Harness reconciliation pass did with one Target.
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
            let admitted = mailbox.admit_harness_reconciliation(request);
            self.publish_awaited_delivery(mailbox);
            admitted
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

    pub fn remove_content_reads_for_subscriber(&self, subscriber: SubscriberId) {
        self.lock_mailbox()
            .content_reads
            .retain(|request| !request.belongs_to(subscriber));
    }

    /// Takes the next queued maintenance job directly, bypassing Harness reconciliation.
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
                let prefer_content_read = mailbox.prefer_content_read;
                mailbox.prefer_content_read = !mailbox.prefer_content_read;
                if prefer_content_read && let Some(read) = mailbox.content_reads.pop_front() {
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
                let prefer_harness_reconciliation = mailbox.prefer_harness_reconciliation;
                mailbox.prefer_harness_reconciliation = !mailbox.prefer_harness_reconciliation;
                if prefer_harness_reconciliation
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
                mailbox.automatic_install = Some(mutation.resume.scope.clone());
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
mod tests {
    use super::*;
    use crate::test_support::test_id;

    /// Polls `delay_unless_shutdown` once against `timer` without an executor.
    fn poll_delay(shutdown: &Receiver<()>, timer: impl Future<Output = ()>) -> Option<Delay> {
        let mut delay = std::pin::pin!(delay_unless_shutdown(shutdown, timer));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match delay.as_mut().poll(&mut context) {
            std::task::Poll::Ready(delay) => Some(delay),
            std::task::Poll::Pending => None,
        }
    }

    #[test]
    fn closing_the_scheduler_interrupts_a_pending_delay() {
        let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
        let shutdown = scheduler.shutdown_signal();
        assert_eq!(poll_delay(&shutdown, std::future::pending()), None);

        scheduler.close();

        // The timer never completes, so only teardown can end the wait.
        assert_eq!(
            poll_delay(&shutdown, std::future::pending()),
            Some(Delay::Shutdown)
        );
    }

    #[test]
    fn an_open_scheduler_lets_the_delay_elapse() {
        let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
        let shutdown = scheduler.shutdown_signal();

        assert_eq!(
            poll_delay(&shutdown, std::future::ready(())),
            Some(Delay::Elapsed)
        );
        assert!(!scheduler.shutdown_signal().is_closed());
    }

    fn activity_change(path: &str) -> ActivityScanRequest {
        let Ok(source_id) =
            engine::usage::UsageSourceId::try_new(harnesses::usage::CODEX_USAGE_SOURCE_ID)
        else {
            panic!("static Codex usage source id is invalid");
        };
        let change = engine::usage::UsageSourceChange::new(
            engine::usage::UsageSourceKey::new(domain::harness::HarnessId::Codex, source_id),
            [engine::usage::UsageChangedPath::try_new(path)
                .unwrap_or_else(|error| panic!("invalid fixture path: {error}"))],
        )
        .unwrap_or_else(|error| panic!("invalid fixture change: {error}"));
        ActivityScanRequest::dirty_sources(vec![change])
    }

    #[test]
    fn streaming_activity_waits_for_a_quiet_period() {
        let start = Instant::now();
        let mut debounce = ActivityDebounce::default();
        assert_eq!(debounce.deadline(), None);
        debounce.record(activity_change("one.jsonl"), start);
        debounce.record(
            activity_change("two.jsonl"),
            start + Duration::from_millis(300),
        );
        let quiet = start + Duration::from_millis(300) + ACTIVITY_DEBOUNCE_DELAY;
        assert_eq!(debounce.deadline(), Some(quiet));
        assert!(debounce.take_due(start + ACTIVITY_DEBOUNCE_DELAY).is_none());
        let due = debounce
            .take_due(quiet)
            .unwrap_or_else(|| panic!("quiet activity was not released"));
        let mut expected = activity_change("one.jsonl");
        expected.merge(activity_change("two.jsonl"));
        assert_eq!(due, expected);
        assert_eq!(debounce.deadline(), None);
    }

    #[test]
    fn continuous_activity_is_released_by_the_max_wait() {
        let start = Instant::now();
        let mut debounce = ActivityDebounce::default();
        let mut now = start;
        while now < start + ACTIVITY_DEBOUNCE_MAX_WAIT {
            debounce.record(activity_change("stream.jsonl"), now);
            assert!(debounce.take_due(now).is_none());
            now += Duration::from_millis(300);
        }
        assert_eq!(
            debounce.deadline(),
            Some(start + ACTIVITY_DEBOUNCE_MAX_WAIT)
        );
        assert!(debounce.take_due(now).is_some());
        debounce.record(activity_change("next.jsonl"), now);
        assert_eq!(debounce.deadline(), Some(now + ACTIVITY_DEBOUNCE_DELAY));
    }

    /// A reconciliation pass is summarised once, when nothing of it remains queued.
    #[test]
    fn a_reconciliation_pass_is_summarised_once_when_it_ends() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(_))
        ));
        assert!(scheduler.harness_reconciliation_busy());
        scheduler.tally_reconciled_target(ReconciledTarget::Delivered);
        scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
        // The step queued its continuation: the pass goes on.
        assert!(scheduler.enqueue_harness_reconciliation_request(
            crate::reconciliation_request::HarnessReconciliationRequest::all_active()
        ));
        assert_eq!(
            scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
            None
        );
        assert!(scheduler.harness_reconciliation_busy());

        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        scheduler.tally_reconciled_target(ReconciledTarget::Delivered);
        assert_eq!(
            scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
            Some(ReconciliationTally {
                delivered: 2,
                left_alone: 1,
                failed: 0,
            })
        );
        assert!(!scheduler.harness_reconciliation_busy());
        assert_eq!(
            scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
            None
        );
    }

    /// What the backend leaves out of attention follows one automatic delivery from the commit
    /// that implies it until its pass ends: the commit's hold, the queued pass, its step, the
    /// install the step queues, and the continuation that install resumes.
    #[test]
    fn awaited_delivery_follows_a_pass_from_its_commit_until_it_ends() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        let awaited = scheduler.awaited_delivery();
        let resource = test_id::<ResourceId>("resource");
        let only_resource = AwaitedDelivery::Resources(vec![resource.clone()].into());
        let pass = HarnessReconciliationRequest::resource(resource);
        assert_eq!(awaited.current(), AwaitedDelivery::Nothing);

        scheduler.hold_committed_delivery(&pass);
        assert_eq!(awaited.current(), only_resource, "held from the commit");
        assert!(scheduler.queue_committed_delivery(Some(pass)));
        assert_eq!(
            awaited.current(),
            only_resource,
            "queued in place of the hold"
        );

        let Some(ScheduledLibraryWork::HarnessReconciliation(step)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
        else {
            panic!("the pass was not queued");
        };
        assert_eq!(awaited.current(), only_resource, "while its step runs");
        assert!(scheduler.enqueue_automatic_harness_mutation(
            LibraryMutation::ExportPortablePackage {
                destination: "install".into(),
            },
            step.clone(),
            "codex".to_owned(),
        ));
        assert_eq!(
            scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
            None
        );
        assert_eq!(awaited.current(), only_resource, "while its install waits");

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::AutomaticHarnessMutation(_))
        ));
        assert_eq!(awaited.current(), only_resource, "while its install runs");
        // Publishing the install queues the pass's continuation before settling.
        assert!(scheduler.enqueue_harness_reconciliation_request(
            step.after_automatic_target("codex".to_owned())
        ));
        let _ = scheduler.settle_harness_reconciliation(LibraryExecutionClass::SerializedWrite);
        assert_eq!(
            awaited.current(),
            only_resource,
            "while its continuation waits"
        );

        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        let _ = scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance);
        assert_eq!(
            awaited.current(),
            AwaitedDelivery::Nothing,
            "the pass ended"
        );
        assert!(!scheduler.awaits_delivery());
    }

    /// A whole-Library or Harness pass covers every Resource; paused automatic work covers none,
    /// since nothing will deliver until it resumes.
    #[test]
    fn awaited_delivery_covers_everything_for_a_full_pass_and_nothing_while_paused() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        let awaited = scheduler.awaited_delivery();
        assert!(
            scheduler.enqueue_harness_reconciliation_request(
                HarnessReconciliationRequest::resources(vec![
                    test_id::<ResourceId>("b"),
                    test_id::<ResourceId>("a"),
                ])
                .unwrap_or_else(|| panic!("no Resources selected"))
            )
        );
        assert_eq!(
            awaited.current(),
            AwaitedDelivery::Resources(
                vec![test_id::<ResourceId>("a"), test_id::<ResourceId>("b")].into()
            )
        );
        assert!(scheduler.enqueue_harness_reconciliation(domain::harness::HarnessId::Codex));
        assert_eq!(awaited.current(), AwaitedDelivery::Everything);

        scheduler.set_automatic_paused(true);
        assert_eq!(awaited.current(), AwaitedDelivery::Nothing);
        scheduler.set_automatic_paused(false);
        assert_eq!(awaited.current(), AwaitedDelivery::Everything);
    }

    /// A commit whose job never settled (it panicked) holds nothing once the write lane moves on.
    #[test]
    fn the_write_lane_drops_a_commit_hold_its_job_left_behind() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        scheduler.hold_committed_delivery(&HarnessReconciliationRequest::resource(test_id::<
            ResourceId,
        >(
            "resource"
        )));
        assert!(scheduler.awaits_delivery());
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::SerializedWrite)
                .is_none()
        );
        assert!(!scheduler.awaits_delivery());
    }

    #[test]
    fn long_usage_observation_does_not_hold_the_writer_gate() {
        let activity = ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Activity(
            ActivityScanRequest::full_scan(),
        ));
        // The lane's first observation may initialize token footprints under the storage write
        // session; every later scan leaves queued writes free to run.
        assert!(activity.requires_writer_gate(false));
        assert!(!activity.requires_writer_gate(true));
        assert!(
            !ScheduledLibraryWork::HarnessReconciliation(HarnessReconciliationRequest::all_active())
                .requires_writer_gate(true)
        );
        assert!(
            ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(
                engine::library_runtime::ReconcileRequest {
                    refresh: false,
                    sources: true,
                    source_request: SourceRefreshRequest::full_scan(),
                    plugins: false,
                }
            ))
            .requires_writer_gate(true)
        );
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(
            scheduler.enqueue_resource_draft_write(ResourceDraftWriteRequest::clear(
                test_id::<domain::identifiers::ResourceId>("resource"),
                test_id::<domain::identifiers::DraftId>("draft"),
                engine::responder::channel().0,
            ))
        );
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::SerializedWrite)
                .is_some_and(|write| write.requires_writer_gate(true))
        );
    }

    #[test]
    fn closing_stops_admission_and_releases_every_lane() {
        let (scheduler, read, write, maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        let shutdown = scheduler.shutdown_signal();
        scheduler.close();
        assert!(!scheduler.enqueue_page(ResourcePageRequest::new(0, 10, "closed", None)));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
        let _ = maintenance.try_recv();
        for receiver in [read, write, maintenance, shutdown] {
            assert!(receiver.is_closed());
            assert!(receiver.try_recv().is_err());
        }
    }

    #[test]
    fn follow_up_batches_do_not_inherit_execution_ancestry() -> std::io::Result<()> {
        // Keep a second dispatcher registered while capturing. With a single live dispatcher,
        // tracing-core computes a new callsite's interest from the registering thread's default, so
        // a callsite first hit by a concurrent test without a subscriber stays disabled here.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let output = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(Mutex::new(output.reopen()?))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
            assert!(scheduler.enqueue_all_harness_reconciliation());
            scheduler
                .work_span(LibraryExecutionClass::Maintenance)
                .in_scope(|| {
                    assert!(scheduler.admit(LibraryExecutionClass::SerializedWrite, |_| true));
                });
            scheduler
                .work_span(LibraryExecutionClass::SerializedWrite)
                .in_scope(|| {
                    tracing::warn!("follow-up execution");
                });
        });
        let captured = std::fs::read_to_string(output.path())?;
        let event = captured
            .lines()
            .find(|line| line.contains("follow-up execution"))
            .ok_or_else(|| std::io::Error::other("execution warning missing"))?;
        assert_eq!(event.matches("supervisor.batch").count(), 1, "{event}");
        Ok(())
    }

    #[test]
    fn queued_work_retains_request_context_after_admission_scope_ends() -> std::io::Result<()> {
        use tracing_subscriber::{layer::SubscriberExt, registry::LookupSpan};
        #[derive(Clone)]
        struct CausalLinks(Arc<Mutex<Vec<(String, String)>>>);
        impl<S> tracing_subscriber::Layer<S> for CausalLinks
        where
            S: tracing::Subscriber + for<'a> LookupSpan<'a>,
        {
            fn on_follows_from(
                &self,
                span: &tracing::span::Id,
                follows: &tracing::span::Id,
                context: tracing_subscriber::layer::Context<'_, S>,
            ) {
                let (Some(span), Some(follows), Ok(mut links)) =
                    (context.span(span), context.span(follows), self.0.lock())
                else {
                    panic!("causal link requires live spans and an available capture lock");
                };
                links.push((span.name().to_owned(), follows.name().to_owned()));
            }
        }
        // Keep a second dispatcher registered while capturing. With a single live dispatcher,
        // tracing-core computes a new callsite's interest from the registering thread's default, so
        // a callsite first hit by a concurrent test without a subscriber stays disabled here.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let links = CausalLinks(Arc::default());
        let output = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::registry().with(links.clone()).with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(Mutex::new(output.reopen()?)),
        );
        tracing::subscriber::with_default(subscriber, || {
            let (scheduler, _interactive, _write, _maintenance) = LibraryScheduler::new();
            {
                let _request =
                    tracing::info_span!("test.request", request_id = "retained-request").entered();
                assert!(scheduler.enqueue_reconcile(true, true));
            }
            assert!(
                scheduler
                    .take_next_scheduled(LibraryExecutionClass::Maintenance)
                    .is_some()
            );
            scheduler
                .work_span(LibraryExecutionClass::Maintenance)
                .in_scope(|| {
                    tracing::warn!("correlated execution failure");
                });
        });
        let captured = std::fs::read_to_string(output.path())?;
        let failure = captured
            .lines()
            .find(|line| line.contains("correlated execution failure"))
            .ok_or_else(|| std::io::Error::other("execution warning missing"))?;
        assert!(
            links
                .0
                .lock()
                .map_err(|_| std::io::Error::other("causal links lock poisoned"))?
                .contains(&("supervisor.batch".to_owned(), "test.request".to_owned(),))
        );
        assert!(failure.contains("batch_id"), "{failure}");
        Ok(())
    }

    #[test]
    fn source_progress_ignores_older_completion_and_preserves_pending_work() {
        let (scheduler, _, _, _) = LibraryScheduler::new();
        let first = scheduler.begin_source_check();
        let second = scheduler.begin_source_check();
        scheduler.finish_source_check(first, SourceCheckOutcome::Completed);
        assert!(scheduler.source_check_progress().running);
        let _ = scheduler.enqueue_reconcile(false, true);
        scheduler.finish_source_check(second, SourceCheckOutcome::Failed);
        let progress = scheduler.source_check_progress();
        assert!(!progress.running);
        assert!(progress.pending);
        assert_eq!(progress.last_outcome, Some(SourceCheckOutcome::Failed));
        assert_eq!(progress.operation_id, second);
    }

    #[test]
    fn pause_retains_automatic_scope_and_manual_checks_still_run() {
        let (scheduler, _, _, _) = LibraryScheduler::new();
        scheduler.set_automatic_paused(true);
        let first = std::path::PathBuf::from("/harness/skills/one");
        let second = std::path::PathBuf::from("/harness/skills/two");
        let _ = scheduler.enqueue_automatic_observation(
            false,
            Some(SourceRefreshRequest::dirty_roots([first.clone()])),
            Some(ActivityScanRequest::full_scan()),
        );
        let _ = scheduler.enqueue_automatic_observation(
            false,
            Some(SourceRefreshRequest::dirty_roots([second.clone()])),
            None,
        );
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
        let _ = scheduler.enqueue_reconcile_with_sources(false, SourceRefreshRequest::full_scan());
        assert!(
            matches!(scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance), Some(ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(request))) if request.source_request.full_scan)
        );
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
        scheduler.set_automatic_paused(false);
        assert!(
            matches!(scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance), Some(ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(request))) if request.source_request.dirty_roots == vec![first, second])
        );
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::Maintenance(
                BackgroundLibraryMaintenance::Activity(_)
            ))
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }

    #[test]
    fn prompt_and_context_reads_share_the_bounded_content_lane() {
        let (scheduler, wake_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        assert!(scheduler.enqueue_prompt_command(
            1,
            PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "")),
        ));
        assert!(scheduler.enqueue_context_command(
            1,
            ContextCommand::ReadCollections(engine::content::ContentPageRequest::new(0, 10, "",)),
        ));
        assert_eq!(wake_receiver.try_recv(), Ok(()));
        assert!(wake_receiver.try_recv().is_err());
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::ContentRead(
                ContentReadRequest::Prompt { .. }
            ))
        ));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::ContentRead(
                ContentReadRequest::Context { .. }
            ))
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
                .is_none()
        );
    }

    fn prompt_page(subscriber: SubscriberId, offset: usize, query: &str) -> ContentReadRequest {
        ContentReadRequest::Prompt {
            subscriber,
            command: PromptCommand::ReadPage(engine::content::ContentPageRequest::new(
                offset, 10, query,
            )),
        }
    }
    fn collections(subscriber: SubscriberId, offset: usize, query: &str) -> ContentReadRequest {
        ContentReadRequest::Context {
            subscriber,
            command: ContextCommand::ReadCollections(engine::content::ContentPageRequest::new(
                offset, 10, query,
            )),
        }
    }
    fn documents(collection: &str, query: &str) -> ContentReadRequest {
        ContentReadRequest::Context {
            subscriber: 9,
            command: ContextCommand::ReadDocuments(
                engine::contexts::ContextDocumentPageRequest::new(collection, 0, 10, query),
            ),
        }
    }

    #[test]
    fn newer_content_queries_supersede_only_matching_subscriber_pages() {
        let prompt_detail = ContentReadRequest::Prompt {
            subscriber: 7,
            command: PromptCommand::Read {
                id: test_id::<domain::identifiers::PromptId>("detail"),
            },
        };
        let context_detail = ContentReadRequest::Context {
            subscriber: 7,
            command: ContextCommand::ReadDocument {
                id: "document".to_owned(),
            },
        };

        let cases = [
            (
                "newer prompt query",
                prompt_page(7, 0, "first"),
                prompt_page(7, 0, "latest"),
                true,
            ),
            (
                "other subscriber",
                prompt_page(8, 0, "other"),
                prompt_page(7, 0, "latest"),
                false,
            ),
            (
                "prompt detail read",
                prompt_detail,
                prompt_page(7, 0, "latest"),
                false,
            ),
            (
                "new first page",
                prompt_page(10, 10, "query"),
                prompt_page(10, 0, "query"),
                true,
            ),
            (
                "same query next page",
                collections(9, 0, "query"),
                collections(9, 10, "query"),
                false,
            ),
            (
                "newer collection query",
                collections(7, 0, "first"),
                collections(7, 0, "latest"),
                true,
            ),
            (
                "context detail read",
                context_detail,
                collections(7, 0, "latest"),
                false,
            ),
            (
                "prompt and context lanes",
                prompt_page(7, 0, "first"),
                collections(7, 0, "latest"),
                false,
            ),
            (
                "same document collection",
                documents("collection-a", "first"),
                documents("collection-a", "latest"),
                true,
            ),
            (
                "other document collection",
                documents("collection-b", "first"),
                documents("collection-a", "latest"),
                false,
            ),
        ];
        for (case, queued, newer, superseded) in cases {
            assert_eq!(queued.superseded_by(&newer), superseded, "{case}");
        }
    }

    #[test]
    fn removing_a_subscriber_purges_only_its_queued_content_reads() {
        let (scheduler, _wake_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();

        assert!(scheduler.enqueue_prompt_command(
            13,
            PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "queued")),
        ));
        assert!(scheduler.enqueue_context_command(
            13,
            ContextCommand::ReadDocument {
                id: "detail".to_owned(),
            },
        ));
        assert!(scheduler.enqueue_prompt_command(
            14,
            PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "other")),
        ));

        scheduler.remove_content_reads_for_subscriber(13);

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::ContentRead(ContentReadRequest::Prompt {
                subscriber: 14,
                command: PromptCommand::ReadPage(request),
                ..
            })) if request.query == "other"
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
                .is_none()
        );
    }

    #[test]
    fn replacement_query_is_admitted_when_the_content_lane_is_full() {
        let (scheduler, _wake_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        assert!(scheduler.enqueue_prompt_command(
            12,
            PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "old")),
        ));
        for index in 1..MAX_PENDING_CONTENT_READS {
            assert!(scheduler.enqueue_prompt_command(
                12,
                PromptCommand::Read {
                    id: test_id::<domain::identifiers::PromptId>(format!("detail-{index}")),
                },
            ));
        }

        assert!(scheduler.enqueue_prompt_command(
            12,
            PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "latest")),
        ));
        let mut pages = Vec::new();
        while let Some(work) = scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead)
        {
            if let ScheduledLibraryWork::ContentRead(ContentReadRequest::Prompt {
                command: PromptCommand::ReadPage(request),
                ..
            }) = work
            {
                pages.push(request.query);
            }
        }
        assert_eq!(pages, ["latest"]);
    }

    #[test]
    fn full_reconciliation_subsumes_queued_resource_requests() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_harness_reconciliation_request(
            HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
                "changed"
            ))
        ));
        assert!(scheduler.enqueue_all_harness_reconciliation());
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(request))
                if request.subsumes(&HarnessReconciliationRequest::all_active())
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }

    #[test]
    fn selected_resources_are_bounded_to_the_selection_and_not_conflated()
    -> Result<(), Box<dyn std::error::Error>> {
        let first = test_id::<domain::identifiers::ResourceId>("a");
        let second = test_id::<domain::identifiers::ResourceId>("b");
        assert!(HarnessReconciliationRequest::resources(Vec::new()).is_none());
        let request = HarnessReconciliationRequest::resources(vec![
            second.clone(),
            first.clone(),
            first.clone(),
        ])
        .ok_or("selected resources missing")?;
        assert_eq!(
            request.scope,
            HarnessReconciliationScope::SelectedResources(
                vec![first.clone(), second.clone()].into()
            )
        );
        assert!(request.pending_resource_ids.is_empty());
        let continued = request
            .next_resource(first.clone())
            .ok_or("second resource missing")?;
        assert_eq!(continued.after_resource_id, Some(first));
        let different = HarnessReconciliationRequest::resources(vec![test_id::<
            domain::identifiers::ResourceId,
        >("c")])
        .ok_or("selection missing")?;
        assert!(!request.subsumes(&different));
        assert!(HarnessReconciliationRequest::all_active().subsumes(&request));
        let mut merged = request.clone();
        assert!(merged.merge_selected_resources(&different));
        assert!(merged.merge_selected_resources(&request));
        assert_eq!(
            merged.scope,
            HarnessReconciliationScope::SelectedResources(
                vec![
                    test_id::<domain::identifiers::ResourceId>("a"),
                    second,
                    test_id::<domain::identifiers::ResourceId>("c")
                ]
                .into()
            )
        );
        let mut continued = continued;
        assert!(!continued.merge_selected_resources(&request));
        Ok(())
    }

    #[test]
    fn selected_reconciliation_subsumes_single_resource_in_either_admission_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let selected = HarnessReconciliationRequest::resources(vec![
            test_id::<domain::identifiers::ResourceId>("a"),
            test_id::<domain::identifiers::ResourceId>("b"),
        ])
        .ok_or("selection missing")?;
        let single =
            HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>("a"));
        assert!(selected.subsumes(&single));
        assert!(!single.subsumes(&selected));
        assert!(
            !selected.subsumes(&HarnessReconciliationRequest::resource(test_id::<
                domain::identifiers::ResourceId,
            >(
                "outside"
            )))
        );
        let continued = selected
            .next_resource(test_id::<domain::identifiers::ResourceId>("a"))
            .ok_or("continuation missing")?;
        assert!(!continued.subsumes(&single));
        for requests in [
            [selected.clone(), single.clone()],
            [single, selected.clone()],
        ] {
            let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
            for request in requests {
                assert!(scheduler.enqueue_harness_reconciliation_request(request));
            }
            assert!(
                matches!(scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
                Some(ScheduledLibraryWork::HarnessReconciliation(request)) if request.scope == selected.scope)
            );
            assert!(
                scheduler
                    .take_next_scheduled(LibraryExecutionClass::Maintenance)
                    .is_none()
            );
        }
        Ok(())
    }

    #[test]
    fn fresh_full_reconciliation_replaces_stale_inflight_continuation() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        let Some(ScheduledLibraryWork::HarnessReconciliation(mut running)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
        else {
            panic!("expected reconciliation");
        };
        // An invalidation during execution must survive, but the superseded scan
        // must not continue alongside its replacement.
        assert!(scheduler.enqueue_all_harness_reconciliation());
        running.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>(
            "already-visited",
        ));
        assert!(scheduler.enqueue_harness_reconciliation_request(running));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(request))
                if request.subsumes(&HarnessReconciliationRequest::all_active())
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }

    #[test]
    fn replacement_full_scan_rejects_late_write_continuation() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        let Some(ScheduledLibraryWork::HarnessReconciliation(mut old)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
        else {
            panic!("expected original reconciliation");
        };
        old.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>("visited"));
        assert!(scheduler.enqueue_all_harness_reconciliation());
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        assert!(scheduler.enqueue_harness_reconciliation_request(old));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
        assert!(scheduler.enqueue_harness_reconciliation_request(
            HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
                "visited"
            ))
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
    }

    #[test]
    fn continued_full_scan_preserves_changes_to_already_visited_resources() {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        let Some(ScheduledLibraryWork::HarnessReconciliation(mut running)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
        else {
            panic!("expected reconciliation");
        };
        running.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>("visited"));
        assert!(scheduler.enqueue_harness_reconciliation_request(running));
        let changed = HarnessReconciliationRequest::resource(test_id::<
            domain::identifiers::ResourceId,
        >("visited"));
        assert!(scheduler.enqueue_harness_reconciliation_request(changed.clone()));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(actual)) if actual.subsumes(&changed)
        ));
    }

    #[test]
    fn harness_reconciliation_requests_are_deduplicated() {
        let (scheduler, _interactive_receiver, _write_receiver, wake_receiver) =
            LibraryScheduler::new();
        let request = HarnessReconciliationRequest::harness(domain::harness::HarnessId::Codex);

        assert!(scheduler.enqueue_harness_reconciliation_request(request.clone()));
        assert!(scheduler.enqueue_harness_reconciliation_request(request.clone()));
        assert_eq!(wake_receiver.try_recv(), Ok(()));
        assert!(wake_receiver.try_recv().is_err());
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(actual)) if actual.subsumes(&request)
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }

    #[test]
    fn resource_prompt_and_context_mutations_share_one_fifo_lane() {
        let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        let (library_sender, _library_receiver) = async_channel::bounded(1);
        let (prompt_sender, _prompt_receiver) = engine::responder::channel();
        let (context_sender, _context_receiver) = engine::responder::channel();
        assert!(scheduler.enqueue_mutation(MutationRequest::Library {
            mutation: LibraryMutation::ExportPortablePackage {
                destination: "library".into(),
            },
            result_sender: library_sender,
            journal_id: None,
        }));
        assert!(scheduler.enqueue_mutation(MutationRequest::Prompt {
            mutation: PromptMutation::Create {
                input: domain::inputs::CreatePromptInput {
                    name: "Prompt".into(),
                    description: String::new(),
                    content: "Body".into(),
                    content_format: domain::prompt_context::ContentFormat::Markdown,
                },
            },
            actor: Actor::app(),
            result_sender: prompt_sender,
        }));
        assert!(scheduler.enqueue_mutation(MutationRequest::Context {
            mutation: ContextMutation::CreateCollection {
                title: "Context".into(),
                description: String::new(),
                project_id: None,
            },
            actor: Actor::app(),
            result_sender: context_sender,
        }));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::SerializedWrite(
                SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
            ))
        ));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::SerializedWrite(
                SerializedLibraryWrite::Mutation(MutationRequest::Prompt { .. })
            ))
        ));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::SerializedWrite(
                SerializedLibraryWrite::Mutation(MutationRequest::Context { .. })
            ))
        ));
    }

    #[test]
    fn user_writes_overtake_queued_automatic_mutations() {
        let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        let automatic = LibraryMutation::ExportPortablePackage {
            destination: "automatic".into(),
        };
        assert!(scheduler.enqueue_automatic_harness_mutation(
            automatic,
            HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
                "resource"
            )),
            "target".to_owned(),
        ));
        let (result_sender, _result_receiver) = async_channel::bounded(1);
        assert!(scheduler.enqueue_mutation(MutationRequest::Library {
            mutation: LibraryMutation::ExportPortablePackage {
                destination: "user".into(),
            },
            result_sender,
            journal_id: None,
        }));

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::SerializedWrite(
                SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
            ))
        ));
        let Some(ScheduledLibraryWork::AutomaticHarnessMutation(request)) =
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite)
        else {
            panic!("automatic Harness mutation was not retained");
        };
        assert_eq!(request.target_id, "target");
    }

    #[test]
    fn automatic_mutation_is_served_during_continuously_replenished_primary_writes() {
        let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        assert!(scheduler.enqueue_automatic_harness_mutation(
            LibraryMutation::ExportPortablePackage {
                destination: "automatic".into(),
            },
            HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
                "resource"
            )),
            "target".to_owned(),
        ));
        let (result_sender, _result_receiver) = async_channel::bounded(16);
        for index in 0..pending::MAX_CONSECUTIVE_PRIMARY_TURNS {
            assert!(scheduler.enqueue_mutation(MutationRequest::Library {
                mutation: LibraryMutation::ExportPortablePackage {
                    destination: format!("primary-{index}").into(),
                },
                result_sender: result_sender.clone(),
                journal_id: None,
            }));
        }

        for index in 0..pending::MAX_CONSECUTIVE_PRIMARY_TURNS {
            assert!(matches!(
                scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
                Some(ScheduledLibraryWork::SerializedWrite(
                    SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
                ))
            ));
            assert!(scheduler.enqueue_mutation(MutationRequest::Library {
                mutation: LibraryMutation::ExportPortablePackage {
                    destination: format!("replacement-{index}").into(),
                },
                result_sender: result_sender.clone(),
                journal_id: None,
            }));
        }

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::AutomaticHarnessMutation(_))
        ));
    }

    #[test]
    fn refresh_reconcile_and_page_admission_use_independent_lanes() {
        let (scheduler, page_receiver, write_receiver, wake_receiver) = LibraryScheduler::new();
        let first_page = ResourcePageRequest::new(0, 10, "first", None);
        let latest_page = ResourcePageRequest::new(10, 10, "latest", None);

        assert!(scheduler.enqueue_page(first_page.clone()));
        assert!(scheduler.enqueue_page(latest_page.clone()));
        assert!(scheduler.enqueue_reconcile(false, false));
        assert!(scheduler.enqueue_reconcile(true, true));

        assert_eq!(wake_receiver.try_recv(), Ok(()));
        assert!(wake_receiver.try_recv().is_err());
        assert_eq!(page_receiver.try_recv(), Ok(()));
        assert!(page_receiver.try_recv().is_err());
        assert!(write_receiver.try_recv().is_err());

        match scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance) {
            Some(ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(
                reconcile,
            ))) => {
                assert!(reconcile.refresh);
                assert!(reconcile.sources);
            }
            Some(_) => panic!("unexpected work was admitted before reconcile"),
            None => panic!("reconcile work was not admitted"),
        }
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(page)))
                if page == first_page
        ));
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(page)))
                if page == latest_page
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
                .is_none()
        );
    }

    #[test]
    fn page_admission_does_not_enter_the_serialized_observation_lane() {
        let (scheduler, page_receiver, write_receiver, wake_receiver) = LibraryScheduler::new();
        let page = ResourcePageRequest::new(0, 10, "first", None);

        assert!(scheduler.enqueue_page(page.clone()));
        assert!(scheduler.enqueue_reconcile_with_sources(
            false,
            SourceRefreshRequest::dirty_roots(["/library/.cursor".into()]),
        ));

        assert_eq!(wake_receiver.try_recv(), Ok(()));
        assert!(wake_receiver.try_recv().is_err());
        assert_eq!(page_receiver.try_recv(), Ok(()));
        assert!(page_receiver.try_recv().is_err());
        assert!(write_receiver.try_recv().is_err());

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(actual)))
                if actual == page
        ));
        assert!(matches!(
            scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Reconcile(reconcile))
                if !reconcile.refresh && reconcile.sources
        ));
        assert!(scheduler.take_next_maintenance().is_none());
    }

    #[test]
    fn closed_wake_signal_reports_teardown_without_draining_admitted_work() {
        let (scheduler, page_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        drop(page_receiver);

        let request = ResourcePageRequest::new(0, 10, "teardown", None);
        assert!(!scheduler.enqueue_page(request.clone()));

        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
            Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(actual)))
                if actual == request
        ));
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
                .is_none()
        );
    }

    #[test]
    fn initial_observation_is_state_owned_and_admitted_once_after_indexing() {
        let (scheduler, _read_receiver, _write_receiver, wake_receiver) = LibraryScheduler::new();
        assert_eq!(
            scheduler.initial_observation_state(),
            InitialObservationState::Pending
        );
        assert!(!scheduler.admit_initial_observation(false));
        assert!(wake_receiver.try_recv().is_err());

        scheduler.mark_initial_indexed_ready();
        assert_eq!(
            scheduler.initial_observation_state(),
            InitialObservationState::IndexedReady
        );
        assert!(scheduler.admit_initial_observation(false));
        assert_eq!(wake_receiver.try_recv(), Ok(()));
        assert_eq!(
            scheduler.initial_observation_state(),
            InitialObservationState::Complete
        );
        assert!(!scheduler.admit_initial_observation(false));
        assert!(scheduler.take_next_maintenance().is_none());
        assert!(scheduler.admit_initial_background_work());
        assert!(matches!(
            scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
        ));
        assert!(!scheduler.admit_initial_background_work());
    }

    /// Usage history is read once the startup scan has been queued and no usage pass waits: a
    /// smaller pass that ends before the startup scan runs, or while a follow-up waits, says
    /// nothing about the rest of the history.
    #[test]
    fn usage_history_is_settled_only_after_the_startup_scan_with_nothing_waiting() {
        let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
        assert!(!scheduler.usage_history_settled(), "nothing read yet");

        // A watcher pass can run before the startup scan is even queued.
        let _ = scheduler.enqueue_automatic_observation(
            false,
            None,
            Some(ActivityScanRequest::dirty_harnesses([
                domain::harness::HarnessId::ClaudeCode,
            ])),
        );
        scheduler.mark_initial_indexed_ready();
        assert!(scheduler.admit_initial_observation(false));
        assert!(scheduler.take_next_maintenance().is_some());
        assert!(
            !scheduler.usage_history_settled(),
            "the startup scan hasn't been queued"
        );

        assert!(scheduler.admit_initial_background_work());
        assert!(!scheduler.usage_history_settled(), "the startup scan waits");
        assert!(scheduler.take_next_maintenance().is_some());
        assert!(scheduler.usage_history_settled(), "nothing waits after it");

        // A follow-up over sources still to read keeps it unsettled until it runs.
        let _ = scheduler.enqueue_automatic_observation(
            false,
            None,
            Some(ActivityScanRequest::full_scan()),
        );
        assert!(!scheduler.usage_history_settled());
    }

    /// The first resource page can be accepted before the first indexed refresh answers; the
    /// startup usage scan it asks for then runs with the initial observation.
    #[test]
    fn background_work_asked_for_before_the_initial_observation_runs_with_it() {
        let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        assert!(!scheduler.admit_initial_background_work());
        assert!(scheduler.take_next_maintenance().is_none());

        scheduler.mark_initial_indexed_ready();
        assert!(scheduler.admit_initial_observation(false));
        assert!(matches!(
            scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
        ));
        assert!(!scheduler.admit_initial_background_work());
        assert!(scheduler.take_next_maintenance().is_none());
    }

    #[test]
    fn initial_observation_keeps_source_and_usage_work_in_separate_lanes() {
        let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
            LibraryScheduler::new();
        scheduler.mark_initial_indexed_ready();
        assert!(scheduler.admit_initial_observation(true));
        assert!(matches!(
            scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Reconcile(request))
                if request.sources && request.source_request.full_scan
        ));
        assert!(scheduler.take_next_maintenance().is_none());
        assert!(scheduler.admit_initial_background_work());
        assert!(matches!(
            scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
        ));
    }
}
