//! Portable package and authoritative `SQLite` persistence for a `Kitling` library.

#![warn(unreachable_pub)]
// `unreachable_pub` requires `pub(crate)` for crate-internal items in private modules, which
// is exactly what this nursery lint rejects; the two are documented as conflicting.
#![allow(clippy::redundant_pub_crate)]

pub mod authoring;
mod durability;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod library_copy;
pub mod library_location;
pub mod library_store;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

use domain::digest::sha256_hex;
use domain::revision::RevisionContent;
use domain::{
    identifiers::{BundleDigest, CanonicalRelativePath, DeviceId, ResourceId},
    library::{CURRENT_PORTABLE_PACKAGE_VERSION, LibrarySnapshot},
    lineage::{RevisionParents, RevisionProvenance},
    resource::{InstructionConfig, InvocationPolicy, Resource, ResourceFile, ResourceKind},
};
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use thiserror::Error;

const STATE_FILE: &str = "state.json";
const MAX_STATE_BYTES: u64 = 10 * 1024 * 1024;
pub const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_BUNDLE_BYTES: u64 = 50 * 1024 * 1024;
const MAX_BUNDLE_FILES: usize = 1_000;

/// Formats every timestamp storage hands out as fixed-width RFC 3339 UTC with milliseconds.
///
/// Domain types, portable packages and draft rows compare these strings lexically, so every
/// writer shares one exact representation. `SQLite` `*_ms` columns hold the same instant as
/// milliseconds (`library_store::timestamps`).
#[must_use]
pub fn utc_timestamp(now: chrono::DateTime<chrono::Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Failures that can occur while opening an existing `Kitling` library.
#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("could not read {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not decode {path}: {source}")]
    Decode {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("could not write {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid library: {0}")]
    Invalid(String),
    /// The database's schema marker is newer than this build knows: a newer Kitling has used the
    /// Library. Updating Kitling is the only fix.
    #[error(
        "invalid library: library index schema version {version} was created by a newer version of Kitling; update Kitling to open this library"
    )]
    NewerVersion { version: u32 },
    /// An optimistic precondition failed because durable state changed after it was read.
    ///
    /// Callers should refresh and retry. It displays exactly like [`LibraryError::Invalid`] so
    /// existing user-facing messages are unchanged.
    #[error("invalid library: {0}")]
    Conflict(String),
    /// A referenced Library entity does not exist.
    ///
    /// It displays exactly like [`LibraryError::Invalid`] so existing user-facing messages are
    /// unchanged.
    #[error("invalid library: {0}")]
    NotFound(String),
    #[error("validation failed: {0}")]
    Validation(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("canonical file digest mismatch for {path}")]
    DigestMismatch { path: PathBuf },
    #[error("canonical file size mismatch for {path}: expected {expected}, found {actual}")]
    SizeMismatch {
        path: PathBuf,
        expected: u64,
        actual: u64,
    },
    #[error("library index {context}: {source}")]
    Sqlite {
        context: &'static str,
        #[source]
        source: rusqlite::Error,
    },
}

impl LibraryError {
    /// Whether this is `SQLite` reporting the database busy or locked: another connection holds
    /// it, so the same read may succeed when retried.
    #[must_use]
    pub fn is_database_busy(&self) -> bool {
        matches!(self, Self::Sqlite { source, .. } if matches!(
            source.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        ))
    }
}

/// Metadata needed to render a resource list without opening canonical bundle files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryResourceSummary {
    /// Stable resource identity.
    pub(crate) id: String,
    /// Display name.
    pub(crate) name: String,
    /// Human-readable description.
    pub(crate) description: String,
    /// Resource kind.
    pub(crate) kind: ResourceKind,
    /// Number of manifest entries in the canonical bundle.
    pub(crate) file_count: usize,
    /// Number of linked native sources.
    pub(crate) source_count: usize,
    /// Searchable resource tags.
    pub(crate) tags: Vec<String>,
}

/// Metadata needed to publish the compact library read model without hydrating bundles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LibraryMetadataSummary {
    /// Lightweight resource summaries from the persisted library state.
    pub(crate) resources: Vec<LibraryResourceSummary>,
    /// Number of persisted installation receipts that are currently present at a target.
    pub(crate) installed_target_count: usize,
    /// Number of source and installation records that need user attention.
    pub(crate) attention_count: usize,
}

