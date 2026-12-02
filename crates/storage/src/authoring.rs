//! Transaction-safe canonical resource authoring.

use crate::LibraryError;
#[cfg(test)]
use crate::load_portable_snapshot;
use chrono::Utc;
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    installation::InstallationReceipt,
    library::LibrarySnapshot,
    resource::{
        InstructionConfig, InvocationPolicy, NativeSourceRef, RepresentationFormat, Resource,
        ResourceFile, ResourceKind,
    },
    revision::RestoreRevisionError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

mod adoption;
mod attempts;
mod bundle_transaction;
pub mod folder_import;
mod fs_support;
mod installation;
mod journal;
mod library_transfer;
mod plans;
mod portable_package;
mod portable_policy;
mod resources;
mod restore;
mod saved_copies;
mod tags;
pub mod upstream;
mod validation;
mod write_session;

pub use self::resources::IdempotentCreate;
pub use self::saved_copies::SavedCopyOutcome;

use self::bundle_transaction::manifest_for;
use self::fs_support::{
    confined_capsule_path, file_is_executable, io_error, read_limited_authoring, reject_symlink,
};
use self::portable_package::reject_package_overlap;
use self::resources::{apply_resource_transition, entrypoint_for};
use self::validation::{
    ensure_invocable_description, free_invocation_slug, validate_content, validate_description,
    validate_generated, validate_name, validate_relative_path, validate_resource_id,
};

const LOCK_FILE: &str = ".kitling-library.lock";
const OPERATION_ADMISSION_FILE: &str = ".kitling-operations.lock";
const JOURNAL_FILE: &str = ".kitling-authoring-transaction.json";
/// Library directory holding upstream baseline capsules (named for the native capsules older
/// builds kept there).
pub(crate) const NATIVE_CAPSULES_DIR: &str = "native-capsules";
/// Library directory holding one directory per Resource.
pub(crate) const RESOURCES_DIR: &str = "resources";
/// A Resource directory's current canonical bundle.
pub(crate) const CANONICAL_DIR: &str = "canonical";
/// Where a transaction keeps the previous canonical bundle until the authority commits.
const CANONICAL_BACKUP_DIR: &str = ".canonical.kitling-authoring-backup";
const NATIVE_CAPSULE_MANIFEST: &str = "manifest.json";
const NATIVE_CAPSULE_FILES_DIR: &str = "files";
const MAX_JOURNAL_BYTES: u64 = 4 * 1024 * 1024;
const MAX_NAME_BYTES: usize = 512;
const MAX_DESCRIPTION_BYTES: usize = 32 * 1024;

#[must_use]
pub fn project_paths_equivalent(left: &Path, right: &Path) -> bool {
    left == right
        || match (fs::canonicalize(left), fs::canonicalize(right)) {
            (Ok(left), Ok(right)) => left == right,
            _ => false,
        }
}

/// Supplies identifiers to authoring workflows.
pub trait IdGenerator {
    /// Returns a new opaque identifier.
    fn next_id(&self) -> String;
}

/// Supplies timestamps to authoring workflows.
pub trait Clock {
    /// Returns an ISO-8601 timestamp.
    fn now(&self) -> String;
}

/// Production identifier and clock implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDependencies;

impl IdGenerator for SystemDependencies {
    fn next_id(&self) -> String {
        Uuid::new_v4().to_string()
    }
}

impl Clock for SystemDependencies {
    fn now(&self) -> String {
        crate::utc_timestamp(Utc::now())
    }
}

/// A bounded file copied from a validated native discovery candidate.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptedResourceFile {
    pub relative_path: String,
    pub content: Vec<u8>,
    pub executable: bool,
    pub media_type: String,
}

/// Where a copy recorded as a revision (`ResourceAuthoring::record_copy_revision`) came from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CopyOrigin {
    /// A copy Kitling adopted from or tracks: "Changed in <harness>".
    Adopted,
    /// Kitling's own delivered copy, edited in its harness: "Edited in <harness>".
    EditedInHarness,
}

