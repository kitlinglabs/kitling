//! Lazy authoritative index access for the local Library adapter.

use super::{
    AuthoringError, LibraryError, LibraryStore, LibraryWriteSession, SqliteLibraryBackendError,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug)]
pub(super) struct LibraryIndex {
    data_root: PathBuf,
    harness_home: Option<PathBuf>,
    store: Arc<Mutex<Option<LibraryStore>>>,
    projection_store: Arc<Mutex<Option<LibraryStore>>>,
    initialized: Arc<Mutex<bool>>,
    initialized_fast: Arc<AtomicBool>,
}

impl LibraryIndex {
    pub(super) fn new(data_root: PathBuf, harness_home: Option<PathBuf>) -> Self {
        Self {
            data_root,
            harness_home,
            store: Arc::new(Mutex::new(None)),
            projection_store: Arc::new(Mutex::new(None)),
            initialized: Arc::new(Mutex::new(false)),
            initialized_fast: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn fork_execution_lane(&self) -> Self {
        Self {
            data_root: self.data_root.clone(),
            harness_home: self.harness_home.clone(),
            store: Arc::new(Mutex::new(None)),
            projection_store: Arc::new(Mutex::new(None)),
            initialized: Arc::clone(&self.initialized),
            initialized_fast: Arc::clone(&self.initialized_fast),
        }
    }

    pub(super) fn with<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        let mut store_guard = self
            .store
            .lock()
            .map_err(|_| SqliteLibraryBackendError::IndexPoisoned)?;
        let store = self.open_lane_store(&mut store_guard)?;
        // Backend clones share this admission boundary. Refreshes may overlap a live mutation,
        // so recovery only runs when it can prove no operation is in flight.
        self.recover_with_store(store)?;
        let result = operation(store).map_err(SqliteLibraryBackendError::Index);
        drop(store_guard);
        result
    }

    /// Promotes interrupted ledger operations once, but only when recovery cannot observe a live
    /// operation.
    ///
    /// Recovery runs under the library write session and only while no process holds an
    /// [`storage::authoring::OperationAdmission`]. When a writer or live operation exists the attempt is
    /// skipped and retried by a later access; backend clones share the completed flag.
    pub(super) fn recover_interrupted_if_idle(&self) -> Result<(), SqliteLibraryBackendError> {
        let mut store_guard = self
            .store
            .lock()
            .map_err(|_| SqliteLibraryBackendError::IndexPoisoned)?;
        let store = self.open_lane_store(&mut store_guard)?;
        let result = self.recover_with_store(store);
        drop(store_guard);
        result
    }

    fn open_lane_store<'store>(
        &self,
        store: &'store mut Option<LibraryStore>,
    ) -> Result<&'store mut LibraryStore, SqliteLibraryBackendError> {
        if store.is_none() {
            // Lanes serialize their first open so a new database is initialized exactly once.
            let initialized = self.lock_initialized();
            let opened = LibraryStore::open_for_lane(&self.data_root)
                .map_err(SqliteLibraryBackendError::Index)?;
            opened
                .record_harness_home(self.harness_home.as_deref())
                .map_err(SqliteLibraryBackendError::Index)?;
            *store = Some(opened);
            drop(initialized);
        }
        store
            .as_mut()
            .ok_or(SqliteLibraryBackendError::IndexPoisoned)
    }

    fn lock_initialized(&self) -> std::sync::MutexGuard<'_, bool> {
        self.initialized
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn recover_with_store(
        &self,
        store: &mut LibraryStore,
    ) -> Result<(), SqliteLibraryBackendError> {
        if self.initialized_fast.load(Ordering::Acquire) {
            return Ok(());
        }
        let mut initialized = self.lock_initialized();
        if *initialized {
            self.initialized_fast.store(true, Ordering::Release);
            return Ok(());
        }
        // Never queue here: this holds the startup boundary every lane shares, and a writer
        // that holds the lock may need that boundary next.
        let session = match LibraryWriteSession::try_acquire(&self.data_root) {
            Ok(session) => session,
            // A live writer, possibly this thread, owns the library; a later access retries.
            Err(AuthoringError::Locked { .. }) => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if session.has_live_operations()? {
            return Ok(());
        }
        store
            .recover_operations()
            .map_err(SqliteLibraryBackendError::Index)?;
        *initialized = true;
        self.initialized_fast.store(true, Ordering::Release);
        drop(initialized);
        drop(session);
        Ok(())
    }

    pub(super) fn with_authoritative<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        let _session = LibraryWriteSession::acquire(&self.data_root)?;
        self.with_authoritative_locked(operation)
    }

    pub(super) fn with_projection<T>(
        &self,
        mut operation: impl FnMut(&LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        let mut store_guard = self
            .projection_store
            .lock()
            .map_err(|_| SqliteLibraryBackendError::IndexPoisoned)?;
        if store_guard.is_none() {
            *store_guard = Some(
                LibraryStore::open_projection(&self.data_root)
                    .map_err(SqliteLibraryBackendError::Index)?,
            );
        }
        let Some(store) = store_guard.as_ref() else {
            return Err(SqliteLibraryBackendError::IndexPoisoned);
        };
        let mut result = store.with_projection_snapshot(|store| {
            store.ensure_library_ready()?;
            operation(store)
        });
        if result.as_ref().is_err_and(projection_read_can_retry) {
            result = store.with_projection_snapshot(|store| {
                store.ensure_library_ready()?;
                operation(store)
            });
        }
        let result = result.map_err(SqliteLibraryBackendError::Index);
        drop(store_guard);
        result
    }

    pub(super) fn with_authoritative_locked<T>(
        &self,
        operation: impl FnOnce(&mut LibraryStore) -> Result<T, LibraryError>,
    ) -> Result<T, SqliteLibraryBackendError> {
        self.with(|store| {
            // Opening validates the physical schema once. Keep mutation admission cheap and
            // fail closed on a missing/partial authority publication without rescanning every
            // resource and revision for each operation.
            store.ensure_library_ready()?;
            operation(store)
        })
    }
}