/// Metadata needed to publish current resource state without opening canonical bundle bytes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct LibraryRevisionSummary {
    /// Stable resource identity.
    pub(crate) resource_id: String,
    /// Current display name.
    pub(crate) name: String,
    /// Current human-readable description.
    pub(crate) description: String,
    /// Current resource kind.
    pub(crate) kind: ResourceKind,
    /// Portable invocation behavior.
    pub(crate) invocation_policy: InvocationPolicy,
    /// Optional ambient instruction placement metadata.
    pub(crate) instruction: Option<InstructionConfig>,
    /// Portable resource version.
    pub(crate) version: String,
    /// Portable resource author.
    pub(crate) author: String,
    /// Portable resource tags.
    pub(crate) tags: Vec<String>,
    /// Manifest entrypoint path.
    pub(crate) entrypoint_path: String,
    /// Current canonical bundle digest.
    pub(crate) bundle_digest: String,
    /// Bounded canonical manifest metadata.
    pub(crate) files: Vec<ResourceFile>,
    /// Native provenance without machine-local real paths.
    pub(crate) provenance: RevisionProvenance,
    /// Current-schema update timestamp used as the current-state timestamp.
    pub(crate) created_at: String,
}

/// Loads and hydrates a current-format portable package without writing to it.
///
/// Persisted resources omit `entrypointContent`; this loader reconstructs it from
/// `resources/<resource-id>/canonical/<entrypoint-path>` and verifies every
/// canonical file against the persisted SHA-256 manifest before returning.
///
/// # Errors
///
/// Returns [`LibraryError`] when the state cannot be read or decoded, is not
/// the current schema, contains unsafe canonical paths, or has a canonical digest mismatch.
pub fn load_portable_snapshot(data_root: &Path) -> Result<LibrarySnapshot, LibraryError> {
    let _span = tracing::info_span!("storage.load_portable_snapshot").entered();
    let state_path = data_root.join(STATE_FILE);
    let bytes = read_limited(&state_path, MAX_STATE_BYTES)?;
    let mut value: Value =
        serde_json::from_slice(&bytes).map_err(|source| LibraryError::Decode {
            path: state_path.clone(),
            source,
        })?;

    let object = value
        .as_object_mut()
        .ok_or_else(|| LibraryError::Invalid("state.json must contain an object".into()))?;
    let version = object.get("schemaVersion").and_then(Value::as_u64);
    if version != Some(u64::from(CURRENT_PORTABLE_PACKAGE_VERSION)) {
        return Err(LibraryError::Invalid(format!(
            "state.json must have schemaVersion {CURRENT_PORTABLE_PACKAGE_VERSION}"
        )));
    }

    let resources = object
        .get_mut("resources")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| LibraryError::Invalid("state.json resources must be an array".into()))?;

    for resource in resources {
        hydrate_resource(data_root, resource)?;
    }

    serde_json::from_value(value).map_err(|source| LibraryError::Decode {
        path: state_path,
        source,
    })
}

/// Creates the unsealed content of one domain revision from bounded library metadata.
///
/// Callers seal the content with [`ResourceRevision::seal`], which assigns a V1 identity.
///
/// # Errors
///
/// Returns a domain validation error when an identity, digest, or parent shape is invalid.
pub(crate) fn revision_content_from_summary(
    summary: &LibraryRevisionSummary,
    device_id: Option<DeviceId>,
    parents: RevisionParents,
    content_available: bool,
) -> Result<RevisionContent, domain::errors::ValidationError> {
    parents.validate_for_revision(false)?;
    Ok(RevisionContent {
        resource_id: ResourceId::try_new(summary.resource_id.clone())?,
        name: summary.name.clone(),
        description: summary.description.clone(),
        kind: summary.kind,
        invocation_policy: summary.invocation_policy,
        instruction: summary.instruction.clone(),
        version: summary.version.clone(),
        author: summary.author.clone(),
        tags: summary.tags.clone(),
        entrypoint_path: summary.entrypoint_path.clone(),
        bundle_digest: BundleDigest::try_new(summary.bundle_digest.clone())?,
        files: summary.files.clone(),
        provenance: summary.provenance.clone(),
        created_at: summary.created_at.clone(),
        content_available,
        tombstone: false,
        device_id,
        parents,
    })
}

