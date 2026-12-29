//! The library write lock, operation admission, and the write session that holds them.

use super::bundle_transaction::{
    AuthorityChange, CanonicalBundleRemoval, commit_authority, commit_resource_metadata,
    manifest_for,
};
use super::fs_support::{io_error, reject_symlink};
use super::installation::{record_installation_locked, record_installation_removal_locked};
use super::journal::recover_locked;
use super::portable_package::empty_library_snapshot;
use super::upstream::prune_capsules;
use super::validation::{validate_generated, validate_resource_id};
use super::{
    AdoptedResourceFile, AuthoringError, BundleContent, InstallationPrecondition, LOCK_FILE,
    LibraryLock, LibraryWriteSession, OPERATION_ADMISSION_FILE, OperationAdmission,
    SystemDependencies, project_paths_equivalent,
};
use crate::{
    LibraryError,
    library_store::{LibraryStore, retention::StorageMaintenance},
};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    identifiers::{BundleDigest, ResourceId, RevisionId},
    installation::InstallationReceipt,
    library::LibrarySnapshot,
    resource::{Resource, ResourceKind, SourceStatus},
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::fs::{File, OpenOptions, TryLockError};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InProcessHolder {
    Wait,
    /// Fail at once, for best-effort work that must never block on a writer.
    Fail,
}

impl LibraryLock {
    #[cfg(test)]
    pub(super) fn acquire(data_root: &Path) -> Result<Self, AuthoringError> {
        Self::acquire_with(data_root, InProcessHolder::Wait)
    }

    fn acquire_with(
        data_root: &Path,
        in_process_holder: InProcessHolder,
    ) -> Result<Self, AuthoringError> {
        fs::create_dir_all(data_root)
            .map_err(|source| io_error("create library directory", data_root, source))?;
        let path = data_root.join(LOCK_FILE);
        let span = tracing::debug_span!(
            "library.writer_lock",
            lock_id = %Uuid::new_v4(),
            path = %path.display(),
            process_id = std::process::id(),
        );
        let _entered = span.enter();
        reject_symlink(&path)?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| io_error("open library lock", &path, source))?;
        reject_symlink(&path)?;
        let metadata = file
            .metadata()
            .map_err(|source| io_error("inspect library lock", &path, source))?;
        let identity = (metadata.dev(), metadata.ino());
        let this_thread = thread::current().id();
        let unavailable = |in_process: bool| {
            if in_process && in_process_holder == InProcessHolder::Fail {
                tracing::debug!(
                    path = %path.display(),
                    process_id = std::process::id(),
                    in_process,
                    "library writer lock busy; skipping non-blocking acquire"
                );
            } else {
                tracing::warn!(
                    path = %path.display(),
                    process_id = std::process::id(),
                    in_process,
                    "library writer lock unavailable"
                );
            }
            AuthoringError::Locked { path: path.clone() }
        };
        // Writers of this process queue: execution lanes run concurrently, so a read lane that
        // needs the authoritative store can overlap a serialized write, and it waits for that
        // write rather than failing. Only the thread that already holds the lock fails at once,
        // since waiting for itself could never end.
        //
        // A child spawned by any thread of this process holds a copy of every descriptor until it
        // execs, and on macOS that copy keeps a lock this process already released. Any holder
        // that is not a writer of this process is waited out for a bounded time, which also
        // covers another process finishing a short write.
        let in_process_deadline = Instant::now() + IN_PROCESS_HOLDER_WAIT;
        let mut foreign_deadline = Instant::now() + foreign_holder_wait();
        let (held_locks, released) = held_library_locks();
        let mut held = lock_held(held_locks);
        loop {
            if let Some(holder) = held.get(&identity) {
                let now = Instant::now();
                if *holder == this_thread
                    || in_process_holder == InProcessHolder::Fail
                    || now >= in_process_deadline
                {
                    drop(held);
                    return Err(unavailable(true));
                }
                tracing::debug!("library writer lock held by another thread; waiting");
                waiting(LockWait::InProcessHolder);
                held = released
                    .wait_timeout(held, in_process_deadline - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                // Another writer of this process just released it: any foreign holder now is a
                // fresh one and gets its own bounded wait.
                foreign_deadline = Instant::now() + foreign_holder_wait();
                continue;
            }
            match file.try_lock() {
                Ok(()) => {
                    held.insert(identity, this_thread);
                    drop(held);
                    tracing::debug!("library writer lock acquired");
                    return Ok(Self {
                        file: Some(file),
                        identity,
                        span: span.clone(),
                        acquired_at: Instant::now(),
                    });
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(source)) => {
                    return Err(io_error("lock library", &path, source));
                }
            }
            drop(held);
            if Instant::now() >= foreign_deadline {
                return Err(unavailable(false));
            }
            waiting(LockWait::ForeignHolder);
            thread::sleep(FOREIGN_HOLDER_POLL);
            held = lock_held(held_locks);
        }
    }
}

