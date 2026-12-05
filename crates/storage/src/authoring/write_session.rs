//! The library write lock, operation admission, and the write session that holds them.

use super::bundle_transaction::{
    CanonicalBundleRemoval, commit_authority_with_removals, commit_metadata, manifest_for,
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
    library_store::{LibraryStore, RevisionOrigins, retention::StorageMaintenance},
};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    identifiers::{BundleDigest, ResourceId, RevisionId},
    installation::InstallationReceipt,
    library::LibrarySnapshot,
    resource::{Resource, SourceStatus},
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

/// What a writer does when another writer of this process holds the lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InProcessHolder {
    /// Queue behind a writer on another thread until it releases the lock.
    Wait,
    /// Fail at once, for best-effort work that must never block on a writer.
    Fail,
}

impl LibraryLock {
    /// Acquires the lock, queueing behind a writer on another thread of this process.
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
            tracing::warn!(
                path = %path.display(),
                process_id = std::process::id(),
                in_process,
                "library writer lock unavailable"
            );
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
        let mut foreign_deadline = Instant::now() + FOREIGN_HOLDER_WAIT;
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
                held = released
                    .wait_timeout(held, in_process_deadline - now)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                // Another writer of this process just released it: any foreign holder now is a
                // fresh one and gets its own bounded wait.
                foreign_deadline = Instant::now() + FOREIGN_HOLDER_WAIT;
                continue;
            }
            match file.try_lock() {
                Ok(()) => {
                    held.insert(identity, this_thread);
                    drop(held);
                    tracing::debug!("library writer lock acquired");
                    return Ok(Self {
                        _file: file,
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
            thread::sleep(FOREIGN_HOLDER_POLL);
            held = lock_held(held_locks);
        }
    }
}

/// How long a writer waits for a holder that is not a writer of this process.
const FOREIGN_HOLDER_WAIT: Duration = Duration::from_secs(2);

const FOREIGN_HOLDER_POLL: Duration = Duration::from_millis(5);

/// How long a writer queues behind a writer on another thread of this process. Writes are
/// short, so reaching this bound means a writer is stuck; failing then beats hanging a lane.
const IN_PROCESS_HOLDER_WAIT: Duration = Duration::from_secs(10);

type HeldLocks = HashMap<(u64, u64), ThreadId>;

/// Lock files this process currently holds, by `(device, inode)`, with the thread holding each,
/// and the condition signalled whenever one is released.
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
        let (held, released) = held_library_locks();
        lock_held(held).remove(&self.identity);
        released.notify_all();
    }
}

impl OperationAdmission {
    /// Admits one durable operation, waiting while a recovery inspection is checking liveness.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the admission file cannot be opened or locked.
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
    /// Acquires the advisory lock and completes unambiguous canonical recovery.
    ///
    /// # Errors
    ///
    /// Returns a typed lock or recovery error without changing state when recovery is ambiguous.
    pub fn acquire(data_root: &Path) -> Result<Self, AuthoringError> {
        Self::acquire_with(data_root, InProcessHolder::Wait)
    }

    /// Like [`Self::acquire`], but fails at once while any writer of this process holds the
    /// lock, for best-effort work that a later access retries.
    ///
    /// # Errors
    ///
    /// Returns a typed lock or recovery error without changing state when recovery is ambiguous.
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

    /// The session's authoritative store, opened on first use and kept until the session ends.
    ///
    /// Every step of one write shares this connection, so it pays for connection setup,
    /// identity reads, and a cold statement cache once.
    pub(super) fn store(&mut self) -> Result<&mut LibraryStore, AuthoringError> {
        self.root_and_store().map(|(_, store)| store)
    }

    /// The library root together with [`Self::store`], for steps that touch both files and
    /// the database.
    pub(super) fn root_and_store(&mut self) -> Result<(&Path, &mut LibraryStore), AuthoringError> {
        let store = match self.store.take() {
            Some(store) => store,
            None => LibraryStore::open(&self.data_root)?,
        };
        Ok((&self.data_root, self.store.insert(store)))
    }

    /// The session's authoritative store, unless the library database does not exist yet.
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

    /// Reports whether any process currently holds an [`OperationAdmission`].
    ///
    /// Operations record their ledger `begin` under this session, so while the session is held a
    /// `false` result proves no operation is between `begin` and its terminal state.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the admission file cannot be opened or probed.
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

    /// Prunes Library history past its retention, removes revision files left without a
    /// Resource, and reclaims free space, at most once per
    /// [`MAINTENANCE_INTERVAL_MS`](crate::library_store::retention::MAINTENANCE_INTERVAL_MS). Waits for a later call while any operation is
    /// live, since recovery reads the ledger such an operation writes.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when operation admission cannot be probed, or a storage error when
    /// a maintenance step fails.
    pub fn maintain_storage(&mut self, now_ms: i64) -> Result<StorageMaintenance, AuthoringError> {
        if self.has_live_operations()? {
            return Ok(StorageMaintenance::OperationsLive);
        }
        Ok(self.store()?.maintain(now_ms)?)
    }

    /// Records an installation while retaining the session lock.
    ///
    /// # Errors
    ///
    /// Returns validation, conflict, persistence, or recovery errors.
    pub(crate) fn record_installation(
        &mut self,
        installation: InstallationReceipt,
        precondition: &InstallationPrecondition,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        record_installation_locked(self, installation, precondition)
    }