/// Reads every canonical file for a previously verified resource and checks its manifest again.
///
/// # Errors
///
/// Returns [`LibraryError`] for an unsafe path, size or digest mismatch, non-regular file, or I/O
/// failure. The returned bytes are suitable for a harness render performed immediately afterward.
pub fn load_resource_files(
    data_root: &Path,
    resource: &Resource,
) -> Result<CanonicalBundle, LibraryError> {
    let _span = tracing::debug_span!(
        "storage.hydrate_resource_files",
        resource_id = %resource.id,
        file_count = resource.files.len(),
    )
    .entered();
    #[cfg(any(test, feature = "test-support"))]
    test_support::note_verified_bundle(&resource.id);
    let canonical_root = canonical_resource_root(data_root, &resource.id)?;
    let expected_files = resource
        .files
        .iter()
        .map(|file| CanonicalFileExpectation {
            relative_path: &file.relative_path,
            digest: &file.digest,
            size: file.size,
        })
        .collect::<Vec<_>>();
    let verified = verify_canonical_files(&canonical_root, &resource.id, &expected_files)?;
    let files = resource
        .files
        .iter()
        .zip(verified)
        .map(|(metadata, verified)| CanonicalBundleFile {
            relative_path: verified.relative_path,
            content: verified.content,
            executable: metadata.executable,
            media_type: metadata.media_type.clone(),
        })
        .collect();
    CanonicalBundle::from_verified_files(files)
        .map_err(|error| LibraryError::Validation(Box::new(error)))
}

/// Verifies every canonical file of a Resource without returning its bytes.
///
/// A file whose `(path, size, mtime_ns, inode)` tuple is unchanged since its bytes last matched
/// the same manifest digest is not reread; any other file is read and hashed in full, and its
/// record is pushed onto `verified` for the caller to write in one batch
/// (`file_verification::record`).
///
/// # Errors
///
/// Returns [`LibraryError`] for an unsafe path, size or digest mismatch, non-regular file, bundle
/// limit violation, or I/O failure.
pub(crate) fn verify_resource_files_cached(
    data_root: &Path,
    resource: &Resource,
    connection: &rusqlite::Connection,
    verified: &mut Vec<library_store::file_verification::VerifiedFile>,
) -> Result<(), LibraryError> {
    #[cfg(any(test, feature = "test-support"))]
    test_support::note_verified_bundle(&resource.id);
    if resource.files.len() > MAX_BUNDLE_FILES {
        return Err(LibraryError::Invalid(format!(
            "resource {} exceeds the {MAX_BUNDLE_FILES}-file bundle limit",
            resource.id
        )));
    }
    let canonical_root = canonical_resource_root(data_root, &resource.id)?;
    if resource.files.is_empty() {
        return Ok(());
    }
    let resolved = resolved_root(&canonical_root)?;
    let mut seen_paths = HashSet::with_capacity(resource.files.len());
    let mut total_bytes = 0_u64;
    for file in &resource.files {
        if !seen_paths.insert(file.relative_path.as_str()) {
            return Err(LibraryError::Invalid(format!(
                "resource {} repeats canonical path {}",
                resource.id, file.relative_path
            )));
        }
        let path = confined_file_in(&canonical_root, &resolved, &file.relative_path)?;
        let metadata = fs::metadata(&path).map_err(|source| LibraryError::Read {
            path: path.clone(),
            source,
        })?;
        if metadata.len() != file.size {
            return Err(LibraryError::SizeMismatch {
                path,
                expected: file.size,
                actual: metadata.len(),
            });
        }
        total_bytes = total_bytes.checked_add(file.size).ok_or_else(|| {
            LibraryError::Invalid(format!("resource {} bundle size overflowed", resource.id))
        })?;
        if file.size > MAX_FILE_BYTES || total_bytes > MAX_BUNDLE_BYTES {
            return Err(LibraryError::Invalid(format!(
                "resource {} exceeds the {MAX_BUNDLE_BYTES}-byte bundle limit",
                resource.id
            )));
        }
        if library_store::file_verification::is_verified(
            connection,
            &path,
            &metadata,
            &file.digest,
        )? {
            continue;
        }
        let content = read_limited(&path, MAX_FILE_BYTES)?;
        if u64::try_from(content.len()).unwrap_or(u64::MAX) != file.size {
            return Err(LibraryError::SizeMismatch {
                path,
                expected: file.size,
                actual: u64::try_from(content.len()).unwrap_or(u64::MAX),
            });
        }
        verified.extend(library_store::file_verification::verify(
            &path,
            &metadata,
            &content,
            &file.digest,
        )?);
    }
    Ok(())
}