const FOREIGN_HOLDER_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LockWait {
    InProcessHolder,
    /// Another process, or a spawned child's copy of the descriptor.
    ForeignHolder,
}

#[cfg(test)]
pub(super) type OnWait = Box<dyn FnMut(LockWait)>;

#[cfg(test)]
thread_local! {
    /// How long writers on this thread wait out a foreign holder, instead of
    /// [`FOREIGN_HOLDER_WAIT`].
    pub(super) static FOREIGN_WAIT: std::cell::Cell<Option<Duration>> =
        const { std::cell::Cell::new(None) };
    pub(super) static ON_WAIT: std::cell::RefCell<Option<OnWait>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn foreign_holder_wait() -> Duration {
    FOREIGN_WAIT.get().unwrap_or(FOREIGN_HOLDER_WAIT)
}

#[cfg(not(test))]
const fn foreign_holder_wait() -> Duration {
    FOREIGN_HOLDER_WAIT
}

#[cfg(test)]
fn waiting(wait: LockWait) {
    ON_WAIT.with_borrow_mut(|on_wait| {
        if let Some(on_wait) = on_wait {
            on_wait(wait);
        }
    });
}

#[cfg(not(test))]
const fn waiting(_wait: LockWait) {}

const FOREIGN_HOLDER_POLL: Duration = Duration::from_millis(5);

const IN_PROCESS_HOLDER_WAIT: Duration = Duration::from_secs(10);

type HeldLocks = HashMap<(u64, u64), ThreadId>;

fn held_library_locks() -> (&'static Mutex<HeldLocks>, &'static Condvar) {
    static HELD: OnceLock<(Mutex<HeldLocks>, Condvar)> = OnceLock::new();
    let (held, released) = HELD.get_or_init(Default::default);
    (held, released)
}

fn lock_held(held: &Mutex<HeldLocks>) -> MutexGuard<'_, HeldLocks> {
    held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for LibraryLock {
    fn drop(&mut self) {
        let _entered = self.span.enter();
        tracing::debug!(
            held_us = self.acquired_at.elapsed().as_micros(),
            "library writer lock releasing"
        );
        // Release the OS file lock before notifying waiting threads in this process so
        // woken waiters don't race against the open descriptor and hit WouldBlock.
        drop(self.file.take());
        let (held, released) = held_library_locks();
        lock_held(held).remove(&self.identity);
        released.notify_all();
    }
}

impl OperationAdmission {
    /// Admits one durable operation, waiting while a recovery inspection is checking liveness.
    pub fn acquire(data_root: &Path) -> Result<Self, AuthoringError> {
        let (file, path) = open_operation_admission(data_root)?;
        file.lock_shared()
            .map_err(|source| io_error("admit library operation", &path, source))?;
        Ok(Self { _file: file })
    }
}

fn open_operation_admission(data_root: &Path) -> Result<(File, PathBuf), AuthoringError> {
    fs::create_dir_all(data_root)
        .map_err(|source| io_error("create library directory", data_root, source))?;
    let path = data_root.join(OPERATION_ADMISSION_FILE);
    reject_symlink(&path)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|source| io_error("open library operation admission", &path, source))?;
    reject_symlink(&path)?;
    Ok((file, path))
}

impl LibraryWriteSession {
    pub fn acquire(data_root: &Path) -> Result<Self, AuthoringError> {
        Self::acquire_with(data_root, InProcessHolder::Wait)
    }

    pub fn try_acquire(data_root: &Path) -> Result<Self, AuthoringError> {
        Self::acquire_with(data_root, InProcessHolder::Fail)
    }