fn projection_read_can_retry(error: &LibraryError) -> bool {
    match error {
        LibraryError::DigestMismatch { .. } | LibraryError::SizeMismatch { .. } => true,
        LibraryError::Read { source, .. } if source.kind() == std::io::ErrorKind::NotFound => true,
        LibraryError::Sqlite { .. } => error.is_database_busy(),
        LibraryError::Read { .. }
        | LibraryError::Write { .. }
        | LibraryError::Decode { .. }
        | LibraryError::Invalid(_)
        | LibraryError::NewerVersion { .. }
        | LibraryError::Conflict(_)
        | LibraryError::NotFound(_)
        | LibraryError::Validation(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn execution_lanes_initialize_once_and_keep_independent_connections()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let first = LibraryIndex::new(root.path().to_path_buf(), None);
        let second = first.fork_execution_lane();
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let read = scope.spawn(|| {
                barrier.wait();
                second.with(|store| store.is_uninitialized())
            });
            barrier.wait();
            assert!(first.with(|store| store.is_uninitialized())?);
            assert!(read.join().map_err(|_| "index worker panicked")??);
            Ok::<_, Box<dyn std::error::Error>>(())
        })?;
        let _held_connection = first.store.lock().map_err(|_| "store lock poisoned")?;
        assert!(second.with(|store| store.is_uninitialized())?);
        Ok(())
    }

    #[test]
    fn a_panic_holding_the_shared_startup_boundary_does_not_disable_other_lanes()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let first = LibraryIndex::new(root.path().to_path_buf(), None);
        let second = first.fork_execution_lane();
        let panicked = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let _initialized = first
                        .initialized
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    panic!("panic during recovery");
                })
                .join()
        });
        assert_eq!(
            panicked
                .err()
                .and_then(|payload| payload.downcast_ref::<&str>().copied()),
            Some("panic during recovery")
        );
        assert!(second.initialized.is_poisoned());

        assert!(second.with(|store| store.is_uninitialized())?);
        Ok(())
    }

    #[test]
    fn projection_read_does_not_acquire_the_library_write_session()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        drop(LibraryStore::open(root.path())?);
        let _session = LibraryWriteSession::acquire(root.path())?;
        let index = LibraryIndex::new(root.path().to_path_buf(), None);

        let store_guard = index.store.lock().map_err(|_| "store lock poisoned")?;
        assert!(index.with_projection(LibraryStore::is_uninitialized)?);
        drop(store_guard);
        let locked = index.with_authoritative(|store| store.is_uninitialized());
        assert!(
            matches!(
                locked,
                Err(crate::SqliteLibraryBackendError::Authoring(
                    storage::authoring::AuthoringError::Locked { .. }
                ))
            ),
            "{locked:?}"
        );
        Ok(())
    }

    /// A maintenance lane's authoritative read during another lane's write (startup adoption
    /// overlapping Harness reconciliation) waits for the write instead of failing as locked.
    #[test]
    fn an_authoritative_read_on_another_lane_waits_for_a_live_write()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        drop(LibraryStore::open(root.path())?);
        let writing = LibraryIndex::new(root.path().to_path_buf(), None);
        let reading = writing.fork_execution_lane();
        reading.with(|store| store.is_uninitialized())?;
        let session = LibraryWriteSession::acquire(root.path())?;
        // A second dispatcher keeps the waiting event's callsite enabled for the reader's
        // thread-local subscriber (see the scheduler's span tests).
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let (reader_waiting, reader_waits) = std::sync::mpsc::sync_channel(1);
        let read = std::thread::scope(|scope| {
            let read = scope.spawn(|| {
                let subscriber = tracing_subscriber::layer::SubscriberExt::with(
                    tracing_subscriber::registry(),
                    SignalOnWait(reader_waiting),
                );
                tracing::subscriber::with_default(subscriber, || {
                    reading.with_authoritative(|store| store.is_uninitialized())
                })
            });
            // Storage logs that a writer waits for this process's holder just before it blocks.
            let waited = reader_waits.recv_timeout(std::time::Duration::from_secs(10));
            drop(session);
            (waited, read.join())
        });
        let (waited, read) = (read.0, read.1.map_err(|_| "read lane panicked")?);
        assert_eq!(waited, Ok(()), "the read did not wait for the write");
        assert!(read.is_ok(), "{:?}", read.err());
        drop(writing);
        Ok(())
    }

    /// Signals when storage logs that a writer waits for another thread's lock.
    struct SignalOnWait(std::sync::mpsc::SyncSender<()>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for SignalOnWait {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct IsWait(bool);
            impl tracing::field::Visit for IsWait {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0 |= field.name() == "message"
                        && format!("{value:?}")
                            == "library writer lock held by another thread; waiting";
                }
            }
            let mut is_wait = IsWait(false);
            event.record(&mut is_wait);
            if is_wait.0 {
                let _ = self.0.try_send(());
            }
        }
    }

    #[test]
    fn projection_read_does_not_initialize_a_missing_database()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let index = LibraryIndex::new(root.path().to_path_buf(), None);

        let missing = index.with_projection(LibraryStore::is_uninitialized);
        assert!(
            matches!(
                &missing,
                Err(crate::SqliteLibraryBackendError::Index(storage::LibraryError::Read { source, .. }))
                    if source.kind() == std::io::ErrorKind::NotFound
            ),
            "{missing:?}"
        );
        assert!(!root.path().join("workspace.db").exists());
        Ok(())
    }

    #[test]
    fn deterministic_projection_errors_are_not_retried() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        drop(LibraryStore::open(root.path())?);
        let index = LibraryIndex::new(root.path().to_path_buf(), None);
        let mut attempts = 0;

        let result = index.with_projection::<()>(|_| {
            attempts += 1;
            Err(LibraryError::Invalid("deterministic".into()))
        });

        assert!(matches!(
            result,
            Err(SqliteLibraryBackendError::Index(LibraryError::Invalid(message)))
                if message == "deterministic"
        ));
        assert_eq!(attempts, 1);
        Ok(())
    }
}