pub(crate) fn load_resource_files_with_entrypoint(
    data_root: &Path,
    resource: &Resource,
) -> Result<(CanonicalBundle, String), LibraryError> {
    let files = load_resource_files(data_root, resource)?;
    let content = verified_entrypoint_content(
        &resource.id,
        &resource.entrypoint_path,
        files
            .files()
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice())),
    )?;
    Ok((files, content))
}

struct CanonicalFileExpectation<'a> {
    relative_path: &'a str,
    digest: &'a str,
    size: u64,
}

struct VerifiedCanonicalFile {
    relative_path: String,
    content: Vec<u8>,
}

fn verify_canonical_files(
    canonical_root: &Path,
    resource_id: &str,
    expected_files: &[CanonicalFileExpectation<'_>],
) -> Result<Vec<VerifiedCanonicalFile>, LibraryError> {
    if expected_files.len() > MAX_BUNDLE_FILES {
        return Err(LibraryError::Invalid(format!(
            "resource {resource_id} exceeds the {MAX_BUNDLE_FILES}-file bundle limit"
        )));
    }
    if expected_files.is_empty() {
        return Ok(Vec::new());
    }
    let resolved = resolved_root(canonical_root)?;
    let mut seen_paths = HashSet::with_capacity(expected_files.len());
    let mut total_bytes = 0_u64;
    expected_files
        .iter()
        .map(|file| {
            if !seen_paths.insert(file.relative_path) {
                return Err(LibraryError::Invalid(format!(
                    "resource {resource_id} repeats canonical path {}",
                    file.relative_path
                )));
            }
            let path = confined_file_in(canonical_root, &resolved, file.relative_path)?;
            let content = read_limited(&path, MAX_FILE_BYTES)?;
            let actual_size = u64::try_from(content.len()).map_err(|_| {
                LibraryError::Invalid(format!(
                    "resource {resource_id} file {} is too large",
                    file.relative_path
                ))
            })?;
            if actual_size != file.size {
                return Err(LibraryError::SizeMismatch {
                    path,
                    expected: file.size,
                    actual: actual_size,
                });
            }
            total_bytes = total_bytes.checked_add(actual_size).ok_or_else(|| {
                LibraryError::Invalid(format!("resource {resource_id} bundle size overflowed"))
            })?;
            if total_bytes > MAX_BUNDLE_BYTES {
                return Err(LibraryError::Invalid(format!(
                    "resource {resource_id} exceeds the {MAX_BUNDLE_BYTES}-byte bundle limit"
                )));
            }
            if sha256_hex(&content) != file.digest {
                return Err(LibraryError::DigestMismatch { path });
            }
            Ok(VerifiedCanonicalFile {
                relative_path: file.relative_path.to_owned(),
                content,
            })
        })
        .collect()
}

/// Reads only `resource`'s entrypoint file, verified against its manifest entry (confinement,
/// size and digest); the rest of the bundle is not opened.
///
/// # Errors
///
/// Returns [`LibraryError`] for an entrypoint absent from the manifest, an unsafe path, a size
/// or digest mismatch, content that is not UTF-8, or an I/O failure.
pub(crate) fn read_entrypoint_content(
    data_root: &Path,
    resource: &Resource,
) -> Result<String, LibraryError> {
    let entrypoint = resource.entrypoint_path.as_str();
    let file = resource
        .files
        .iter()
        .find(|file| file.relative_path == entrypoint)
        .ok_or_else(|| {
            LibraryError::Invalid(format!(
                "resource {} entrypoint {entrypoint} is absent from its manifest",
                resource.id
            ))
        })?;
    let canonical_root = canonical_resource_root(data_root, &resource.id)?;
    let verified = verify_canonical_files(
        &canonical_root,
        resource.id.as_str(),
        &[CanonicalFileExpectation {
            relative_path: &file.relative_path,
            digest: &file.digest,
            size: file.size,
        }],
    )?;
    verified_entrypoint_content(
        resource.id.as_str(),
        entrypoint,
        verified
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice())),
    )
}