    fn acquire_with(
        data_root: &Path,
        in_process_holder: InProcessHolder,
    ) -> Result<Self, AuthoringError> {
        let lock = LibraryLock::acquire_with(data_root, in_process_holder)?;
        let mut session = Self {
            data_root: data_root.to_path_buf(),
            store: None,
            _lock: lock,
        };
        recover_locked(&mut session)?;
        Ok(session)
    }

    pub(super) fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub(super) fn store(&mut self) -> Result<&mut LibraryStore, AuthoringError> {
        self.root_and_store().map(|(_, store)| store)
    }

    pub(super) fn root_and_store(&mut self) -> Result<(&Path, &mut LibraryStore), AuthoringError> {
        let store = match self.store.take() {
            Some(store) => store,
            None => LibraryStore::open_for_write_session(&self.data_root)?,
        };
        Ok((&self.data_root, self.store.insert(store)))
    }

    /// Never creates the database.
    pub(super) fn existing_store(&mut self) -> Result<Option<&mut LibraryStore>, AuthoringError> {
        if self.store.is_none() {
            let database_path = LibraryStore::database_path(&self.data_root);
            if !database_path
                .try_exists()
                .map_err(|source| io_error("inspect library database", &database_path, source))?
            {
                return Ok(None);
            }
        }
        self.store().map(Some)
    }

    /// Operations record their ledger `begin` under this session, so while the session is held a
    /// `false` result proves no operation is between `begin` and its terminal state.
    pub fn has_live_operations(&self) -> Result<bool, AuthoringError> {
        let (file, path) = open_operation_admission(&self.data_root)?;
        match file.try_lock() {
            Ok(()) => Ok(false),
            Err(std::fs::TryLockError::WouldBlock) => Ok(true),
            Err(std::fs::TryLockError::Error(source)) => {
                Err(io_error("probe library operation admission", &path, source))
            }
        }
    }

    /// At most once per
    /// [`MAINTENANCE_INTERVAL_MS`](crate::library_store::retention::MAINTENANCE_INTERVAL_MS).
    /// Waits for a later call while any operation is live, since recovery reads its ledger rows.
    pub fn maintain_storage(&mut self, now_ms: i64) -> Result<StorageMaintenance, AuthoringError> {
        if self.has_live_operations()? {
            return Ok(StorageMaintenance::OperationsLive);
        }
        let maintenance = self.store()?.maintain(now_ms)?;
        if matches!(maintenance, StorageMaintenance::Ran(_)) {
            super::journal::sweep_abandoned_stages(self)?;
        }
        Ok(maintenance)
    }

    pub(crate) fn record_installation(
        &mut self,
        installation: InstallationReceipt,
        precondition: &InstallationPrecondition,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        record_installation_locked(self, installation, precondition)
    }

    /// The caller must have rendered and verified `files` against the canonical Resource. Each
    /// source's baseline moves to the delivered bytes, so the next observation sees Kitling's own
    /// write.
    pub fn record_source_delivery(
        &mut self,
        resource_id: &str,
        expected_bundle_digest: &str,
        source_ids: &[String],
        files: &[AdoptedResourceFile],
    ) -> Result<(), AuthoringError> {
        validate_resource_id(resource_id)?;
        if source_ids.is_empty() {
            return Err(ValidationError::new(
                "Source delivery must name at least one tracked source",
                "sourceIds",
            )
            .into());
        }
        let mut requested_ids = HashSet::with_capacity(source_ids.len());
        for source_id in source_ids {
            validate_generated(source_id, "sourceIds")?;
            if !requested_ids.insert(source_id.as_str()) {
                return Err(ValidationError::new(
                    "Source delivery contains duplicate source ids",
                    "sourceIds",
                )
                .into());
            }
        }

        let mut snapshot = load_for_write(self, false)?;
        let resource_index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id)
            .ok_or_else(|| {
                NotFoundError::new("Resource was not found", "Resource", resource_id.to_owned())
            })?;
        let current = snapshot.resources[resource_index].clone();
        if current.bundle_digest != expected_bundle_digest {
            return Err(ConflictError::new(
                "The resource changed before its native delivery was recorded",
                current.bundle_digest.clone(),
            )
            .into());
        }

