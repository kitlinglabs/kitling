//! Portable package export, import, and staging.
//!
//! A package is a folder: `state.json`, each Resource's current bundle under
//! `resources/<id>/canonical/`, and from version 6 each published revision's files under
//! `revisions/<resource id>/<revision>/` and each followed Resource's baseline at its Pin under
//! `baselines/<capsule>/`. Machine-local state is never written: Projects, Targets, receipts,
//! approvals, Project trust, usage, eval runs, update checks, paths, and secrets stay behind.

use super::bundle_transaction::{read_bundle, write_bundle_stage};
use super::fs_support::{
    ensure_absent, ensure_directory, full_sync_directory, io_error, read_optional_limited,
    reject_symlink, remove_generated, sync_directory, write_new_file,
};
use super::{AuthoringError, BundleContent, portable_policy};
use crate::LibraryError;
use domain::bundle_digest::is_prefixed_sha256;
use domain::digest::sha256_hex;
use domain::identifiers::{BundleDigest, ResourceId, RevisionId, UpstreamSourceId};
use domain::portable_package::{PORTABLE_PACKAGE_V5, PortablePackageV5};
use domain::resource::{Resource, ResourceFile};
use domain::revision::{ResourceRevision, RevisionOrigin};
use domain::upstream::{ProposedSource, UpstreamPath, UpstreamPin, UpstreamSourceKind};
use domain::{
    errors::ValidationError,
    library::{CURRENT_PORTABLE_PACKAGE_VERSION, LibrarySnapshot, PortablePackageVersion},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Package folder holding each published revision's files.
const REVISIONS_DIR: &str = "revisions";
/// Package folder holding each followed Resource's baseline at its Pin.
const BASELINES_DIR: &str = "baselines";
/// Largest `state.json` of a package: it lists every revision, so it outgrows a Library's state.
const MAX_PACKAGE_STATE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) const fn empty_library_snapshot() -> LibrarySnapshot {
    LibrarySnapshot {
        schema_version: PortablePackageVersion,
        resources: Vec::new(),
        projects: Vec::new(),
        targets: Vec::new(),
        installation_receipts: Vec::new(),
        history: Vec::new(),
        harnesses: Vec::new(),
        ignored_source_paths: Some(Vec::new()),
    }
}

/// One published revision in a package, with the origin history labels it by.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableRevision {
    pub(super) revision: ResourceRevision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) origin: Option<RevisionOrigin>,
}

/// One Resource that follows a source: its folder, its baseline at the Pin (whose files are in
/// the package), and how it takes the source's updates.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableMember {
    pub(super) resource_id: ResourceId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) upstream_path: Option<UpstreamPath>,
    pub(super) baseline_digest: BundleDigest,
    pub(super) baseline_files: Vec<ResourceFile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) paused: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) held_digest: Option<BundleDigest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) resumed_digest: Option<BundleDigest>,
}

/// One followed source with its Pin and members. Update checks are machine-local and stay
/// behind; the importing Library checks the source again.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableSource {
    pub(super) id: UpstreamSourceId,
    pub(super) kind: UpstreamSourceKind,
    pub(super) pin: UpstreamPin,
    pub(super) members: Vec<PortableMember>,
}

/// One followed marketplace. What its catalog lists is read again after import.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PortableMarketplace {
    pub(super) catalog: ProposedSource,
    pub(super) followed_at_ms: i64,
}

/// A portable package of the current version, or a version-5 package read into it (with no
/// history, sources, or marketplaces).
#[derive(Clone, Debug, Default)]
pub(super) struct PortableLibrary {
    pub(super) resources: Vec<Resource>,
    /// Published revisions, Resource by Resource, parents before children. Empty for a
    /// version-5 package, whose import starts each Resource's history.
    pub(super) revisions: Vec<PortableRevision>,
    /// The head of each Resource, by Resource id.
    pub(super) heads: BTreeMap<String, RevisionId>,
    pub(super) sources: Vec<PortableSource>,
    pub(super) followed_marketplaces: Vec<PortableMarketplace>,
    /// The Resources that are off (Turn off): the user's intent, so it travels with the
    /// Library, never as part of a Revision.
    pub(super) off: Vec<ResourceId>,
}