fn verified_entrypoint_content<'a>(
    resource_id: &str,
    entrypoint: &str,
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
) -> Result<String, LibraryError> {
    let Some((_, content)) = files.into_iter().find(|(path, _)| *path == entrypoint) else {
        return Err(LibraryError::Invalid(format!(
            "resource {resource_id} entrypoint {entrypoint} is absent from its manifest"
        )));
    };
    std::str::from_utf8(content)
        .map(str::to_owned)
        .map_err(|_| {
            LibraryError::Invalid(format!(
                "resource {resource_id} entrypoint {entrypoint} is not UTF-8"
            ))
        })
}

fn hydrate_resource(data_root: &Path, resource: &mut Value) -> Result<(), LibraryError> {
    let object = resource
        .as_object_mut()
        .ok_or_else(|| LibraryError::Invalid("each resource must be an object".into()))?;
    let id = required_string(object, "id")?;
    let entrypoint = required_string(object, "entrypointPath")?;
    let canonical_root = canonical_resource_root(data_root, &id)?;

    let files = object
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| LibraryError::Invalid(format!("resource {id} files must be an array")))?;
    let expected_files = files
        .iter()
        .map(|file| {
            let file = file.as_object().ok_or_else(|| {
                LibraryError::Invalid(format!("resource {id} has an invalid file"))
            })?;
            let relative_path = required_string(file, "relativePath")?;
            let digest = required_string(file, "digest")?;
            let size = file.get("size").and_then(Value::as_u64).ok_or_else(|| {
                LibraryError::Invalid(format!(
                    "resource {id} file {relative_path} has no valid size"
                ))
            })?;
            Ok((relative_path, digest, size))
        })
        .collect::<Result<Vec<_>, LibraryError>>()?;
    let expected_files = expected_files
        .iter()
        .map(|(relative_path, digest, size)| CanonicalFileExpectation {
            relative_path,
            digest,
            size: *size,
        })
        .collect::<Vec<_>>();
    let verified = verify_canonical_files(&canonical_root, &id, &expected_files)?;
    let content = verified_entrypoint_content(
        &id,
        &entrypoint,
        verified
            .iter()
            .map(|file| (file.relative_path.as_str(), file.content.as_slice())),
    )?;
    object.insert("entrypointContent".into(), Value::String(content));
    Ok(())
}

/// The canonical folder of Resource `id` under `data_root`.
///
/// # Errors
///
/// Returns [`LibraryError::Invalid`] for an id that cannot name a folder.
pub fn canonical_resource_root(data_root: &Path, id: &str) -> Result<PathBuf, LibraryError> {
    validate_resource_id_shape(id)?;

    let resources_root = data_root
        .join(authoring::RESOURCES_DIR)
        .canonicalize()
        .map_err(|source| LibraryError::Read {
            path: data_root.join(authoring::RESOURCES_DIR),
            source,
        })?;
    let canonical_root = resources_root
        .join(id)
        .join(authoring::CANONICAL_DIR)
        .canonicalize()
        .map_err(|source| LibraryError::Read {
            path: resources_root.join(id).join(authoring::CANONICAL_DIR),
            source,
        })?;
    if !canonical_root.starts_with(&resources_root) {
        return Err(LibraryError::Invalid(format!(
            "resource {id} canonical root escaped the library"
        )));
    }
    let metadata = fs::metadata(&canonical_root).map_err(|source| LibraryError::Read {
        path: canonical_root.clone(),
        source,
    })?;
    if !metadata.is_dir() {
        return Err(LibraryError::Invalid(format!(
            "resource {id} canonical root is not a directory"
        )));
    }
    Ok(canonical_root)
}

fn validate_resource_id_shape(id: &str) -> Result<(), LibraryError> {
    ResourceId::try_new(id.to_owned())
        .map(|_| ())
        .map_err(|error| LibraryError::Invalid(format!("unsafe resource id: {error}")))
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String, LibraryError> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| LibraryError::Invalid(format!("missing string field {key}")))
}