        let bundle = files
            .iter()
            .map(|file| BundleContent {
                relative_path: file.relative_path.clone(),
                content: file.content.clone(),
                executable: file.executable,
                media_type: file.media_type.clone(),
            })
            .collect::<Vec<_>>();
        let manifest = manifest_for(&bundle)?;

        let mut next_resource = current;
        let mut next_sources = next_resource.sources.clone();
        let mut changed = false;
        for source_id in source_ids {
            let Some(source) = next_sources
                .iter_mut()
                .find(|source| source.id == source_id.as_str())
            else {
                return Err(NotFoundError::new(
                    "Native source was not found on the resource",
                    "NativeSource",
                    source_id.to_owned(),
                )
                .into());
            };
            let baseline = BundleDigest::of_manifest(&manifest).to_string();
            if source.adopted_digest != baseline
                || source.observed_digest.as_deref() != Some(baseline.as_str())
                || source.status != SourceStatus::InSync
                || source.delivered_bundle_digest.as_deref() != Some(expected_bundle_digest)
            {
                source.observed_digest = Some(baseline.clone());
                source.adopted_digest = baseline;
                source.delivered_bundle_digest = Some(expected_bundle_digest.to_owned());
                source.status = SourceStatus::InSync;
                changed = true;
            }
        }
        next_resource.replace_sources(next_sources)?;
        snapshot.resources[resource_index] = next_resource;

        let selected_real_paths = snapshot.resources[resource_index]
            .sources
            .iter()
            .filter(|source| requested_ids.contains(source.id.as_str()))
            .map(|source| source.real_path.clone())
            .collect::<Vec<_>>();
        let receipt_count = snapshot.installation_receipts.len();
        snapshot.installation_receipts.retain(|installation| {
            installation.resource_id != resource_id
                || !selected_real_paths.iter().any(|real_path| {
                    project_paths_equivalent(
                        Path::new(&installation.artifact_root),
                        Path::new(real_path),
                    )
                })
        });
        changed |= snapshot.installation_receipts.len() != receipt_count;