/// The version-6 wire layout. The machine-local keys of version 5 stay, always empty.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortableLibraryWire {
    schema_version: u8,
    resources: Vec<Resource>,
    projects: Vec<Value>,
    targets: Vec<Value>,
    installations: Vec<Value>,
    history: Vec<Value>,
    harnesses: Vec<Value>,
    #[serde(default)]
    ignored_source_paths: Option<Vec<Value>>,
    revisions: Vec<PortableRevision>,
    heads: BTreeMap<String, RevisionId>,
    sources: Vec<PortableSource>,
    followed_marketplaces: Vec<PortableMarketplace>,
    /// The Resources that are off. Absent in a package written before Off, which reads as
    /// none off; every reader of version 6 reads it, so the version stays.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    off: Vec<ResourceId>,
}

impl PortableLibrary {
    /// The package of `resources` with their native source links removed.
    pub(super) fn from_resources(resources: Vec<Resource>) -> Self {
        Self {
            resources: PortablePackageV5::from_resources(resources)
                .resources()
                .to_vec(),
            ..Self::default()
        }
    }

    fn wire(&self) -> PortableLibraryWire {
        PortableLibraryWire {
            schema_version: CURRENT_PORTABLE_PACKAGE_VERSION,
            resources: self.resources.clone(),
            projects: Vec::new(),
            targets: Vec::new(),
            installations: Vec::new(),
            history: Vec::new(),
            harnesses: Vec::new(),
            ignored_source_paths: Some(Vec::new()),
            revisions: self.revisions.clone(),
            heads: self.heads.clone(),
            sources: self.sources.clone(),
            followed_marketplaces: self.followed_marketplaces.clone(),
            off: self.off.clone(),
        }
    }

    /// Decodes a validated package state of version 5 or 6.
    fn decode(version: u64, state: Value) -> Result<Self, AuthoringError> {
        if version == u64::from(PORTABLE_PACKAGE_V5) {
            let package = PortablePackageV5::decode(state)?;
            return Ok(Self {
                resources: package.resources().to_vec(),
                ..Self::default()
            });
        }
        let wire: PortableLibraryWire = serde_json::from_value(state).map_err(|error| {
            ValidationError::new(
                format!("The Library file is damaged: {error}"),
                "schemaVersion",
            )
        })?;
        if wire
            .resources
            .iter()
            .any(|resource| !resource.sources.is_empty())
        {
            return Err(AuthoringError::PortableSchema(
                "portable resources cannot contain native source links".into(),
            ));
        }
        Ok(Self {
            resources: wire.resources,
            revisions: wire.revisions,
            heads: wire.heads,
            sources: wire.sources,
            followed_marketplaces: wire.followed_marketplaces,
            off: wire.off,
        })
    }
}

/// The bytes a package holds beside the current bundles, which come from the Library itself.
#[derive(Default)]
pub(super) struct PackageFiles {
    /// Each revision's files, by revision.
    pub(super) revisions: Vec<(ResourceId, RevisionId, Vec<BundleContent>)>,
    /// Each member baseline's files, by capsule id.
    pub(super) baselines: Vec<(String, Vec<BundleContent>)>,
}