/// The file at `relative` under `root`, refusing a path that escapes it.
///
/// # Errors
///
/// Returns a validation error for a path that is not a canonical relative path, or
/// that resolves outside `root`.
pub fn confined_file(root: &Path, relative: &str) -> Result<PathBuf, LibraryError> {
    confined_file_in(root, &resolved_root(root)?, relative)
}

/// `root` with every link resolved, for [`confined_file_in`]: resolve it once per Resource,
/// not once per file.
fn resolved_root(root: &Path) -> Result<PathBuf, LibraryError> {
    root.canonicalize().map_err(|source| LibraryError::Read {
        path: root.to_path_buf(),
        source,
    })
}

/// [`confined_file`] under a `root` already resolved to `canonical_root`.
fn confined_file_in(
    root: &Path,
    canonical_root: &Path,
    relative: &str,
) -> Result<PathBuf, LibraryError> {
    let relative_path = CanonicalRelativePath::try_new(relative.to_owned())
        .map_err(|error| LibraryError::Validation(Box::new(error)))?;
    let relative_path = Path::new(relative_path.as_str());
    let candidate = root.join(relative_path);
    let canonical_candidate = candidate
        .canonicalize()
        .map_err(|source| LibraryError::Read {
            path: candidate,
            source,
        })?;
    if !canonical_candidate.starts_with(canonical_root) {
        return Err(LibraryError::Invalid(format!(
            "canonical path escaped its resource root: {relative}"
        )));
    }
    let metadata = fs::metadata(&canonical_candidate).map_err(|source| LibraryError::Read {
        path: canonical_candidate.clone(),
        source,
    })?;
    if !metadata.is_file() {
        return Err(LibraryError::Invalid(format!(
            "canonical path is not a regular file: {relative}"
        )));
    }
    Ok(canonical_candidate)
}