        if changed {
            let changed = [snapshot.resources[resource_index].id.clone()];
            commit_resource_metadata(self, &snapshot, &changed)?;
        }
        Ok(())
    }

    /// Take over: the user's copy becomes Kitling's to update, with `copy_digest` as its
    /// baseline. The caller keeps those bytes in the Library first, so writing over the copy
    /// loses nothing.
    pub fn record_source_take_over(
        &mut self,
        resource_id: &str,
        expected_bundle_digest: &str,
        source_ids: &[String],
        copy_digest: &str,
    ) -> Result<(), AuthoringError> {
        validate_resource_id(resource_id)?;
        let mut snapshot = load_for_write(self, false)?;
        let index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id)
            .ok_or_else(|| {
                NotFoundError::new("Resource was not found", "Resource", resource_id.to_owned())
            })?;
        if snapshot.resources[index].bundle_digest != expected_bundle_digest {
            return Err(ConflictError::new(
                "The resource changed before its copy was taken over",
                resource_id.to_owned(),
            )
            .into());
        }
        let mut resource = snapshot.resources[index].clone();
        let mut sources = resource.sources.clone();
        for source_id in source_ids {
            let source = sources
                .iter_mut()
                .find(|source| source.id == *source_id)
                .ok_or_else(|| {
                    NotFoundError::new(
                        "Native source was not found on the resource",
                        "NativeSource",
                        source_id.clone(),
                    )
                })?;
            copy_digest.clone_into(&mut source.adopted_digest);
            source.observed_digest = Some(copy_digest.to_owned());
            source.delivered_bundle_digest = None;
            source.status = SourceStatus::InSync;
        }
        if sources == resource.sources {
            return Ok(());
        }
        resource.replace_sources(sources)?;
        let changed = [resource.id.clone()];
        snapshot.resources[index] = resource;
        commit_resource_metadata(self, &snapshot, &changed)
    }

    pub(crate) fn record_installation_removal(
        &mut self,
        expected: &InstallationReceipt,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        record_installation_removal_locked(self, expected)
    }

    /// Marks matching native sources as `Missing` and drops matching installation receipts while
    /// keeping each Resource in the Library.
    pub fn record_copies_trashed(
        &mut self,
        trashed_paths: &[(&str, &[String])],
    ) -> Result<LibrarySnapshot, AuthoringError> {
        let mut snapshot = load_for_write(self, false)?;
        let mut receipts_changed = false;
        let mut changed = Vec::new();
        for &(resource_id, paths) in trashed_paths {
            if let Some(index) = snapshot
                .resources
                .iter()
                .position(|resource| resource.id == resource_id)
            {
                let mut resource = snapshot.resources[index].clone();
                let mut sources = resource.sources.clone();
                for source in &mut sources {
                    if paths.iter().any(|path| path == &source.real_path)
                        && source.status != SourceStatus::Missing
                    {
                        source.status = SourceStatus::Missing;
                    }
                }
                if sources != resource.sources {
                    resource.replace_sources(sources)?;
                    changed.push(resource.id.clone());
                    snapshot.resources[index] = resource;
                }
            }
            let before = snapshot.installation_receipts.len();
            snapshot.installation_receipts.retain(|receipt| {
                !(receipt.resource_id == resource_id
                    && paths.iter().any(|path| path == &receipt.artifact_root))
            });
            receipts_changed |= snapshot.installation_receipts.len() != before;
        }
        if receipts_changed || !changed.is_empty() {
            commit_resource_metadata(self, &snapshot, &changed)?;
        }
        Ok(snapshot)
    }

    /// Callers must remove their reviewed harness artifacts first; none are guessed here.
    pub fn remove_canonical_resource(
        &mut self,
        resource_id: &str,
        expected_bundle_digest: &str,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        self.remove_canonical_resources(&[(resource_id, expected_bundle_digest)])
    }

    pub fn remove_canonical_resources(
        &mut self,
        removals: &[(&str, &str)],
    ) -> Result<LibrarySnapshot, AuthoringError> {
        let mut snapshot = load_for_write(self, false)?;
        for &(resource_id, expected_bundle_digest) in removals {
            validate_resource_id(resource_id)?;
            let index = snapshot
                .resources
                .iter()
                .position(|resource| resource.id == resource_id)
                .ok_or_else(|| {
                    NotFoundError::new("Resource was not found", "Resource", resource_id.to_owned())
                })?;
            let current = &snapshot.resources[index];
            if current.bundle_digest != expected_bundle_digest {
                return Err(ConflictError::new(
                    "The resource changed since deletion was prepared",
                    current.bundle_digest.clone(),
                )
                .into());
            }
            snapshot.resources.remove(index);
            for project in &mut snapshot.projects {
                project.remove_resource(resource_id);
            }
            snapshot
                .installation_receipts
                .retain(|installation| installation.resource_id != resource_id);
        }
        let bundles = removals
            .iter()
            .map(
                |&(resource_id, expected_bundle_digest)| CanonicalBundleRemoval {
                    resource_id,
                    expected_bundle_digest,
                },
            )
            .collect::<Vec<_>>();
        commit_authority(
            self,
            &snapshot,
            &SystemDependencies,
            AuthorityChange::Remove(&bundles),
        )?;
        prune_capsules(self);
        Ok(snapshot)
    }
}