/// The explicit input to the safe native-to-canonical adoption workflow.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdoptedResourceInput {
    pub name: String,
    pub description: String,
    pub kind: ResourceKind,
    pub invocation_policy: InvocationPolicy,
    pub instruction: Option<InstructionConfig>,
    pub format: RepresentationFormat,
    pub entrypoint_path: String,
    pub files: Vec<AdoptedResourceFile>,
    pub sources: Vec<NativeSourceRef>,
    /// Existing resource selected by reconciliation for source linking.
    /// Automatic adoption preserves its canonical bundle and advances observed source baselines.
    pub linked_resource_id: Option<String>,
    /// Set for a Skill whose every copy lies in Kitling's own plugin folder of this Harness:
    /// the copy may be a Command Kitling delivered there as a skill, which joins that Command
    /// (see [`CommandCopyEquivalence`]) instead of becoming a Skill.
    pub delivered_command_harness: Option<domain::harness::HarnessId>,
    /// What the copy's own files state about the Resource. Of copies of one name adopted
    /// together, the fullest becomes the Resource's version.
    pub declared: domain::discovery::DeclaredMetadata,
}

struct PreparedNativeAdoption {
    resource: Resource,
    bundle: Vec<BundleContent>,
    sources: Vec<NativeSourceRef>,
    writes_canonical: bool,
    changes_snapshot: bool,
}

#[derive(Default)]
struct StagedFileReuse {
    files: HashMap<StagedFileKey, PathBuf>,
}

#[derive(Hash, PartialEq, Eq)]
struct StagedFileKey {
    relative_path: String,
    digest: String,
    executable: bool,
}

/// Canonical and target identity captured before applying a harness plan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallationPrecondition {
    pub expected_bundle_digest: String,
    pub expected_target_root: String,
}

/// Failures produced by canonical resource authoring.
#[derive(Debug, Error)]
pub enum AuthoringError {
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error(transparent)]
    NotFound(#[from] NotFoundError),
    #[error(transparent)]
    Conflict(#[from] ConflictError),
    /// Another Resource of the same kind already has the name's slug.
    #[error(transparent)]
    NameTaken(#[from] Box<domain::resource::ResourceNameTaken>),
    /// Kept as a distinct source (not transparent) so transports can find the typed reason.
    #[error("revision restore was rejected: {0}")]
    Restore(#[from] RestoreRevisionError),
    /// The Library already has a source of this kind; nothing was installed.
    #[error(transparent)]
    SourceAlreadyAdded(#[from] domain::upstream::SourceAlreadyAdded),
    #[error("library is locked by another writer: {path}")]
    Locked { path: PathBuf },
    #[error("could not {operation} {path}: {source}")]
    Io {
        operation: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not decode authoring journal {path}: {source}")]
    JournalDecode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("could not decode library state {path}: {source}")]
    StateDecode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("unsupported or unsafe portable schema: {0}")]
    PortableSchema(String),
    /// The Library file was made by a newer Kitling than this one.
    #[error(
        "This Library file was made by a newer version of Kitling. Update Kitling, then import it again."
    )]
    PackageTooNew { version: u64 },
    /// Import Library goes only into a Library without Resources or sources.
    #[error("This Library already has skills. Import into a new Library.")]
    LibraryNotEmpty,
    #[error("could not encode capsule manifest {path}: {source}")]
    CapsuleEncode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("could not decode capsule manifest {path}: {source}")]
    CapsuleDecode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("authoring recovery requires manual resolution: {0}")]
    RecoveryRequired(String),
}

/// Whether a Harness copy of a Skill holds the Library's files apart from the fields Kitling
/// writes for each Harness (its invocation keys).
///
/// The arguments are `(entrypoint path, Library files, copy files)`, each file `(relative path,
/// bytes)`. Storage reads no Harness spec, so the backend supplies it
/// (`harnesses::invocation_keys::same_apart_from_invocation_keys`).
pub type CopyEquivalence = fn(&str, &[(&str, &[u8])], &[(&str, &[u8])]) -> bool;

