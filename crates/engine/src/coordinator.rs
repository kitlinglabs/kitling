//! The per-library coordinator: admission, generation checks, cancellation, and publication.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard};

use crate::commands::{
    self, CommandResult, LibraryCommand, OperationExecutionClass, PublicationStamp,
};
use crate::config::CoordinatorConfig;
use crate::errors::{AdmissionError, CoordinatorError, CoordinatorStateError};
use crate::ids::{Generation, LibraryId, OperationId};
use crate::operation::{Actor, CancellationToken, OperationContext, OperationStatus};
use crate::read_models::LibraryStatusReadModel;

/// Which budget an operation was admitted from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Admission {
    /// A lane's own job, refused at once when the lane budget is full.
    Lane,
    /// A caller outside the lanes. It waits for a slot until the configured deadline.
    Direct,
}

#[derive(Debug)]
struct OperationEntry {
    generation: Generation,
    admission: Admission,
    started_at: std::time::Instant,
    cancellation: CancellationToken,
    execution_class: OperationExecutionClass,
    write_epoch: u64,
    settled_write_epoch: u64,
}

#[derive(Debug)]
struct CoordinatorState {
    generation: Generation,
    next_operation_id: u64,
    write_epoch: u64,
    settled_write_epoch: u64,
    lane_jobs: usize,
    direct_jobs: usize,
    operations: BTreeMap<OperationId, OperationEntry>,
    read_model: LibraryStatusReadModel,
    /// Set once by [`LibraryCoordinator::close`]; no operation is admitted afterwards.
    closed: bool,
}

impl CoordinatorState {
    /// Admitted jobs from both budgets.
    const fn active_jobs(&self) -> usize {
        self.lane_jobs.saturating_add(self.direct_jobs)
    }
}

/// Builds a fresh Adapter for a lane whose Adapter panicked.
type LaneReopen<B> = Box<dyn Fn() -> B + Send + Sync>;

/// One lane's Adapter, behind the mutex a panic poisons.
struct LaneAdapter<B> {
    adapter: B,
    /// Whether this lane already replaced a panicked Adapter. It does so once; a second panic
    /// leaves the lane unusable until the Library reopens.
    reopened: bool,
}

impl<B> LaneAdapter<B> {
    const fn new(adapter: B) -> Mutex<Self> {
        Mutex::new(Self {
            adapter,
            reopened: false,
        })
    }
}

/// Coordinates one library across future GPUI, watcher, and command callers.
pub struct LibraryCoordinator<B> {
    library_id: LibraryId,
    backend: Mutex<LaneAdapter<B>>,
    interactive_backend: Option<Mutex<LaneAdapter<B>>>,
    maintenance_backend: Option<Mutex<LaneAdapter<B>>>,
    /// Builds the Adapter that replaces a panicked one; `None` leaves a panicked lane unusable.
    reopen: Option<LaneReopen<B>>,
    state: Mutex<CoordinatorState>,
    /// Signalled, beside `state`, when a direct job finishes or the coordinator closes.
    direct_slot_freed: Condvar,
    mutation_lane: Mutex<()>,
    config: CoordinatorConfig,
}