    /// Records rendered bytes delivered to one exact group of tracked native sources.
    ///
    /// The caller must have rendered and verified `files` against the canonical Resource before
    /// calling this method. Each source's baseline digest, and the digest Kitling last read
    /// there, move to the delivered bytes, so the next observation sees Kitling's own write.
    ///
    /// # Errors
    ///
    /// Returns validation, not-found, conflict, persistence, or recovery errors when the
    /// Resource or source group no longer matches the reviewed operation.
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
            commit_metadata(self, &snapshot, &RevisionOrigins::default())?;
        }
        Ok(())
    }

    /// Take over: the user's copy tracked as `source_ids` becomes Kitling's to update. Its
    /// current bytes, `copy_digest`, become the baseline delivery checks before writing over
    /// it and the bytes Kitling last read there, and it holds no delivered Library version.
    /// The caller keeps those bytes in the Library first, so writing over the copy loses
    /// nothing; when they are the head, a later edit to the copy is an edit to that version.
    ///
    /// # Errors
    ///
    /// Returns not-found, conflict, persistence, or recovery errors when the Resource or one of
    /// its sources no longer matches.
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
        snapshot.resources[index] = resource;
        commit_metadata(self, &snapshot, &RevisionOrigins::default())?;
        Ok(())
    }

    /// Removes an installation receipt while retaining the session lock.
    ///
    /// # Errors
    ///
    /// Returns validation, conflict, persistence, or recovery errors.
    pub(crate) fn record_installation_removal(
        &mut self,
        expected: &InstallationReceipt,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        record_installation_removal_locked(self, expected)
    }

    /// Removes one verified canonical Resource bundle and publishes the matching metadata
    /// snapshot through the authoring journal. Native harness artifacts are deliberately not
    /// guessed here; callers must remove their reviewed harness artifacts before invoking this
    /// operation.
    ///
    /// # Errors
    ///
    /// Returns a validation, conflict, persistence, or recovery error when the Resource is
    /// missing, changed, or its journaled canonical bytes cannot be published.
    pub fn remove_canonical_resource(
        &mut self,
        resource_id: &str,
        expected_bundle_digest: &str,
    ) -> Result<LibrarySnapshot, AuthoringError> {
        self.remove_canonical_resources(&[(resource_id, expected_bundle_digest)])
    }

    /// [`Self::remove_canonical_resource`] for several Resources, each `(id, expected bundle
    /// digest)`, in one journaled publication: every one leaves, or none does.
    ///
    /// # Errors
    ///
    /// As [`Self::remove_canonical_resource`], for any of `removals`.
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
        commit_authority_with_removals(self, &snapshot, &bundles, &SystemDependencies)?;
        // The publication replaces source and installation authority from `snapshot`, so the
        // removed Resources' rows leave in the same transaction as their canonical bytes.
        // Pruning is idempotent and only removes baseline capsules no upstream member refers to.
        prune_capsules(self)?;
        Ok(snapshot)
    }
}

impl LibraryWriteSession {
    /// Removes Project `project_id` from the Library: the Project, the receipts of its Targets
    /// (`target_ids`; their files were removed before), its sources, and each Resource that
    /// came only from its repository and has no copy elsewhere, since the repository keeps its
    /// own files. A Resource also installed outside the Project stays, with its receipts, so
    /// no copy is left without one. Returns the removed Resources' ids.
    ///
    /// # Errors
    ///
    /// Returns an error when the Project does not exist or the Library cannot be updated.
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
        snapshot.projects.remove(index);
        snapshot
            .installation_receipts
            .retain(|receipt| !target_ids.contains(&receipt.target_id.to_string()));
        let from_project = |source: &domain::resource::NativeSourceRef| {
            source.project_id.as_deref() == Some(project_id)
        };
        let mut removed = Vec::new();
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
            } else if resource.sources.iter().any(from_project) {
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
        // With no canonical bundle to remove, the publication has no files to journal.
        if removals.is_empty() {
            commit_metadata(self, &snapshot, &RevisionOrigins::default())?;
        } else {
            commit_authority_with_removals(self, &snapshot, &removals, &SystemDependencies)?;
        }
        prune_capsules(self)?;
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

/// Loads the authoritative snapshot for a write without opening any canonical bundle.
///
/// Resources carry metadata and manifests only (`entrypoint_content` is empty). A writer hydrates
/// the Resources it mutates with [`hydrate_for_write`]; publication then re-reads changed bundles
/// in full and checks every unchanged bundle through the stat-keyed verification records.
pub(super) fn load_for_write(
    session: &mut LibraryWriteSession,
    allow_missing: bool,
) -> Result<LibrarySnapshot, AuthoringError> {
    load_snapshot_for_write(session, allow_missing, false)
}

/// Loads the authoritative snapshot and re-verifies and hydrates every canonical bundle.
///
/// Reserved for writers that emit every Resource's bytes, such as portable export.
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

/// Re-verifies one metadata-only Resource's canonical bundle and hydrates its entrypoint.
pub(super) fn hydrate_for_write(
    data_root: &Path,
    resource: &mut Resource,
) -> Result<(), AuthoringError> {
    let (_, content) = crate::load_resource_files_with_entrypoint(data_root, resource)?;
    resource.hydrate_entrypoint_content(content)?;
    Ok(())
}