impl LibraryWriteSession {
    /// Removes each Resource that came only from the Project's repository and has no copy
    /// elsewhere, since the repository keeps its own files. One that belonged to this Project
    /// alone (a source installed into it) is turned off instead: without the Project it would
    /// go to every harness. `target_ids`' files were removed before. Returns the removed
    /// Resources' ids.
    pub fn remove_project(
        &mut self,
        project_id: &str,
        target_ids: &[String],
    ) -> Result<Vec<String>, AuthoringError> {
        let mut snapshot = load_for_write(self, false)?;
        let index = snapshot
            .projects
            .iter()
            .position(|project| project.id == project_id)
            .ok_or_else(|| {
                NotFoundError::new("Project was not found", "Project", project_id.to_owned())
            })?;
        let project = snapshot.projects.remove(index);
        snapshot
            .installation_receipts
            .retain(|receipt| !target_ids.contains(&receipt.target_id.to_string()));
        let from_project = |source: &domain::resource::NativeSourceRef| {
            source.project_id.as_deref() == Some(project_id)
        };
        let mut removed = Vec::new();
        let mut unlinked = Vec::new();
        let mut homeless = Vec::new();
        let mut kept = Vec::with_capacity(snapshot.resources.len());
        for resource in std::mem::take(&mut snapshot.resources) {
            let copied_elsewhere = snapshot
                .installation_receipts
                .iter()
                .any(|receipt| receipt.resource_id == resource.id);
            if !resource.sources.is_empty()
                && resource.sources.iter().all(from_project)
                && !copied_elsewhere
            {
                removed.push(resource);
                continue;
            }
            if project.includes_resource(&resource.id)
                && !copied_elsewhere
                && resource.kind != ResourceKind::Instruction
                && !snapshot
                    .projects
                    .iter()
                    .any(|other| other.includes_resource(&resource.id))
            {
                homeless.push(resource.id.clone());
            }
            if resource.sources.iter().any(from_project) {
                unlinked.push(resource.id.clone());
                let mut fields = resource.into_fields();
                fields.sources.retain(|source| !from_project(source));
                kept.push(Resource::try_from_fields(fields).map_err(AuthoringError::Validation)?);
            } else {
                kept.push(resource);
            }
        }
        snapshot.resources = kept;
        snapshot.installation_receipts.retain(|receipt| {
            !removed
                .iter()
                .any(|resource| resource.id == receipt.resource_id)
        });
        let removals = removed
            .iter()
            .map(|resource| CanonicalBundleRemoval {
                resource_id: &resource.id,
                expected_bundle_digest: &resource.bundle_digest,
            })
            .collect::<Vec<_>>();
        // Turned off first: stopped in between, none of them is delivered.
        self.store()?.turn_off(&homeless)?;
        // With no canonical bundle to remove, the publication has no files to journal.
        if removals.is_empty() {
            commit_resource_metadata(self, &snapshot, &unlinked)?;
        } else {
            // Kept Resources lose the removed Project's sources.
            commit_authority(
                self,
                &snapshot,
                &SystemDependencies,
                AuthorityChange::RemoveAndUpdate(&removals),
            )?;
        }
        prune_capsules(self);
        Ok(removed
            .into_iter()
            .map(|resource| resource.id.to_string())
            .collect())
    }
}

pub(super) fn current_resource_head(
    session: &mut LibraryWriteSession,
    resource_id: &str,
) -> Result<Option<RevisionId>, AuthoringError> {
    let resource_id =
        ResourceId::try_new(resource_id.to_owned()).map_err(AuthoringError::Validation)?;
    Ok(session
        .store()?
        .resource_head(&resource_id)?
        .map(|head| head.revision_id))
}

pub(super) fn load_for_write(
    session: &mut LibraryWriteSession,
    allow_missing: bool,
) -> Result<LibrarySnapshot, AuthoringError> {
    load_snapshot_for_write(session, allow_missing, false)
}

pub(super) fn load_verified_for_write(
    session: &mut LibraryWriteSession,
    allow_missing: bool,
) -> Result<LibrarySnapshot, AuthoringError> {
    load_snapshot_for_write(session, allow_missing, true)
}

fn load_snapshot_for_write(
    session: &mut LibraryWriteSession,
    allow_missing: bool,
    hydrate: bool,
) -> Result<LibrarySnapshot, AuthoringError> {
    let store = session.store()?;
    let snapshot = if store.is_uninitialized()? {
        if !allow_missing {
            return Err(AuthoringError::Library(LibraryError::Invalid(
                "library authority is uninitialized".into(),
            )));
        }
        empty_library_snapshot()
    } else {
        // The library was validated in full when it was opened. Both snapshot reads check
        // readiness, and publication verifies the authority digest before merging into it.
        if hydrate {
            store.authoritative_snapshot()?
        } else {
            store.authoritative_metadata_snapshot()?
        }
    };
    Ok(snapshot)
}

pub(super) fn hydrate_for_write(
    data_root: &Path,
    resource: &mut Resource,
) -> Result<(), AuthoringError> {
    let (_, content) = crate::load_resource_files_with_entrypoint(data_root, resource)?;
    resource.hydrate_entrypoint_content(content)?;
    Ok(())
}