impl<B> LibraryCoordinator<B>
where
    B: commands::LibraryCommandExecutor,
{
    /// Creates a coordinator without opening or mutating storage.
    #[must_use]
    pub fn new(library_id: LibraryId, backend: B, config: CoordinatorConfig) -> Self {
        let read_model = LibraryStatusReadModel::empty(library_id.clone());
        Self {
            library_id,
            backend: LaneAdapter::new(backend),
            interactive_backend: None,
            maintenance_backend: None,
            reopen: None,
            state: Mutex::new(CoordinatorState {
                generation: Generation::default(),
                next_operation_id: 0,
                write_epoch: 0,
                settled_write_epoch: 0,
                lane_jobs: 0,
                direct_jobs: 0,
                operations: BTreeMap::new(),
                read_model,
                closed: false,
            }),
            direct_slot_freed: Condvar::new(),
            mutation_lane: Mutex::new(()),
            config,
        }
    }

    /// Creates a coordinator with independent Adapters for each semantic execution class.
    ///
    /// Every Adapter must address the same Library authority. Interactive reads, serialized
    /// writes, and maintenance then have independent occupancy while mutation commits retain one
    /// ordered lane.
    #[must_use]
    pub fn with_runtime_backends(
        library_id: LibraryId,
        backend: B,
        interactive_backend: B,
        maintenance_backend: B,
        config: CoordinatorConfig,
    ) -> Self {
        let mut coordinator = Self::new(library_id, backend, config);
        coordinator.interactive_backend = Some(LaneAdapter::new(interactive_backend));
        coordinator.maintenance_backend = Some(LaneAdapter::new(maintenance_backend));
        coordinator
    }

    /// Lets a lane whose Adapter panicked continue on a fresh Adapter from `reopen`, once per
    /// lane. The panicked Adapter is dropped, never reused: its connections and caches may have
    /// been left mid-update.
    #[must_use]
    pub fn with_lane_reopen(mut self, reopen: impl Fn() -> B + Send + Sync + 'static) -> Self {
        self.reopen = Some(Box::new(reopen));
        self
    }

    /// Returns the coordinator's library identity.
    #[must_use]
    pub const fn library_id(&self) -> &LibraryId {
        &self.library_id
    }

    /// Starts a new refresh generation without admitting work yet.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorStateError::Poisoned`] if another thread panicked while holding
    /// coordinator state.
    pub fn request_refresh(&self) -> Result<Generation, CoordinatorStateError> {
        let mut state = self
            .lock_state()
            .map_err(|_| CoordinatorStateError::Poisoned)?;
        state.generation.0 = state.generation.0.saturating_add(1);
        Ok(state.generation)
    }

    /// Returns the latest refresh generation.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorStateError::Poisoned`] if another thread panicked while holding
    /// coordinator state.
    pub fn current_generation(&self) -> Result<Generation, CoordinatorStateError> {
        let state = self
            .lock_state()
            .map_err(|_| CoordinatorStateError::Poisoned)?;
        Ok(state.generation)
    }

    /// Stops admitting operations and requests cancellation for every non-terminal one, returning
    /// how many were asked to cancel.
    ///
    /// This is the process-lifecycle boundary used during application shutdown. It does not
    /// pretend that a backend has completed cancellation; the durable operation ledger remains the
    /// recovery authority if a safe acknowledgement cannot arrive before the host quit deadline.
    pub fn close(&self) -> usize {
        let Ok(mut state) = self.state.lock() else {
            return 0;
        };
        state.closed = true;
        for entry in state.operations.values() {
            entry.cancellation.cancel();
        }
        // Waiting direct jobs wake to be refused.
        self.direct_slot_freed.notify_all();
        state.operations.len()
    }

    /// Reads the compact model without touching the backend.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorStateError::Poisoned`] if another thread panicked while holding
    /// coordinator state.
    pub fn read_model(&self) -> Result<LibraryStatusReadModel, CoordinatorStateError> {
        let state = self
            .lock_state()
            .map_err(|_| CoordinatorStateError::Poisoned)?;
        Ok(state.read_model.clone())
    }

    /// Reads the compact model in place, without cloning it, while holding the coordinator state
    /// lock. `read` must be brief and must not call back into the coordinator.
    ///
    /// # Errors
    ///
    /// Returns [`CoordinatorStateError::Poisoned`] if another thread panicked while holding
    /// coordinator state.
    pub fn with_read_model<R>(
        &self,
        read: impl FnOnce(&LibraryStatusReadModel) -> R,
    ) -> Result<R, CoordinatorStateError> {
        let state = self
            .lock_state()
            .map_err(|_| CoordinatorStateError::Poisoned)?;
        Ok(read(&state.read_model))
    }

    /// Executes a typed command synchronously.
    ///
    /// The method is intentionally synchronous so a future GPUI caller can place it behind its
    /// own `background_spawn` boundary without coupling the engine to GPUI or an async runtime.
    /// It is admitted from the lanes' budget; callers outside the lanes use
    /// [`Self::execute_direct_as`].
    ///
    /// # Errors
    ///
    /// Returns an admission, coordinator, or backend error when the command cannot complete.
    pub fn execute(
        &self,
        command: LibraryCommand,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        self.execute_operation(command, None, Actor::app(), Admission::Lane)
    }

    /// Executes a typed command on behalf of `actor`, which the durable ledger records for every
    /// mutation the command writes.
    ///
    /// # Errors
    ///
    /// Returns an admission, coordinator, or backend error when the command cannot complete.
    pub fn execute_as(
        &self,
        command: LibraryCommand,
        actor: Actor,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        self.execute_operation(command, None, actor, Admission::Lane)
    }

    /// Executes a typed command on behalf of `actor` for a caller outside the lanes.
    ///
    /// Direct jobs have their own budget, so they never take a lane's slot. When that budget
    /// is full, the call blocks until a direct job finishes or the configured
    /// [`CoordinatorConfig::direct_admission_wait`] passes, so it must not run on a UI thread.
    ///
    /// # Errors
    ///
    /// Returns [`AdmissionError::AtCapacity`] when no direct slot freed in time, and otherwise
    /// the same errors as [`Self::execute_as`].
    pub fn execute_direct_as(
        &self,
        command: LibraryCommand,
        actor: Actor,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        self.execute_operation(command, None, actor, Admission::Direct)
    }

    /// Executes background-derived work on the maintenance Adapter.
    ///
    /// Serialized commands still use the ordered write Adapter. This override is for composite
    /// maintenance workflows that reuse read commands without occupying the interactive Adapter.
    ///
    /// # Errors
    ///
    /// Returns an admission, coordinator, or backend error when the command cannot complete.
    pub fn execute_maintenance(
        &self,
        command: LibraryCommand,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        self.execute_operation(
            command,
            Some(OperationExecutionClass::Maintenance),
            Actor::app(),
            Admission::Lane,
        )
    }

    #[allow(clippy::too_many_lines)]
    fn execute_operation(
        &self,
        command: LibraryCommand,
        execution_class: Option<OperationExecutionClass>,
        actor: Actor,
        admission: Admission,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        let (generation, kind) = command.execution_descriptor();
        let expected_execution_result_kind = command.expected_execution_result_kind();
        let execution_class = if kind.serializes_writes() {
            OperationExecutionClass::SerializedWrite
        } else {
            execution_class.unwrap_or_else(|| kind.execution_class())
        };
        let active = self
            .begin_operation(generation, execution_class, actor, admission)
            .inspect_err(|error| match error {
                CoordinatorError::Admission(AdmissionError::StaleGeneration {
                    expected,
                    actual,
                }) => {
                    tracing::debug!(library_id = %self.library_id, ?kind, ?execution_class,
                        requested_generation = expected.get(), current_generation = actual.get(),
                        outcome = "superseded", "library operation admission rejected");
                }
                CoordinatorError::Admission(AdmissionError::AtCapacity { limit }) => {
                    tracing::warn!(library_id = %self.library_id, ?kind, ?execution_class,
                        ?admission, generation = generation.get(), limit, outcome = "blocked",
                        "library operation admission rejected");
                }
                _ => tracing::error!(library_id = %self.library_id, ?kind, ?execution_class,
                    generation = generation.get(), error = %error,
                    "library operation admission failed"),
            })?;
        let _span = tracing::info_span!(
            "library.operation",
            library_id = %self.library_id,
            operation_id = %active.context.ledger_id,
            sequence = active.id.get(),
            generation = generation.get(),
            ?kind,
            ?execution_class,
        )
        .entered();
        tracing::debug!("operation admitted");
        // Settles the operation as failed on any exit that did not settle it, above all a backend
        // panic unwinding through here, so the job slot and write epoch are always released.
        let _slot = AdmittedSlot {
            coordinator: self,
            id: active.id,
        };
        // The lane guards no data, only ordering, so a panic in an earlier write leaves nothing
        // inconsistent behind it. Recovering the guard keeps one failed write from disabling
        // every later write for the life of the process.
        let mutation_guard =
            (execution_class == OperationExecutionClass::SerializedWrite).then(|| {
                self.mutation_lane
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            });

        if active.context.is_cancelled() {
            drop(mutation_guard);
            return self.finish_cancelled(active.id);
        }

        let backend = match execution_class {
            OperationExecutionClass::InteractiveRead => {
                self.interactive_backend.as_ref().unwrap_or(&self.backend)
            }
            OperationExecutionClass::SerializedWrite => &self.backend,
            OperationExecutionClass::Maintenance => {
                self.maintenance_backend.as_ref().unwrap_or(&self.backend)
            }
        };
        // Unlike the mutation lane, this mutex guards a live Adapter: its index connections and
        // caches. A panic may have left them mid-update, so a poisoned Adapter is never reused:
        // the lane reopens once on a fresh one, and after a second panic every later command on
        // it fails with a typed error until the Library reopens.
        let Some(mut backend_guard) = self.lock_lane(backend) else {
            drop(mutation_guard);
            tracing::error!("library backend is unusable after an earlier panic");
            self.finish_failed(active.id);
            return Err(CoordinatorError::BackendPoisoned {
                operation_id: active.id,
            });
        };
        let backend_result = backend_guard.adapter.execute_library_command(
            &self.library_id,
            command,
            &active.context,
        );

        let result = match backend_result {
            Ok(execution) if execution.satisfies(expected_execution_result_kind) => {
                self.finish_execution(active.id, execution)
            }
            Err(commands::ExecutionError::Backend(source)) => {
                tracing::warn!(error = %source, "library operation failed");
                self.finish_failed(active.id);
                Err(CoordinatorError::Backend {
                    operation_id: active.id,
                    source,
                })
            }
            Err(commands::ExecutionError::Invalid(reason)) => {
                tracing::warn!(%reason, "library operation refused its input");
                self.finish_failed(active.id);
                Err(CoordinatorError::InvalidCommand {
                    operation_id: active.id,
                    reason,
                })
            }
            Ok(_) | Err(commands::ExecutionError::Unexpected) => {
                tracing::error!("library operation returned an unexpected result");
                self.finish_failed(active.id);
                Err(CoordinatorError::UnexpectedBackendResult {
                    operation_id: active.id,
                })
            }
        };
        drop(backend_guard);
        drop(mutation_guard);
        result
    }

    /// Locks one lane's Adapter, replacing it with a fresh one when an earlier panic poisoned
    /// it and the lane has not been reopened yet. `None` when the lane is unusable.
    fn lock_lane<'lane>(
        &self,
        lane: &'lane Mutex<LaneAdapter<B>>,
    ) -> Option<MutexGuard<'lane, LaneAdapter<B>>> {
        let poisoned = match lane.lock() {
            Ok(guard) => return Some(guard),
            Err(poisoned) => poisoned,
        };
        let reopen = self.reopen.as_ref()?;
        let mut guard = poisoned.into_inner();
        if guard.reopened {
            return None;
        }
        // Dropping the panicked Adapter closes its connections, rolling back anything it left
        // open.
        guard.adapter = reopen();
        guard.reopened = true;
        lane.clear_poison();
        tracing::warn!("library backend lane reopened after a panic");
        Some(guard)
    }

    fn begin_operation(
        &self,
        generation: Generation,
        execution_class: OperationExecutionClass,
        actor: Actor,
        admission: Admission,
    ) -> Result<ActiveOperation, CoordinatorError<B::Error>> {
        let mut state = self.lock_state().map_err(|_| CoordinatorError::Poisoned)?;
        if admission == Admission::Direct {
            state = self.wait_for_direct_slot(state)?;
        }
        if state.closed {
            return Err(CoordinatorError::Admission(AdmissionError::Closed));
        }
        if execution_class == OperationExecutionClass::Maintenance && generation != state.generation
        {
            return Err(CoordinatorError::Admission(
                AdmissionError::StaleGeneration {
                    expected: generation,
                    actual: state.generation,
                },
            ));
        }
        let (admitted, limit) = match admission {
            Admission::Lane => (state.lane_jobs, self.config.max_admitted_jobs()),
            Admission::Direct => (state.direct_jobs, self.config.max_direct_jobs()),
        };
        if admitted >= limit {
            return Err(CoordinatorError::Admission(AdmissionError::AtCapacity {
                limit,
            }));
        }
        if execution_class == OperationExecutionClass::SerializedWrite {
            state.write_epoch = state.write_epoch.saturating_add(1);
        }

        state.next_operation_id = state.next_operation_id.saturating_add(1);
        let id = OperationId(state.next_operation_id);
        let ledger_id = uuid::Uuid::new_v4().to_string();
        let cancellation = CancellationToken::new();
        let write_epoch = state.write_epoch;
        let settled_write_epoch = state.settled_write_epoch;
        state.operations.insert(
            id,
            OperationEntry {
                generation,
                admission,
                started_at: std::time::Instant::now(),
                cancellation: cancellation.clone(),
                execution_class,
                write_epoch,
                settled_write_epoch,
            },
        );
        match admission {
            Admission::Lane => state.lane_jobs = state.lane_jobs.saturating_add(1),
            Admission::Direct => state.direct_jobs = state.direct_jobs.saturating_add(1),
        }
        state.read_model.active_operation_count = state.active_jobs();
        drop(state);
        Ok(ActiveOperation {
            id,
            context: OperationContext {
                id,
                ledger_id,
                generation,
                cancellation,
                actor,
            },
        })
    }

    fn finish_execution(
        &self,
        operation_id: OperationId,
        execution: commands::ExecutionResult,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        let mut state = self.lock_state().map_err(|_| CoordinatorError::Poisoned)?;
        let current = state.generation;
        let Some(entry) = state.operations.get(&operation_id) else {
            return Err(CoordinatorError::OperationStateLost { operation_id });
        };
        let execution_class = entry.execution_class;
        let operation_generation = entry.generation;
        let operation_write_epoch = entry.write_epoch;
        let operation_settled_write_epoch = entry.settled_write_epoch;
        if execution_class == OperationExecutionClass::SerializedWrite {
            state.settled_write_epoch = state.settled_write_epoch.saturating_add(1);
        }
        let is_current = execution_class != OperationExecutionClass::Maintenance
            || (operation_generation == current
                && operation_write_epoch == state.write_epoch
                && operation_settled_write_epoch == state.settled_write_epoch);
        let status = if execution.is_cancelled() {
            OperationStatus::Cancelled
        } else if is_current {
            OperationStatus::Completed
        } else {
            OperationStatus::Stale
        };
        self.finish_operation(&mut state, operation_id, status)?;
        if status == OperationStatus::Stale {
            return Ok(CommandResult::Stale);
        }
        let result = execution.into_command_result(&PublicationStamp {
            library_id: &self.library_id,
            generation: operation_generation,
            active_operation_count: state.active_jobs(),
        });
        if let Some(read_model) = result.published_read_model() {
            state.read_model = read_model.clone();
        }
        drop(state);
        Ok(result)
    }

    fn finish_cancelled(
        &self,
        operation_id: OperationId,
    ) -> Result<CommandResult, CoordinatorError<B::Error>> {
        self.finish_execution(operation_id, commands::ExecutionResult::Cancelled)
    }

    /// Settles `operation_id` as failed. A no-op once the operation has settled.
    fn finish_failed(&self, operation_id: OperationId) {
        if let Ok(mut state) = self.state.lock() {
            let write_epoch = state.operations.get(&operation_id).and_then(|entry| {
                (entry.execution_class == OperationExecutionClass::SerializedWrite)
                    .then_some(entry.write_epoch)
            });
            if write_epoch.is_some() {
                state.settled_write_epoch = state.settled_write_epoch.saturating_add(1);
            }
            let _ = self.finish_operation(&mut state, operation_id, OperationStatus::Failed);
        }
    }

    fn finish_operation(
        &self,
        state: &mut CoordinatorState,
        operation_id: OperationId,
        status: OperationStatus,
    ) -> Result<(), CoordinatorError<B::Error>> {
        let Some(entry) = state.operations.remove(&operation_id) else {
            return Err(CoordinatorError::OperationStateLost { operation_id });
        };
        tracing::debug!(
            ?status,
            elapsed_us = entry.started_at.elapsed().as_micros(),
            "operation finished"
        );
        match entry.admission {
            Admission::Lane => state.lane_jobs = state.lane_jobs.saturating_sub(1),
            Admission::Direct => {
                state.direct_jobs = state.direct_jobs.saturating_sub(1);
                // Every waiter rechecks; one that timed out at the same moment must not swallow
                // the only wake-up.
                self.direct_slot_freed.notify_all();
            }
        }
        state.read_model.active_operation_count = state.active_jobs();
        Ok(())
    }

    /// Waits, releasing `state` meanwhile, until a direct slot is free, the coordinator closes,
    /// or the direct admission deadline passes. The caller then checks which one happened.
    fn wait_for_direct_slot<'state>(
        &self,
        state: MutexGuard<'state, CoordinatorState>,
    ) -> Result<MutexGuard<'state, CoordinatorState>, CoordinatorError<B::Error>> {
        let limit = self.config.max_direct_jobs();
        let full = |state: &CoordinatorState| !state.closed && state.direct_jobs >= limit;
        if full(&state) {
            tracing::debug!(library_id = %self.library_id, limit, "direct admission waiting for a slot");
        }
        self.direct_slot_freed
            .wait_timeout_while(state, self.config.direct_admission_wait(), |state| {
                full(state)
            })
            .map(|(state, _)| state)
            .map_err(|_| CoordinatorError::Poisoned)
    }

    fn lock_state(&self) -> Result<MutexGuard<'_, CoordinatorState>, CoordinatorStateError> {
        self.state
            .lock()
            .map_err(|_| CoordinatorStateError::Poisoned)
    }
}