/// Whether a copy in a Harness's Commands at a scope holds what delivery writes there for a
/// Command (it carries its entrypoint), apart from the fields Kitling writes for each Harness.
///
/// The copy is the skill folder for a Harness that takes Commands as skills, else the one
/// command file.
///
/// The arguments are `(Command, Harness, scope, copy files)`, each file `(relative path,
/// bytes)`; `false` for a Harness that takes no Commands. The backend supplies it
/// (`harnesses::catalog::holds_delivered_command`).
pub type CommandCopyEquivalence =
    fn(&Resource, domain::harness::HarnessId, domain::resource::Scope, &[(&str, &[u8])]) -> bool;

/// Typed create/update/import service backed by the current library.
#[derive(Clone, Debug)]
pub struct ResourceAuthoring<I = SystemDependencies, C = SystemDependencies> {
    ids: I,
    clock: C,
    /// Without it, every adopted copy that differs from the Library is the user's own.
    copy_equivalence: Option<CopyEquivalence>,
    /// Without it, a Command Kitling delivered as a skill is adopted as a Skill, and a Command's
    /// copy in another Harness's format that differs from the Library is the user's own.
    command_copy_equivalence: Option<CommandCopyEquivalence>,
}

impl Default for ResourceAuthoring {
    fn default() -> Self {
        Self::new(SystemDependencies, SystemDependencies)
    }
}

/// Exports a verified portable package to a new directory.
///
/// The package contains `state.json`, every Resource's verified current bundle, each published
/// revision's files with every Resource's head, and the sources Resources follow with their
/// Pins and baselines, and the followed marketplaces. Machine-local Projects, Targets,
/// installation receipts, approvals, Project trust, usage, eval runs, update checks, native
/// source links, and `SQLite` metadata are left out. The destination is created atomically and
/// must not exist.
///
/// # Errors
///
/// Returns a typed lock, validation, canonical-verification, filesystem, or serialization error.
pub fn export_portable_package(data_root: &Path, destination: &Path) -> Result<(), AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    reject_package_overlap(data_root, destination)?;
    library_transfer::export(&mut session, destination)
}

/// What an import brought into the Library.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LibraryImport {
    /// Resources imported.
    pub resources: usize,
    /// Sources their Resources follow, at the Pins they had.
    pub sources: usize,
    /// Marketplaces followed.
    pub marketplaces: usize,
}

/// Imports a verified portable package into the Library at `data_root`, which must have no
/// Resources and no sources.
///
/// Every current bundle, revision, and baseline is verified against its manifest before anything
/// is written, and the whole import commits in one authoring transaction. A version-5 package
/// carries no history or sources: each Resource starts its history here. A package from a newer
/// Kitling is refused.
///
/// # Errors
///
/// Returns [`AuthoringError::LibraryNotEmpty`] for a Library that has Resources or sources,
/// [`AuthoringError::PackageTooNew`] for a newer package, and a typed validation,
/// canonical-verification, filesystem, or serialization error for a damaged one.
pub fn import_portable_package(
    data_root: &Path,
    package_root: &Path,
) -> Result<LibraryImport, AuthoringError> {
    library_transfer::import(data_root, package_root)
}

/// Records a completed tracked installation in the canonical library metadata.
///
/// The target bytes must already have been committed by the harness workflow. This function
/// serializes metadata writers with resource authoring, re-reads the current library under the
/// shared advisory lock, and atomically publishes the authoritative `SQLite` metadata.
///
/// # Errors
///
/// Returns a typed lock, validation, not-found, conflict, recovery, or persistence failure.
pub fn record_installation(
    data_root: &Path,
    installation: InstallationReceipt,
    precondition: &InstallationPrecondition,
) -> Result<LibrarySnapshot, AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    session.record_installation(installation, precondition)
}