fn portable_state_bytes(package: &PortableLibrary) -> Result<Vec<u8>, AuthoringError> {
    let path = PathBuf::from(crate::STATE_FILE);
    let mut typed =
        serde_json::to_value(package.wire()).map_err(|source| AuthoringError::StateDecode {
            path: path.clone(),
            source,
        })?;
    let resources = typed
        .get_mut("resources")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            AuthoringError::RecoveryRequired("serialized resources were invalid".into())
        })?;
    for resource in resources {
        resource
            .as_object_mut()
            .ok_or_else(|| {
                AuthoringError::RecoveryRequired("serialized resource was invalid".into())
            })?
            .remove("entrypointContent");
    }
    let mut bytes =
        serde_json::to_vec_pretty(&typed).map_err(|source| AuthoringError::StateDecode {
            path: path.clone(),
            source,
        })?;
    bytes.push(b'\n');
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_PACKAGE_STATE_BYTES {
        return Err(ValidationError::new("Library state exceeds the size limit", "state").into());
    }
    Ok(bytes)
}

/// Loads, hydrates, and verifies the current bundles of a version-5 or version-6 package.
///
/// A package from a newer Kitling is refused with [`AuthoringError::PackageTooNew`].
pub(super) fn load_portable_package(
    package_root: &Path,
) -> Result<PortableLibrary, AuthoringError> {
    let state_path = package_root.join(crate::STATE_FILE);
    reject_symlink(&state_path)?;
    let bytes = read_optional_limited(&state_path, MAX_PACKAGE_STATE_BYTES)?.ok_or_else(|| {
        AuthoringError::Library(LibraryError::Read {
            path: state_path.clone(),
            source: std::io::Error::new(std::io::ErrorKind::NotFound, "state.json is absent"),
        })
    })?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|source| AuthoringError::StateDecode {
            path: state_path.clone(),
            source,
        })?;
    let (version, mut package_state) = portable_policy::validate_package_state(value)?;
    let resources = package_state
        .get_mut("resources")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| {
            AuthoringError::PortableSchema("portable resources must be an array".into())
        })?;
    for resource in resources {
        crate::hydrate_resource(package_root, resource)?;
    }
    PortableLibrary::decode(version, package_state)
}

/// The package folder name of one revision: `sha256:<hex>` becomes `sha256-<hex>`.
fn revision_folder(revision_id: &RevisionId) -> Result<String, AuthoringError> {
    if is_prefixed_sha256(revision_id.as_str()) {
        Ok(revision_id.as_str().replacen(':', "-", 1))
    } else {
        Err(AuthoringError::PortableSchema(format!(
            "unsafe revision id {revision_id}"
        )))
    }
}

/// Reads and verifies the files `manifest` lists under `root`: each must be a regular file of
/// its size and digest, and together they must reproduce `expected` when one is given.
fn read_manifest_files(
    root: &Path,
    manifest: &[ResourceFile],
    expected: Option<&BundleDigest>,
) -> Result<Vec<BundleContent>, AuthoringError> {
    if let Some(expected) = expected
        && &BundleDigest::of_manifest(manifest) != expected
    {
        return Err(AuthoringError::PortableSchema(
            "a file list does not match its digest".into(),
        ));
    }
    manifest
        .iter()
        .map(|file| {
            let path = crate::confined_file(root, &file.relative_path)?;
            let content = crate::read_limited(&path, crate::MAX_FILE_BYTES)?;
            if u64::try_from(content.len()).unwrap_or(u64::MAX) != file.size
                || sha256_hex(&content) != file.digest
            {
                return Err(AuthoringError::Library(LibraryError::DigestMismatch {
                    path,
                }));
            }
            Ok(BundleContent {
                relative_path: file.relative_path.clone(),
                content,
                executable: file.executable,
                media_type: file.media_type.clone(),
            })
        })
        .collect()
}

/// Reads and verifies one revision's files from a package.
pub(super) fn read_package_revision(
    package_root: &Path,
    revision: &ResourceRevision,
) -> Result<Vec<BundleContent>, AuthoringError> {
    let resource_id = ResourceId::try_new(revision.resource_id.as_str().to_owned())?;
    let root = package_root
        .join(REVISIONS_DIR)
        .join(resource_id.as_str())
        .join(revision_folder(revision.revision_id())?);
    reject_symlink(&root)?;
    read_manifest_files(&root, &revision.files, Some(&revision.bundle_digest))
}