struct ActiveOperation {
    id: OperationId,
    context: OperationContext,
}

/// Settles an admitted operation as failed when it drops without having settled.
struct AdmittedSlot<'a, B>
where
    B: commands::LibraryCommandExecutor,
{
    coordinator: &'a LibraryCoordinator<B>,
    id: OperationId,
}

impl<B> Drop for AdmittedSlot<'_, B>
where
    B: commands::LibraryCommandExecutor,
{
    fn drop(&mut self) {
        self.coordinator.finish_failed(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_runtime::MAX_RESOURCE_REVISION_PAGE_SIZE;
    use crate::mutations::*;
    use crate::queries::*;
    use crate::read_models::*;
    use domain::draft::{ResourceDraft, ResourceDraftWriteOutcome};
    use domain::identifiers::{DraftGeneration, DraftId, ResourceId};
    use domain::resource::ResourceKind;
    use std::fmt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{SyncSender, sync_channel};
    use std::thread;
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    struct TestError;

    impl fmt::Display for TestError {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("test backend error")
        }
    }

    impl std::error::Error for TestError {}

    fn resource_draft(generation: u64) -> ResourceDraft {
        ResourceDraft::try_new(
            crate::test_support::test_id::<DraftId>("draft"),
            crate::test_support::test_id::<ResourceId>("resource"),
            None,
            domain::identifiers::BundleDigest::try_new("test-digest")
                .unwrap_or_else(|error| panic!("bundle digest: {error}")),
            ResourceKind::Skill,
            "Draft".to_owned(),
            String::new(),
            Vec::new(),
            "# Draft".to_owned(),
            DraftGeneration::try_new(generation)
                .unwrap_or_else(|error| panic!("draft generation: {error}")),
            "2026-08-23T00:00:00Z".to_owned(),
        )
        .unwrap_or_else(|error| panic!("resource draft: {error}"))
    }

    fn coordinator<B>(backend: B, max_admitted_jobs: usize) -> LibraryCoordinator<B>
    where
        B: commands::LibraryCommandExecutor,
    {
        let config = match CoordinatorConfig::new(max_admitted_jobs) {
            Ok(config) => config,
            Err(error) => panic!("valid test config: {error}"),
        };
        LibraryCoordinator::new(LibraryId::from_u128(1), backend, config)
    }

    struct WrongResultBackend;

    impl commands::LibraryCommandExecutor for WrongResultBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            _command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            Ok(commands::ExecutionResult::Mutation {
                read_model: LibraryStatusReadModel::empty(library.clone()),
                outcome: MutationOutcome::Completed,
            })
        }
    }

    #[test]
    fn coordinator_rejects_a_focused_executor_success_for_the_wrong_command() {
        let coordinator = coordinator(WrongResultBackend, 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));

        let result = coordinator.execute(LibraryCommand::Refresh { generation });

        assert!(matches!(
            result,
            Err(CoordinatorError::UnexpectedBackendResult {
                operation_id: OperationId(1)
            })
        ));
        assert_eq!(
            coordinator
                .read_model()
                .unwrap_or_else(|error| panic!("read model: {error}"))
                .active_operation_count,
            0
        );
        assert_eq!(
            coordinator.with_read_model(|model| model.active_operation_count),
            Ok(0)
        );
    }

    #[derive(Default)]
    struct DraftBackend {
        draft: Option<ResourceDraft>,
    }

    impl commands::LibraryCommandExecutor for DraftBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            _library: &LibraryId,
            command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            match command {
                LibraryCommand::ReadResourceDraft { .. } => {
                    Ok(commands::ExecutionResult::ResourceDraft {
                        draft: self.draft.clone(),
                    })
                }
                LibraryCommand::PersistResourceDraft { draft, .. } => {
                    let generation = draft.generation();
                    self.draft = Some(*draft);
                    Ok(commands::ExecutionResult::ResourceDraftPersisted {
                        outcome: ResourceDraftWriteOutcome::Persisted { generation },
                    })
                }
                LibraryCommand::ClearResourceDraft { draft_id, .. } => {
                    let removed = self
                        .draft
                        .as_ref()
                        .is_some_and(|draft| *draft.draft_id() == draft_id);
                    if removed {
                        self.draft = None;
                    }
                    Ok(commands::ExecutionResult::ResourceDraftCleared { draft_id, removed })
                }
                _ => Err(commands::ExecutionError::Unexpected),
            }
        }
    }

    #[test]
    fn draft_commands_preserve_typed_results_without_publishing_resource_mutations() {
        let coordinator = coordinator(DraftBackend::default(), 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let draft = resource_draft(7);

        let persisted = coordinator.execute(LibraryCommand::PersistResourceDraft {
            generation,
            draft: Box::new(draft.clone()),
        });
        assert!(matches!(
            persisted,
            Ok(CommandResult::ResourceDraftPersisted {
                outcome: ResourceDraftWriteOutcome::Persisted { generation },
                ..
            }) if generation == draft.generation()
        ));

        let read = coordinator.execute(LibraryCommand::ReadResourceDraft {
            generation,
            resource_id: draft.resource_id().clone(),
        });
        assert!(matches!(
            read,
            Ok(CommandResult::ResourceDraft {
                draft: Some(actual),
                ..
            }) if actual == draft
        ));

        let cleared = coordinator.execute(LibraryCommand::ClearResourceDraft {
            generation,
            draft_id: draft.draft_id().clone(),
        });
        assert!(matches!(
            cleared,
            Ok(CommandResult::ResourceDraftCleared { removed: true, .. })
        ));
    }

    #[test]
    fn a_poisoned_mutation_lane_does_not_disable_writes() {
        let coordinator = coordinator(DraftBackend::default(), 1);
        std::thread::scope(|scope| {
            let poisoned = scope
                .spawn(|| {
                    let _guard = coordinator
                        .mutation_lane
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    panic!("poison the mutation lane");
                })
                .join();
            assert!(poisoned.is_err());
        });
        assert!(coordinator.mutation_lane.is_poisoned());
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));

        let persisted = coordinator.execute(LibraryCommand::PersistResourceDraft {
            generation,
            draft: Box::new(resource_draft(3)),
        });

        assert!(
            matches!(persisted, Ok(CommandResult::ResourceDraftPersisted { .. })),
            "{persisted:?}"
        );
    }

    /// Panics inside every command, as a storage or Harness bug would.
    struct PanickingBackend;

    impl commands::LibraryCommandExecutor for PanickingBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            _library: &LibraryId,
            _command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            panic!("injected backend panic");
        }
    }

    #[test]
    fn a_backend_panic_releases_its_job_slot() {
        let coordinator = coordinator(PanickingBackend, 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            coordinator.execute(LibraryCommand::Refresh { generation })
        }));
        assert!(panicked.is_err());
        assert_eq!(
            coordinator.with_read_model(|model| model.active_operation_count),
            Ok(0)
        );

        let next = coordinator.execute(LibraryCommand::Refresh { generation });
        assert!(
            matches!(
                next,
                Err(CoordinatorError::BackendPoisoned {
                    operation_id: OperationId(2)
                })
            ),
            "{next:?}"
        );
        assert_eq!(
            coordinator.with_read_model(|model| model.active_operation_count),
            Ok(0)
        );
    }

    /// Panics inside its command until the lane replaces it with a working Adapter.
    enum ReopenedBackend {
        Panicking,
        Working(Box<DraftBackend>),
    }

    impl commands::LibraryCommandExecutor for ReopenedBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            match self {
                Self::Panicking => panic!("injected backend panic"),
                Self::Working(backend) => {
                    backend.execute_library_command(library, command, operation)
                }
            }
        }
    }

    fn persist_after_panic(
        coordinator: &LibraryCoordinator<ReopenedBackend>,
    ) -> Result<CommandResult, CoordinatorError<TestError>> {
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let save = || LibraryCommand::PersistResourceDraft {
            generation,
            draft: Box::new(resource_draft(1)),
        };
        let panicked =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| coordinator.execute(save())));
        assert!(panicked.is_err());
        coordinator.execute(save())
    }

    #[test]
    fn a_save_after_a_backend_panic_runs_on_a_reopened_lane() {
        let coordinator = coordinator(ReopenedBackend::Panicking, 1)
            .with_lane_reopen(|| ReopenedBackend::Working(Box::default()));

        let saved = persist_after_panic(&coordinator);

        assert!(
            matches!(saved, Ok(CommandResult::ResourceDraftPersisted { .. })),
            "{saved:?}"
        );
    }

    #[test]
    fn a_lane_reopens_once_and_a_second_panic_leaves_it_unusable() {
        let coordinator = coordinator(ReopenedBackend::Panicking, 1)
            .with_lane_reopen(|| ReopenedBackend::Panicking);
        // The first panic poisons the lane; the reopened Adapter panics again.
        for _ in 0..2 {
            let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                coordinator.execute(LibraryCommand::Refresh {
                    generation: Generation::default(),
                })
            }));
            assert!(panicked.is_err());
        }

        let unusable = coordinator.execute(LibraryCommand::Refresh {
            generation: Generation::default(),
        });

        assert!(
            matches!(unusable, Err(CoordinatorError::BackendPoisoned { .. })),
            "{unusable:?}"
        );
        assert_eq!(
            crate::errors::RequestError::from_coordinator(
                &unusable.err().unwrap_or_else(|| panic!("an unusable lane"))
            ),
            crate::errors::RequestError::Unusable
        );
    }

    #[test]
    fn no_operation_is_admitted_after_close() {
        let coordinator = coordinator(DraftBackend::default(), 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        coordinator.close();

        let read = coordinator.execute(LibraryCommand::ReadResourceDraft {
            generation,
            resource_id: crate::test_support::test_id::<ResourceId>("resource"),
        });

        assert!(
            matches!(
                read,
                Err(CoordinatorError::Admission(AdmissionError::Closed))
            ),
            "{read:?}"
        );
    }

    /// Refuses every command's input, as a bounds check in the command table does.
    struct RefusingInput;

    impl commands::LibraryCommandExecutor for RefusingInput {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            _library: &LibraryId,
            _command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            Err(commands::ExecutionError::Invalid(
                "the run's times are out of order".to_owned(),
            ))
        }
    }

    #[test]
    fn a_refused_input_fails_as_invalid_with_its_reason() {
        let coordinator = coordinator(RefusingInput, 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let Err(error) = coordinator.execute(LibraryCommand::ReadEvalSkills { generation }) else {
            panic!("the input is refused");
        };
        assert_eq!(
            crate::errors::RequestError::from_coordinator(&error),
            crate::errors::RequestError::Invalid {
                reason: "the run's times are out of order".to_owned()
            }
        );
    }

    #[test]
    fn direct_revision_commands_reject_unbounded_page_limits() {
        let coordinator = coordinator(DraftBackend::default(), 1);
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let result = coordinator.execute(LibraryCommand::ReadResourceRevisions {
            generation,
            resource_id: crate::test_support::test_id::<ResourceId>("resource"),
            limit: MAX_RESOURCE_REVISION_PAGE_SIZE.saturating_add(1),
            include_unpublished: false,
        });
        assert!(matches!(
            result,
            Err(CoordinatorError::UnexpectedBackendResult { .. })
        ));
    }

    struct BlockingBackend {
        started: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
    }

    impl commands::LibraryCommandExecutor for BlockingBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            let mut read_model = LibraryStatusReadModel::empty(library.clone());
            match command {
                LibraryCommand::Refresh { .. } => {
                    self.started.wait();
                    self.release.wait();
                    Ok(commands::ExecutionResult::Completed { read_model })
                }
                LibraryCommand::ReadResourcePage { request, .. } => {
                    Ok(commands::ExecutionResult::Page {
                        page: ResourcePage::empty(
                            library.clone(),
                            operation.generation(),
                            &request,
                        ),
                    })
                }
                LibraryCommand::Mutate { .. } => {
                    read_model.resource_count = 1;
                    Ok(commands::ExecutionResult::Mutation {
                        read_model,
                        outcome: MutationOutcome::Completed,
                    })
                }
                _ => Err(commands::ExecutionError::Unexpected),
            }
        }
    }

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum PublicationRaceCommand {
        Refresh,
        Mutation,
        None,
    }

    struct PublicationRaceBackend {
        blocked_command: PublicationRaceCommand,
        started: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
    }

    struct FinishOrderBackend {
        first_returning: SyncSender<()>,
        first_release: Arc<std::sync::Barrier>,
        second_started: SyncSender<()>,
        calls: usize,
    }

    impl commands::LibraryCommandExecutor for FinishOrderBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            if !matches!(command, LibraryCommand::Mutate { .. }) {
                return Err(commands::ExecutionError::Unexpected);
            }
            self.calls += 1;
            if self.calls == 1 {
                let _ = self.first_returning.send(());
                self.first_release.wait();
            } else {
                let _ = self.second_started.send(());
            }
            let mut read_model = LibraryStatusReadModel::empty(library.clone());
            read_model.resource_count = self.calls;
            Ok(commands::ExecutionResult::Mutation {
                read_model,
                outcome: MutationOutcome::Completed,
            })
        }
    }

    impl commands::LibraryCommandExecutor for PublicationRaceBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            let command_kind = match &command {
                LibraryCommand::Refresh { .. } => PublicationRaceCommand::Refresh,
                LibraryCommand::Mutate { .. } => PublicationRaceCommand::Mutation,
                _ => return Err(commands::ExecutionError::Unexpected),
            };
            if command_kind == self.blocked_command {
                self.started.wait();
                self.release.wait();
            }
            let mut read_model = LibraryStatusReadModel::empty(library.clone());
            match command {
                LibraryCommand::Refresh { .. } => {
                    Ok(commands::ExecutionResult::Completed { read_model })
                }
                LibraryCommand::Mutate { .. } => {
                    read_model.resource_count = 1;
                    Ok(commands::ExecutionResult::Mutation {
                        read_model,
                        outcome: MutationOutcome::Completed,
                    })
                }
                _ => Err(commands::ExecutionError::Unexpected),
            }
        }
    }

    #[test]
    fn bounded_admission_applies_backpressure() -> Result<(), Box<dyn std::error::Error>> {
        // Keep a second dispatcher registered while capturing. With a single live dispatcher,
        // tracing-core computes a new callsite's interest from the registering thread's default, so
        // a callsite first hit by a concurrent test without a subscriber stays disabled here.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let capture = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(capture.reopen()?))
            .finish();
        let started = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let coordinator = Arc::new(coordinator(
            BlockingBackend {
                started: started.clone(),
                release: release.clone(),
            },
            1,
        ));
        let generation = match coordinator.request_refresh() {
            Ok(generation) => generation,
            Err(error) => panic!("coordinator state: {error}"),
        };
        let running = coordinator.clone();
        let first = thread::spawn(move || running.execute(LibraryCommand::Refresh { generation }));

        started.wait();
        let second = tracing::subscriber::with_default(subscriber, || {
            coordinator.execute(LibraryCommand::Refresh { generation })
        });
        release.wait();
        assert!(matches!(
            second,
            Err(CoordinatorError::Admission(AdmissionError::AtCapacity {
                limit: 1
            }))
        ));
        let Ok(first_result) = first.join() else {
            panic!("blocking backend thread panicked")
        };
        assert!(matches!(first_result, Ok(CommandResult::Completed { .. })));
        let saved = std::fs::read_to_string(capture.path())?;
        for field in [
            "library operation admission rejected",
            "blocked",
            "limit=1",
            "kind=Refresh",
        ] {
            assert!(saved.contains(field), "missing {field}: {saved}");
        }
        Ok(())
    }

    #[test]
    fn interactive_and_serialized_work_is_not_invalidated_by_maintenance() {
        let started = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let backend = || BlockingBackend {
            started: started.clone(),
            release: release.clone(),
        };
        let config = CoordinatorConfig::new(3)
            .unwrap_or_else(|error| panic!("valid coordinator config: {error}"));
        let coordinator = Arc::new(LibraryCoordinator::with_runtime_backends(
            LibraryId::from_u128(1),
            backend(),
            backend(),
            backend(),
            config,
        ));
        let generation = coordinator
            .request_refresh()
            .unwrap_or_else(|error| panic!("coordinator state: {error}"));
        let refresh_coordinator = Arc::clone(&coordinator);
        let refresh = thread::spawn(move || {
            refresh_coordinator.execute(LibraryCommand::Refresh { generation })
        });

        started.wait();
        let newer_generation = coordinator
            .request_refresh()
            .unwrap_or_else(|error| panic!("coordinator state: {error}"));
        assert!(newer_generation > generation);
        let (page_sender, page_receiver) = std::sync::mpsc::sync_channel(1);
        let page_coordinator = Arc::clone(&coordinator);
        let page = thread::spawn(move || {
            let result = page_coordinator.execute(LibraryCommand::ReadResourcePage {
                generation,
                request: ResourcePageRequest::new(0, 10, "", None),
            });
            let _ = page_sender.send(result);
        });
        let page_result = page_receiver.recv_timeout(Duration::from_secs(1));
        let mutation_result = coordinator.execute(LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::ExportPortablePackage {
                destination: "test".into(),
            },
        });
        release.wait();

        assert!(matches!(page_result, Ok(Ok(CommandResult::Page { .. }))));
        assert!(matches!(
            mutation_result,
            Ok(CommandResult::Mutation { .. })
        ));
        assert!(matches!(refresh.join(), Ok(Ok(CommandResult::Stale))));
        assert!(page.join().is_ok());
        assert_eq!(
            coordinator
                .read_model()
                .unwrap_or_else(|error| panic!("read model: {error}"))
                .resource_count,
            1
        );
    }

    #[test]
    fn maintenance_admitted_during_a_write_cannot_regress_its_read_model() {
        let mutation_started = Arc::new(std::sync::Barrier::new(2));
        let mutation_release = Arc::new(std::sync::Barrier::new(2));
        let maintenance_started = Arc::new(std::sync::Barrier::new(2));
        let maintenance_release = Arc::new(std::sync::Barrier::new(2));
        let idle_barrier = Arc::new(std::sync::Barrier::new(1));
        let backend = |blocked_command, started, release| PublicationRaceBackend {
            blocked_command,
            started,
            release,
        };
        let config = CoordinatorConfig::new(3)
            .unwrap_or_else(|error| panic!("valid coordinator config: {error}"));
        let coordinator = Arc::new(LibraryCoordinator::with_runtime_backends(
            LibraryId::from_u128(1),
            backend(
                PublicationRaceCommand::Mutation,
                Arc::clone(&mutation_started),
                Arc::clone(&mutation_release),
            ),
            backend(
                PublicationRaceCommand::None,
                Arc::clone(&idle_barrier),
                Arc::clone(&idle_barrier),
            ),
            backend(
                PublicationRaceCommand::Refresh,
                Arc::clone(&maintenance_started),
                Arc::clone(&maintenance_release),
            ),
            config,
        ));
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));

        let mutation_coordinator = Arc::clone(&coordinator);
        let mutation = thread::spawn(move || {
            mutation_coordinator.execute(LibraryCommand::Mutate {
                generation,
                mutation: LibraryMutation::ExportPortablePackage {
                    destination: "test".into(),
                },
            })
        });
        mutation_started.wait();

        let maintenance_coordinator = Arc::clone(&coordinator);
        let maintenance = thread::spawn(move || {
            maintenance_coordinator.execute(LibraryCommand::Refresh { generation })
        });
        maintenance_started.wait();
        mutation_release.wait();
        assert!(matches!(
            mutation.join(),
            Ok(Ok(CommandResult::Mutation { .. }))
        ));
        maintenance_release.wait();
        assert!(matches!(maintenance.join(), Ok(Ok(CommandResult::Stale))));
        assert_eq!(
            coordinator
                .read_model()
                .unwrap_or_else(|error| panic!("read model: {error}"))
                .resource_count,
            1
        );
    }

    #[test]
    fn serialized_backend_guard_is_held_through_publication() {
        let (first_returning_sender, first_returning_receiver) = sync_channel(1);
        let (second_started_sender, second_started_receiver) = sync_channel(1);
        let first_release = Arc::new(std::sync::Barrier::new(2));
        let coordinator = Arc::new(coordinator(
            FinishOrderBackend {
                first_returning: first_returning_sender,
                first_release: Arc::clone(&first_release),
                second_started: second_started_sender,
                calls: 0,
            },
            2,
        ));
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let mutation = || LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::ExportPortablePackage {
                destination: "test".into(),
            },
        };
        let first_command = mutation();
        let second_command = mutation();

        let first_coordinator = Arc::clone(&coordinator);
        let first = thread::spawn(move || first_coordinator.execute(first_command));
        first_returning_receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|error| panic!("first backend did not return: {error}"));
        let second_coordinator = Arc::clone(&coordinator);
        let second = thread::spawn(move || second_coordinator.execute(second_command));
        let mut second_admitted = false;
        let admission_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < admission_deadline {
            if coordinator
                .read_model()
                .is_ok_and(|model| model.active_operation_count == 2)
            {
                second_admitted = true;
                break;
            }
            thread::yield_now();
        }
        assert!(second_admitted);
        let state_guard = coordinator
            .state
            .lock()
            .unwrap_or_else(|_| panic!("coordinator state poisoned"));
        first_release.wait();
        assert!(
            second_started_receiver
                .recv_timeout(Duration::from_millis(50))
                .is_err()
        );
        drop(state_guard);
        second_started_receiver
            .recv_timeout(Duration::from_secs(1))
            .unwrap_or_else(|error| panic!("second backend did not start: {error}"));

        assert!(matches!(
            first.join(),
            Ok(Ok(CommandResult::Mutation { .. }))
        ));
        assert!(matches!(
            second.join(),
            Ok(Ok(CommandResult::Mutation { .. }))
        ));
        assert_eq!(
            coordinator
                .read_model()
                .unwrap_or_else(|error| panic!("read model: {error}"))
                .resource_count,
            2
        );
    }

    struct SerialBackend {
        active: Arc<AtomicUsize>,
        maximum: Arc<AtomicUsize>,
        first_started: Arc<std::sync::Barrier>,
        first_release: Arc<std::sync::Barrier>,
        calls: usize,
    }

    impl commands::LibraryCommandExecutor for SerialBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            _operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            if !matches!(command, LibraryCommand::Mutate { .. }) {
                return Err(commands::ExecutionError::Unexpected);
            }
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.maximum.fetch_max(active, Ordering::SeqCst);
            self.calls += 1;
            if self.calls == 1 {
                self.first_started.wait();
                self.first_release.wait();
            }
            self.active.fetch_sub(1, Ordering::SeqCst);
            Ok(commands::ExecutionResult::Mutation {
                read_model: LibraryStatusReadModel::empty(library.clone()),
                outcome: MutationOutcome::Completed,
            })
        }
    }

    #[test]
    fn mutations_are_serialized_per_library() {
        let active = Arc::new(AtomicUsize::new(0));
        let maximum = Arc::new(AtomicUsize::new(0));
        let first_started = Arc::new(std::sync::Barrier::new(2));
        let first_release = Arc::new(std::sync::Barrier::new(2));
        let coordinator = Arc::new(coordinator(
            SerialBackend {
                active,
                maximum: maximum.clone(),
                first_started: first_started.clone(),
                first_release: first_release.clone(),
                calls: 0,
            },
            2,
        ));
        let generation = match coordinator.current_generation() {
            Ok(generation) => generation,
            Err(error) => panic!("coordinator state: {error}"),
        };
        let mutation = || LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::CreateResource {
                input: domain::inputs::CreateResourceInput {
                    name: "Test resource".into(),
                    description: String::new(),
                    kind: ResourceKind::Skill,
                    content: "# Test".into(),
                    tags: Vec::new(),
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                },
                project_id: None,
                idempotency_key: None,
            },
        };
        let first_command = mutation();
        let second_command = mutation();
        let first_coordinator = coordinator.clone();
        let first = thread::spawn(move || first_coordinator.execute(first_command));
        first_started.wait();
        let second_coordinator = coordinator.clone();
        let second = thread::spawn(move || second_coordinator.execute(second_command));

        let mut observed_two_admitted = false;
        for _ in 0..10_000 {
            if let Ok(model) = coordinator.read_model()
                && model.active_operation_count == 2
            {
                observed_two_admitted = true;
                break;
            }
            thread::yield_now();
        }
        assert!(observed_two_admitted);
        first_release.wait();
        let Ok(first_result) = first.join() else {
            panic!("first mutation thread panicked")
        };
        let Ok(second_result) = second.join() else {
            panic!("second mutation thread panicked")
        };
        assert!(matches!(
            first_result,
            Ok(CommandResult::Mutation {
                outcome: MutationOutcome::Completed,
                ..
            })
        ));
        assert!(matches!(
            second_result,
            Ok(CommandResult::Mutation {
                outcome: MutationOutcome::Completed,
                ..
            })
        ));
        assert_eq!(maximum.load(Ordering::SeqCst), 1);
    }

    struct CooperativePageBackend {
        started: Arc<std::sync::Barrier>,
        release: Arc<std::sync::Barrier>,
    }

    impl commands::LibraryCommandExecutor for CooperativePageBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            let LibraryCommand::ReadResourcePage { request, .. } = command else {
                return Err(commands::ExecutionError::Unexpected);
            };
            self.started.wait();
            self.release.wait();
            if operation.is_cancelled() {
                return Ok(commands::ExecutionResult::Cancelled);
            }
            Ok(commands::ExecutionResult::Page {
                page: ResourcePage::empty(library.clone(), operation.generation(), &request),
            })
        }
    }

    fn spawn_blocked_page_read(
        coordinator: &Arc<LibraryCoordinator<CooperativePageBackend>>,
        generation: Generation,
    ) -> thread::JoinHandle<Result<CommandResult, CoordinatorError<TestError>>> {
        let worker = Arc::clone(coordinator);
        thread::spawn(move || {
            worker.execute(LibraryCommand::ReadResourcePage {
                generation,
                request: ResourcePageRequest::new(0, 10, "", None),
            })
        })
    }

    fn cooperative_page_coordinator() -> (
        Arc<LibraryCoordinator<CooperativePageBackend>>,
        Arc<std::sync::Barrier>,
        Arc<std::sync::Barrier>,
    ) {
        let started = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let coordinator = Arc::new(LibraryCoordinator::new(
            LibraryId::from_u128(1),
            CooperativePageBackend {
                started: Arc::clone(&started),
                release: Arc::clone(&release),
            },
            CoordinatorConfig::default(),
        ));
        (coordinator, started, release)
    }

    #[test]
    fn in_flight_page_result_survives_maintenance_generation_changes() {
        let (coordinator, started, release) = cooperative_page_coordinator();
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let task = spawn_blocked_page_read(&coordinator, generation);

        started.wait();
        let newer_generation = coordinator
            .request_refresh()
            .unwrap_or_else(|error| panic!("request refresh: {error}"));
        assert!(newer_generation > generation);
        release.wait();

        let result = task.join().unwrap_or_else(|_| panic!("page task panicked"));
        assert!(matches!(
            result,
            Ok(CommandResult::Page { page }) if page.generation == generation
        ));
    }

    #[test]
    fn in_flight_page_cancellation_is_acknowledged_before_publication() {
        let (coordinator, started, release) = cooperative_page_coordinator();
        let generation = coordinator
            .current_generation()
            .unwrap_or_else(|error| panic!("current generation: {error}"));
        let task = spawn_blocked_page_read(&coordinator, generation);

        started.wait();
        assert_eq!(coordinator.close(), 1);
        release.wait();

        let result = task.join().unwrap_or_else(|_| panic!("page task panicked"));
        assert!(matches!(result, Ok(CommandResult::Cancelled)));
    }

    /// Holds the first command it runs until the test releases it, then answers page reads and
    /// mutations at once.
    struct HoldFirstBackend {
        hold: Option<Hold>,
    }

    struct Hold {
        started: SyncSender<()>,
        release: std::sync::mpsc::Receiver<()>,
    }

    impl HoldFirstBackend {
        const fn answering() -> Self {
            Self { hold: None }
        }

        /// A backend that holds its first command, the sender that releases it, and the receiver
        /// that hears it start.
        fn holding() -> (Self, SyncSender<()>, std::sync::mpsc::Receiver<()>) {
            let (started, started_receiver) = sync_channel(1);
            let (release_sender, release) = sync_channel(1);
            let backend = Self {
                hold: Some(Hold { started, release }),
            };
            (backend, release_sender, started_receiver)
        }
    }

    impl commands::LibraryCommandExecutor for HoldFirstBackend {
        type Error = TestError;

        fn execute_library_command(
            &mut self,
            library: &LibraryId,
            command: LibraryCommand,
            operation: &OperationContext,
        ) -> Result<commands::ExecutionResult, commands::ExecutionError<Self::Error>> {
            if let Some(hold) = self.hold.take() {
                let _ = hold.started.send(());
                let _ = hold.release.recv();
            }
            match command {
                LibraryCommand::ReadResourcePage { request, .. } => {
                    Ok(commands::ExecutionResult::Page {
                        page: ResourcePage::empty(
                            library.clone(),
                            operation.generation(),
                            &request,
                        ),
                    })
                }
                LibraryCommand::Mutate { .. } => Ok(commands::ExecutionResult::Mutation {
                    read_model: LibraryStatusReadModel::empty(library.clone()),
                    outcome: MutationOutcome::Completed,
                }),
                _ => Err(commands::ExecutionError::Unexpected),
            }
        }
    }

    /// Signals each time an event with `message` is emitted on the thread it is installed on.
    struct SignalOn {
        message: &'static str,
        signal: SyncSender<()>,
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SignalOn {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut message = MessageIs {
                expected: self.message,
                matched: false,
            };
            event.record(&mut message);
            if message.matched {
                let _ = self.signal.try_send(());
            }
        }
    }

    struct MessageIs {
        expected: &'static str,
        matched: bool,
    }

    impl tracing::field::Visit for MessageIs {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            if field.name() == "message" {
                self.matched = format!("{value:?}") == self.expected;
            }
        }
    }

    /// Generous enough that a passing test never reaches it; it only bounds a broken one.
    const TEST_DEADLINE: Duration = Duration::from_secs(10);

    fn direct_config(max_jobs: usize, wait: Duration) -> CoordinatorConfig {
        let max_jobs = std::num::NonZeroUsize::new(max_jobs)
            .unwrap_or_else(|| panic!("a non-zero direct budget"));
        CoordinatorConfig::new(1)
            .unwrap_or_else(|error| panic!("valid coordinator config: {error}"))
            .with_direct_admission(max_jobs, wait)
    }

    fn page_read(generation: Generation) -> LibraryCommand {
        LibraryCommand::ReadResourcePage {
            generation,
            request: ResourcePageRequest::new(0, 10, "", None),
        }
    }

    fn export_mutation(generation: Generation) -> LibraryCommand {
        LibraryCommand::Mutate {
            generation,
            mutation: LibraryMutation::ExportPortablePackage {
                destination: "test".into(),
            },
        }
    }

    /// Starts a direct page read on its own thread and returns once its backend holds it.
    fn hold_direct_read<B>(
        coordinator: &Arc<LibraryCoordinator<B>>,
        started: &std::sync::mpsc::Receiver<()>,
    ) -> thread::JoinHandle<Result<CommandResult, CoordinatorError<B::Error>>>
    where
        B: commands::LibraryCommandExecutor + Send + 'static,
        B::Error: Send,
    {
        let worker = Arc::clone(coordinator);
        let held = thread::spawn(move || {
            worker.execute_direct_as(page_read(Generation::default()), Actor::app())
        });
        started
            .recv_timeout(TEST_DEADLINE)
            .unwrap_or_else(|error| panic!("the held read did not start: {error}"));
        held
    }

    /// Starts a direct page read on its own thread and returns once it waits for a slot.
    fn wait_direct_read(
        coordinator: &Arc<LibraryCoordinator<HoldFirstBackend>>,
    ) -> thread::JoinHandle<Result<CommandResult, CoordinatorError<TestError>>> {
        let (waiting, waiting_receiver) = sync_channel(1);
        let worker = Arc::clone(coordinator);
        let waiter = thread::spawn(move || {
            let subscriber = tracing_subscriber::layer::SubscriberExt::with(
                tracing_subscriber::registry(),
                SignalOn {
                    message: "direct admission waiting for a slot",
                    signal: waiting,
                },
            );
            tracing::subscriber::with_default(subscriber, || {
                worker.execute_direct_as(page_read(Generation::default()), Actor::app())
            })
        });
        waiting_receiver
            .recv_timeout(TEST_DEADLINE)
            .unwrap_or_else(|error| panic!("the second read did not wait: {error}"));
        waiter
    }

    #[test]
    fn a_direct_read_waits_for_a_full_direct_budget_and_runs_when_a_slot_frees() {
        // See `bounded_admission_applies_backpressure`: a second dispatcher keeps the waiting
        // event's callsite enabled for the waiter's thread-local subscriber.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let (backend, release, started) = HoldFirstBackend::holding();
        let coordinator = Arc::new(LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend,
            direct_config(1, TEST_DEADLINE),
        ));
        let held = hold_direct_read(&coordinator, &started);

        // The waiter announces itself under the state lock, and the held read can only finish
        // under that lock too, so the release below reaches a waiter that is already waiting.
        let waiting = wait_direct_read(&coordinator);
        let _ = release.send(());

        let held = held.join().unwrap_or_else(|_| panic!("held read panicked"));
        let waited = waiting
            .join()
            .unwrap_or_else(|_| panic!("waiting read panicked"));
        assert!(matches!(held, Ok(CommandResult::Page { .. })), "{held:?}");
        assert!(
            matches!(waited, Ok(CommandResult::Page { .. })),
            "{waited:?}"
        );
        assert_eq!(
            coordinator.with_read_model(|model| model.active_operation_count),
            Ok(0)
        );
    }

    #[test]
    fn a_direct_read_with_no_wait_is_refused_at_once_by_a_full_direct_budget() {
        let (backend, release, started) = HoldFirstBackend::holding();
        let coordinator = Arc::new(LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend,
            direct_config(1, Duration::ZERO),
        ));
        let held = hold_direct_read(&coordinator, &started);

        let refused = coordinator.execute_direct_as(page_read(Generation::default()), Actor::app());
        let _ = release.send(());

        assert!(
            matches!(
                refused,
                Err(CoordinatorError::Admission(AdmissionError::AtCapacity {
                    limit: 1
                }))
            ),
            "{refused:?}"
        );
        let held = held.join().unwrap_or_else(|_| panic!("held read panicked"));
        assert!(matches!(held, Ok(CommandResult::Page { .. })), "{held:?}");
    }

    #[test]
    fn closing_refuses_a_direct_read_waiting_for_a_slot() {
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let (backend, release, started) = HoldFirstBackend::holding();
        let coordinator = Arc::new(LibraryCoordinator::new(
            LibraryId::from_u128(1),
            backend,
            direct_config(1, TEST_DEADLINE),
        ));
        let held = hold_direct_read(&coordinator, &started);
        let waiting = wait_direct_read(&coordinator);

        coordinator.close();

        let waited = waiting
            .join()
            .unwrap_or_else(|_| panic!("waiting read panicked"));
        let _ = release.send(());
        assert!(
            matches!(
                waited,
                Err(CoordinatorError::Admission(AdmissionError::Closed))
            ),
            "{waited:?}"
        );
        let held = held.join().unwrap_or_else(|_| panic!("held read panicked"));
        assert!(matches!(held, Ok(CommandResult::Page { .. })), "{held:?}");
    }

    #[test]
    fn a_full_direct_budget_never_refuses_a_lane_job() {
        let (interactive, release, started) = HoldFirstBackend::holding();
        let coordinator = Arc::new(LibraryCoordinator::with_runtime_backends(
            LibraryId::from_u128(1),
            HoldFirstBackend::answering(),
            interactive,
            HoldFirstBackend::answering(),
            direct_config(1, Duration::ZERO),
        ));
        let held = hold_direct_read(&coordinator, &started);

        let lane = coordinator.execute(export_mutation(Generation::default()));
        let _ = release.send(());

        assert!(
            matches!(
                lane,
                Ok(CommandResult::Mutation {
                    outcome: MutationOutcome::Completed,
                    ..
                })
            ),
            "{lane:?}"
        );
        let held = held.join().unwrap_or_else(|_| panic!("held read panicked"));
        assert!(matches!(held, Ok(CommandResult::Page { .. })), "{held:?}");
    }

    #[test]
    fn full_lanes_never_refuse_a_direct_read() {
        let (write, release, started) = HoldFirstBackend::holding();
        let coordinator = Arc::new(LibraryCoordinator::with_runtime_backends(
            LibraryId::from_u128(1),
            write,
            HoldFirstBackend::answering(),
            HoldFirstBackend::answering(),
            direct_config(1, Duration::ZERO),
        ));
        let worker = Arc::clone(&coordinator);
        let lane = thread::spawn(move || worker.execute(export_mutation(Generation::default())));
        started
            .recv_timeout(TEST_DEADLINE)
            .unwrap_or_else(|error| panic!("the lane job did not start: {error}"));
        let lane_read = coordinator.execute(page_read(Generation::default()));
        assert!(
            matches!(
                lane_read,
                Err(CoordinatorError::Admission(AdmissionError::AtCapacity {
                    limit: 1
                }))
            ),
            "the lanes are full: {lane_read:?}"
        );

        let direct = coordinator.execute_direct_as(page_read(Generation::default()), Actor::app());
        let _ = release.send(());

        assert!(
            matches!(direct, Ok(CommandResult::Page { .. })),
            "{direct:?}"
        );
        let lane = lane.join().unwrap_or_else(|_| panic!("lane job panicked"));
        assert!(
            matches!(lane, Ok(CommandResult::Mutation { .. })),
            "{lane:?}"
        );
    }
}