/// Removes a completed tracked-installation receipt from canonical library metadata.
///
/// The harness artifact must already have been safely removed by the harness workflow.
///
/// # Errors
///
/// Returns a typed lock, not-found, recovery, or persistence failure.
pub fn record_installation_removal(
    data_root: &Path,
    expected: &InstallationReceipt,
) -> Result<LibrarySnapshot, AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    session.record_installation_removal(expected)
}

#[derive(Clone, Debug)]
struct BundleContent {
    relative_path: String,
    content: Vec<u8>,
    executable: bool,
    media_type: String,
}

/// Reads a capsule's files and checks them against its manifest: confined regular files whose
/// bytes, sizes, and modes reproduce `manifest_files` exactly.
fn verified_capsule_files(
    capsule_root: &Path,
    manifest_files: &[ResourceFile],
) -> Result<Vec<BundleContent>, AuthoringError> {
    let files_root = capsule_root.join(NATIVE_CAPSULE_FILES_DIR);
    reject_symlink(&files_root)?;
    let mut files = Vec::with_capacity(manifest_files.len());
    for file in manifest_files {
        validate_relative_path(&file.relative_path)?;
        let path = confined_capsule_path(&files_root, &file.relative_path)?;
        let metadata = fs::metadata(&path)
            .map_err(|source| io_error("inspect capsule file", &path, source))?;
        if !metadata.is_file() {
            return Err(AuthoringError::RecoveryRequired(format!(
                "capsule entry {} is not a regular file",
                path.display()
            )));
        }
        let content = read_limited_authoring(&path, super::MAX_FILE_BYTES)?;
        files.push(BundleContent {
            relative_path: file.relative_path.clone(),
            content,
            executable: file_is_executable(&metadata),
            media_type: file.media_type.clone(),
        });
    }
    if manifest_for(&files)? != manifest_files {
        return Err(AuthoringError::RecoveryRequired(format!(
            "capsule manifest does not match its preserved bytes at {}",
            capsule_root.display()
        )));
    }
    Ok(files)
}

/// Named points in an authoring transaction where a test can simulate a crash or an I/O
/// failure. Not recorded anywhere: recovery reads the authority operation id and the files.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Checkpoint {
    Preparing,
    Staged,
    CapsulesSwapped,
    BackedUp,
    BundleSwapped,
    RevisionsPinned,
    AuthorityCommitted,
    /// Inside recovery, before it cleans up after a committed authority.
    FinalizingCommitted,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransactionBundle {
    resource_id: String,
    had_canonical: bool,
    #[serde(default)]
    remove_canonical: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransactionCapsule {
    capsule_id: String,
    had_capsule: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TransactionJournal {
    transaction_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    bundles: Vec<TransactionBundle>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    capsules: Vec<TransactionCapsule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    had_canonical: Option<bool>,
    #[serde(default)]
    authority_operation_id: Option<String>,
}

struct LibraryLock {
    _file: File,
    /// The lock file's `(device, inode)`, registered while this process holds it.
    identity: (u64, u64),
    span: tracing::Span,
    acquired_at: std::time::Instant,
}

/// Shared cross-process admission held by one in-flight durable ledger operation.
///
/// Every mutation holds an admission from before its ledger `begin` until its terminal state.
/// Interrupted-operation recovery runs only when no admission is held, so it can never promote a
/// live operation in this or another process to recovery review.
pub struct OperationAdmission {
    _file: File,
}

/// Holds the canonical library lock across a complete native write workflow.
///
/// Callers must perform the synchronous filesystem workflow on a background executor and must
/// not await while this session is alive.
pub struct LibraryWriteSession {
    data_root: PathBuf,
    /// The authoritative store, opened on first use and reused by every step of the session's
    /// writes. Declared before the lock so the connection closes before the lock is released.
    store: Option<crate::library_store::LibraryStore>,
    _lock: LibraryLock,
}

#[cfg(test)]
mod tests;