/// Reads and verifies one member's baseline files from a package.
pub(super) fn read_package_baseline(
    package_root: &Path,
    capsule_id: &str,
    member: &PortableMember,
) -> Result<Vec<BundleContent>, AuthoringError> {
    super::validation::validate_capsule_id(capsule_id)?;
    let root = package_root.join(BASELINES_DIR).join(capsule_id);
    reject_symlink(&root)?;
    read_manifest_files(&root, &member.baseline_files, Some(&member.baseline_digest))
}

fn write_files(root: &Path, files: &[BundleContent]) -> Result<(), AuthoringError> {
    write_bundle_stage(root, files)?;
    sync_directory(root)
}

/// Writes `portable` as a package folder at `destination`, which must not exist: the current
/// bundles read from `source_root`, and the revision and baseline files in `files`.
pub(super) fn write_portable_package(
    source_root: &Path,
    destination: &Path,
    portable: &PortableLibrary,
    files: &PackageFiles,
) -> Result<(), AuthoringError> {
    let stage = create_package_stage(destination)?;
    let result = (|| {
        let state_bytes = portable_state_bytes(portable)?;
        write_new_file(
            &stage.join(crate::STATE_FILE),
            &state_bytes,
            "write portable state",
        )?;
        let package_resources = stage.join("resources");
        ensure_directory(&package_resources)?;
        for resource in &portable.resources {
            let resource_directory = package_resources.join(&resource.id);
            ensure_directory(&resource_directory)?;
            let bundle = read_bundle(source_root, resource)?;
            write_bundle_stage(&resource_directory.join("canonical"), &bundle)?;
            sync_directory(&resource_directory)?;
        }
        sync_directory(&package_resources)?;
        if !files.revisions.is_empty() {
            let revisions = stage.join(REVISIONS_DIR);
            ensure_directory(&revisions)?;
            for (resource_id, revision_id, bundle) in &files.revisions {
                let resource_directory = revisions.join(resource_id.as_str());
                ensure_directory(&resource_directory)?;
                write_files(
                    &resource_directory.join(revision_folder(revision_id)?),
                    bundle,
                )?;
            }
            sync_directory(&revisions)?;
        }
        if !files.baselines.is_empty() {
            let baselines = stage.join(BASELINES_DIR);
            ensure_directory(&baselines)?;
            for (capsule_id, bundle) in &files.baselines {
                super::validation::validate_capsule_id(capsule_id)?;
                write_files(&baselines.join(capsule_id), bundle)?;
            }
            sync_directory(&baselines)?;
        }
        full_sync_directory(&stage)?;
        fs::rename(&stage, destination)
            .map_err(|source| io_error("publish portable package", destination, source))?;
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        full_sync_directory(parent)
    })();
    if result.is_err() {
        remove_generated(&stage)?;
    }
    result
}

fn create_package_stage(destination: &Path) -> Result<PathBuf, AuthoringError> {
    ensure_absent(destination, "portable package destination")?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_directory(parent)?;
    let name = destination
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            AuthoringError::RecoveryRequired("portable package destination has no name".into())
        })?;
    let stage = parent.join(format!(".{name}.{}.tmp", Uuid::new_v4()));
    ensure_absent(&stage, "portable package staging directory")?;
    fs::create_dir(&stage)
        .map_err(|source| io_error("create portable package stage", &stage, source))?;
    Ok(stage)
}

pub(super) fn reject_package_overlap(
    source_root: &Path,
    destination: &Path,
) -> Result<(), AuthoringError> {
    let source_root = fs::canonicalize(source_root)
        .map_err(|source| io_error("resolve package source", source_root, source))?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = fs::canonicalize(parent)
        .map_err(|source| io_error("resolve package destination parent", parent, source))?;
    if parent.starts_with(&source_root) {
        return Err(AuthoringError::RecoveryRequired(
            "portable package destination must not be inside its source library".into(),
        ));
    }
    Ok(())
}