/// Reads `path`, refusing a file larger than `max_bytes`.
///
/// # Errors
///
/// Returns a read error when the file cannot be read or is too large.
pub fn read_limited(path: &Path, max_bytes: u64) -> Result<Vec<u8>, LibraryError> {
    let file = File::open(path).map_err(|source| LibraryError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    let mut contents = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut contents)
        .map_err(|source| LibraryError::Read {
            path: path.to_path_buf(),
            source,
        })?;
    if u64::try_from(contents.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(LibraryError::Invalid(format!(
            "{} exceeds the {max_bytes}-byte read limit",
            path.display()
        )));
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::authoring::{ResourceAuthoring, export_portable_package};
    use crate::library_store::LibraryStore;
    use crate::test_support::skill_input;
    use domain::{inputs::CreateResourceInput, resource::ResourceKind};
    use serde_json::json;
    use std::io::Write as _;
    use tempfile::tempdir;

    #[test]
    fn persisted_timestamps_share_one_lexically_ordered_format() -> Result<(), String> {
        use chrono::TimeZone as _;
        let whole_second = chrono::Utc
            .with_ymd_and_hms(2026, 9, 25, 12, 0, 0)
            .single()
            .ok_or("invalid fixture time")?;
        let later = whole_second + chrono::Duration::milliseconds(7);
        assert_eq!(utc_timestamp(whole_second), "2026-09-25T12:00:00.000Z");
        assert_eq!(utc_timestamp(later), "2026-09-25T12:00:00.007Z");
        assert!(utc_timestamp(whole_second) < utc_timestamp(later));
        Ok(())
    }

    #[test]
    fn invalid_context_identity_preserves_validation_source()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let store = LibraryStore::open(root.path())?;
        let error = store
            .read_context_document("")
            .err()
            .ok_or("invalid identity accepted")?;
        assert!(matches!(error, LibraryError::Validation(_)));
        assert!(
            std::error::Error::source(&error)
                .is_some_and(<dyn std::error::Error>::is::<domain::errors::ValidationError>)
        );
        assert!(!error.to_string().contains("invalid library"));
        Ok(())
    }

    fn write_json(path: &Path, value: &Value) -> Result<(), Box<dyn std::error::Error>> {
        let mut file = fs::File::create(path)?;
        file.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
        Ok(())
    }

    /// Writes a current `state.json` whose only non-empty section is `resources`.
    fn write_state(root: &Path, resources: &Value) -> Result<(), Box<dyn std::error::Error>> {
        write_json(
            &root.join(STATE_FILE),
            &json!({
                "schemaVersion": CURRENT_PORTABLE_PACKAGE_VERSION,
                "resources": resources,
                "projects": [],
                "targets": [],
                "installations": [],
                "history": [],
                "harnesses": []
            }),
        )
    }

    #[test]
    fn loads_empty_portable_snapshot() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        write_state(root.path(), &json!([]))?;
        let snapshot = load_portable_snapshot(root.path())?;
        assert!(snapshot.resources.is_empty());
        Ok(())
    }

    #[test]
    fn loads_one_resource_without_hydrating_other_bundles() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = tempdir()?;
        let first = ResourceAuthoring::default()
            .create_resource(root.path(), skill_input("First resource", "# First"))?;
        let second = ResourceAuthoring::default().create_resource(
            root.path(),
            CreateResourceInput {
                kind: ResourceKind::Agent,
                ..skill_input("Second resource", "# Second")
            },
        )?;
        fs::remove_dir_all(root.path().join(authoring::RESOURCES_DIR).join(&second.id))?;

        let store = LibraryStore::open(root.path())?;
        let loaded = store
            .resource(&first.id)?
            .ok_or("authoritative resource was not found")?;
        assert_eq!(loaded.id, first.id);
        assert_eq!(loaded.entrypoint_content, "# First");
        Ok(())
    }

    #[test]
    fn typed_and_portable_loaders_share_canonical_digest_verification()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let resource = ResourceAuthoring::default()
            .create_resource(root.path(), skill_input("Canonical resource", "# First"))?;
        let package_parent = tempdir()?;
        let package = package_parent.path().join("package");
        export_portable_package(root.path(), &package)?;
        fs::write(
            package
                .join("resources")
                .join(&resource.id)
                .join("canonical")
                .join(&resource.entrypoint_path),
            "# Other",
        )?;

        assert!(matches!(
            load_resource_files(&package, &resource),
            Err(LibraryError::DigestMismatch { .. })
        ));
        assert!(matches!(
            load_portable_snapshot(&package),
            Err(LibraryError::DigestMismatch { .. })
        ));
        Ok(())
    }

    #[test]
    fn rejects_unsupported_state_without_writing() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let state_path = root.path().join(STATE_FILE);
        write_json(
            &state_path,
            &json!({
                "schemaVersion": domain::library::CURRENT_PORTABLE_PACKAGE_VERSION + 1,
                "resources": []
            }),
        )?;
        let before = fs::read(&state_path)?;
        assert!(matches!(
            load_portable_snapshot(root.path()),
            Err(LibraryError::Invalid(_))
        ));
        assert_eq!(fs::read(&state_path)?, before);
        Ok(())
    }

    #[test]
    fn rejects_resource_ids_that_escape_the_library() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        write_state(
            root.path(),
            &json!([{
                "id": "../outside",
                "entrypointPath": "SKILL.md",
                "files": []
            }]),
        )?;

        assert!(matches!(
            load_portable_snapshot(root.path()),
            Err(LibraryError::Invalid(message)) if message.contains("unsafe resource id")
        ));
        Ok(())
    }

    #[test]
    fn requires_the_entrypoint_to_be_in_the_verified_manifest()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("resources/safe/canonical"))?;
        write_state(
            root.path(),
            &json!([{
                "id": "safe",
                "entrypointPath": "SKILL.md",
                "files": []
            }]),
        )?;

        assert!(matches!(
            load_portable_snapshot(root.path()),
            Err(LibraryError::Invalid(message)) if message.contains("absent from its manifest")
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_a_canonical_root_symlinked_outside_the_library()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempdir()?;
        let outside = tempdir()?;
        fs::create_dir_all(root.path().join("resources/safe"))?;
        std::os::unix::fs::symlink(outside.path(), root.path().join("resources/safe/canonical"))?;
        write_state(
            root.path(),
            &json!([{
                "id": "safe",
                "entrypointPath": "SKILL.md",
                "files": []
            }]),
        )?;

        assert!(matches!(
            load_portable_snapshot(root.path()),
            Err(LibraryError::Invalid(message)) if message.contains("escaped the library")
        ));
        Ok(())
    }
}
