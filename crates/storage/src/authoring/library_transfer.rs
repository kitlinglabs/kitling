//! Export Library and Import Library: a whole Library as a portable package folder and back.
//!
//! Export reads the Library under its write lock. Import reads and verifies the whole package
//! first, then commits it into an empty Library in one authoring transaction, so a refused or
//! failed import writes nothing.

use super::bundle_transaction::{
    CanonicalBundleWrite, ImportedRevisions, UpstreamCommit, commit_authority_with_files,
    commit_imported_library, manifest_for, read_bundle,
};
use super::portable_package::{
    PackageFiles, PortableLibrary, PortableMarketplace, PortableMember, PortableRevision,
    PortableSource, load_portable_package, read_package_baseline, read_package_revision,
    write_portable_package,
};
use super::upstream::{
    UpstreamBaselineOwner, UpstreamCapsuleWrite, load_upstream_baseline,
    upstream_baseline_capsule_id,
};
use super::write_session::{load_for_write, load_verified_for_write};
use super::{
    AuthoringError, BundleContent, LibraryImport, LibraryWriteSession, SystemDependencies,
};
use crate::library_store::upstream_sources::{
    MemberFollow, UpstreamMemberRow, UpstreamPinChange, UpstreamRowsChange,
};
use crate::library_store::{RevisionOrigins, file_approvals::now_ms};
use domain::identifiers::{ResourceId, RevisionId};
use domain::library::LibrarySnapshot;
use engine::canonical_bundle::{CanonicalBundle, CanonicalBundleFile};
use engine::marketplace_follow::MarketplaceFollowWrite;
use engine::upstream::PauseReason;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

/// Writes the Library held by `session` as a package folder at `destination`.
pub(super) fn export(
    session: &mut LibraryWriteSession,
    destination: &Path,
) -> Result<(), AuthoringError> {
    let snapshot = load_verified_for_write(session, true)?;
    let data_root = session.data_root().to_path_buf();
    let store = session.store()?;
    let (history, heads) = store.exported_history(&snapshot.projects)?;
    let sources = store.upstream_sources(usize::MAX, 0)?;
    let marketplaces = store.followed_marketplaces()?;
    let off = store.off_resources()?;

    let mut package = PortableLibrary::from_resources(snapshot.resources);
    let mut files = PackageFiles::default();
    for exported in history {
        let bundle = exported
            .files
            .into_iter()
            .map(|(file, content)| BundleContent {
                relative_path: file.relative_path,
                content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect();
        files.revisions.push((
            exported.revision.resource_id.clone(),
            exported.revision.revision_id().clone(),
            bundle,
        ));
        let origin = exported.revision.origin().cloned();
        package.revisions.push(PortableRevision {
            revision: exported.revision,
            origin,
        });
    }
    package.heads = heads
        .into_iter()
        .map(|(resource_id, revision_id)| (resource_id.as_str().to_owned(), revision_id))
        .collect();
    for source in sources {
        let mut members = Vec::with_capacity(source.members.len());
        for member in source.members {
            let bundle = load_upstream_baseline(
                &data_root,
                source.id.as_str(),
                member.resource_id.as_str(),
                member.baseline_digest.as_str(),
            )?;
            let baseline_files = manifest_for(&bundle)?;
            files.baselines.push((
                upstream_baseline_capsule_id(
                    source.id.as_str(),
                    member.resource_id.as_str(),
                    member.baseline_digest.as_str(),
                ),
                bundle,
            ));
            members.push(PortableMember {
                resource_id: member.resource_id,
                upstream_path: member.upstream_path,
                baseline_digest: member.baseline_digest,
                baseline_files,
                paused: member
                    .follow
                    .paused
                    .map(|reason| reason.as_str().to_owned()),
                held_digest: member.follow.held_digest,
                resumed_digest: member.follow.resumed_digest,
            });
        }
        package.sources.push(PortableSource {
            id: source.id,
            kind: source.kind,
            pin: source.pin,
            members,
        });
    }
    package.followed_marketplaces = marketplaces
        .into_iter()
        .map(|followed| PortableMarketplace {
            catalog: followed.catalog,
            followed_at_ms: followed.followed_at_ms,
        })
        .collect();
    package.off = off;
    write_portable_package(&data_root, destination, &package, &files)
}

fn damaged(reason: impl Into<String>) -> AuthoringError {
    AuthoringError::PortableSchema(reason.into())
}

/// Checks the history of a version-6 package and reads each revision's verified bytes: every
/// revision belongs to an imported Resource, comes after its parents, and appears once; every
/// Resource has a head among its revisions whose bundle is the Resource's current one.
fn imported_revisions(
    package_root: &Path,
    package: &PortableLibrary,
) -> Result<Option<ImportedRevisions>, AuthoringError> {
    if package.revisions.is_empty() && package.heads.is_empty() {
        return Ok(None);
    }
    let resources: HashMap<&str, &domain::resource::Resource> = package
        .resources
        .iter()
        .map(|resource| (resource.id.as_str(), resource))
        .collect();
    let mut seen: HashMap<&RevisionId, &str> = HashMap::new();
    let mut revisions = Vec::with_capacity(package.revisions.len());
    for PortableRevision { revision, origin } in &package.revisions {
        let resource_id = revision.resource_id.as_str();
        if !resources.contains_key(resource_id) {
            return Err(damaged(format!(
                "revision {} belongs to no imported Resource",
                revision.revision_id()
            )));
        }
        if revision
            .parents
            .as_slice()
            .iter()
            .any(|parent| seen.get(parent) != Some(&resource_id))
        {
            return Err(damaged(format!(
                "revision {} comes before its parent",
                revision.revision_id()
            )));
        }
        if seen.insert(revision.revision_id(), resource_id).is_some() {
            return Err(damaged(format!(
                "revision {} appears twice",
                revision.revision_id()
            )));
        }
        let files = read_package_revision(package_root, revision)?
            .into_iter()
            .map(|file| CanonicalBundleFile {
                relative_path: file.relative_path,
                content: file.content,
                executable: file.executable,
                media_type: file.media_type,
            })
            .collect();
        let bundle = CanonicalBundle::from_verified_files(files)
            .map_err(|error| damaged(format!("revision files are invalid: {error}")))?;
        revisions.push((revision.clone().with_origin(origin.clone()), bundle));
    }
    let mut heads = Vec::with_capacity(package.resources.len());
    for resource in &package.resources {
        let head = package
            .heads
            .get(resource.id.as_str())
            .ok_or_else(|| damaged(format!("Resource {} has no head", resource.id)))?;
        let matches = revisions.iter().any(|(revision, _)| {
            revision.revision_id() == head
                && revision.resource_id.as_str() == resource.id
                && revision.bundle_digest.as_str() == resource.bundle_digest.as_str()
        });
        if !matches {
            return Err(damaged(format!(
                "the head of Resource {} is not its current version",
                resource.id
            )));
        }
        heads.push((ResourceId::try_new(resource.id.clone())?, head.clone()));
    }
    if package.heads.len() != heads.len() {
        return Err(damaged("a head names no imported Resource"));
    }
    Ok(Some((revisions, heads)))
}

/// One source's rows as an import inserts them.
fn source_rows(
    source: &PortableSource,
    resources: &BTreeSet<&str>,
    added_at: &str,
    now: i64,
) -> Result<UpstreamRowsChange, AuthoringError> {
    let members = source
        .members
        .iter()
        .map(|member| {
            if !resources.contains(member.resource_id.as_str()) {
                return Err(damaged(format!(
                    "source {} follows a Resource the file does not hold",
                    source.id
                )));
            }
            let paused = member
                .paused
                .as_deref()
                .map(|paused| {
                    PauseReason::parse(paused)
                        .ok_or_else(|| damaged(format!("unknown pause reason {paused:?}")))
                })
                .transpose()?;
            Ok(UpstreamMemberRow {
                resource_id: member.resource_id.clone(),
                upstream_path: member.upstream_path.clone(),
                baseline_digest: member.baseline_digest.clone(),
                follow: MemberFollow {
                    paused,
                    held_digest: member.held_digest.clone(),
                    resumed_digest: member.resumed_digest.clone(),
                },
            })
        })
        .collect::<Result<Vec<_>, AuthoringError>>()?;
    Ok(UpstreamRowsChange {
        source_id: source.id.clone(),
        pin: source.pin.clone(),
        change: UpstreamPinChange::Insert {
            kind: source.kind.clone(),
            added_at: added_at.to_owned(),
            request_id: None,
            replaces: Vec::new(),
            switches: Vec::new(),
        },
        members,
        approvals: Vec::new(),
        declines: Vec::new(),
        excluded_targets: Vec::new(),
        approved_at_ms: now,
    })
}

/// One member's baseline read from a package: its capsule, owner, verified files, and member.
type PackageBaseline<'a> = (
    String,
    UpstreamBaselineOwner,
    Vec<BundleContent>,
    &'a PortableMember,
);

/// Reads and verifies every member's baseline at its Pin. A Resource follows one source at most.
fn package_baselines<'a>(
    package_root: &Path,
    package: &'a PortableLibrary,
) -> Result<Vec<PackageBaseline<'a>>, AuthoringError> {
    let mut followed = HashSet::new();
    let mut baselines = Vec::new();
    for source in &package.sources {
        for member in &source.members {
            if !followed.insert(member.resource_id.as_str()) {
                return Err(damaged(format!(
                    "Resource {} follows two sources",
                    member.resource_id
                )));
            }
            let capsule_id = upstream_baseline_capsule_id(
                source.id.as_str(),
                member.resource_id.as_str(),
                member.baseline_digest.as_str(),
            );
            let files = read_package_baseline(package_root, &capsule_id, member)?;
            baselines.push((
                capsule_id,
                UpstreamBaselineOwner {
                    source_id: source.id.as_str().to_owned(),
                    resource_id: member.resource_id.as_str().to_owned(),
                },
                files,
                member,
            ));
        }
    }
    Ok(baselines)
}

/// Imports the package at `package_root` into the empty Library at `data_root`.
pub(super) fn import(
    data_root: &Path,
    package_root: &Path,
) -> Result<LibraryImport, AuthoringError> {
    let package = load_portable_package(package_root)?;
    let mut bundles = Vec::with_capacity(package.resources.len());
    for resource in &package.resources {
        // Verifies every current file against the Resource's manifest.
        crate::load_resource_files(package_root, resource)?;
        bundles.push(read_bundle(package_root, resource)?);
    }
    let history = imported_revisions(package_root, &package)?;
    let resource_ids: BTreeSet<&str> = package
        .resources
        .iter()
        .map(|resource| resource.id.as_str())
        .collect();
    let baselines = package_baselines(package_root, &package)?;
    // Only a Skill, Agent or Command of the package can be off.
    for off in &package.off {
        let resource = package
            .resources
            .iter()
            .find(|resource| resource.id == off.as_str())
            .ok_or_else(|| damaged("an off Resource is not in the package"))?;
        if resource.kind == domain::resource::ResourceKind::Instruction {
            return Err(damaged("an Instruction cannot be off"));
        }
    }
    let now = now_ms();
    let added_at = crate::utc_timestamp(chrono::Utc::now());
    let rows = package
        .sources
        .iter()
        .map(|source| source_rows(source, &resource_ids, &added_at, now))
        .collect::<Result<Vec<_>, _>>()?;

    let mut session = LibraryWriteSession::acquire(data_root)?;
    let current = load_for_write(&mut session, true)?;
    if !current.resources.is_empty() || !session.store()?.upstream_sources(1, 0)?.is_empty() {
        return Err(AuthoringError::LibraryNotEmpty);
    }
    if !package.resources.is_empty() {
        let next = LibrarySnapshot {
            resources: package.resources.clone(),
            ..current
        };
        let writes = package
            .resources
            .iter()
            .zip(&bundles)
            .map(|(resource, bundle)| CanonicalBundleWrite {
                resource_id: &resource.id,
                bundle,
            })
            .collect::<Vec<_>>();
        if rows.is_empty() && history.is_none() {
            commit_authority_with_files(
                &mut session,
                &next,
                &writes,
                &RevisionOrigins::default(),
                &SystemDependencies,
            )?;
        } else {
            let capsules = baselines
                .iter()
                .map(|(capsule_id, owner, files, member)| UpstreamCapsuleWrite {
                    capsule_id: capsule_id.clone(),
                    owner: owner.clone(),
                    bundle: files,
                    manifest: &member.baseline_files,
                })
                .collect::<Vec<_>>();
            commit_imported_library(
                &mut session,
                &next,
                &writes,
                &SystemDependencies,
                UpstreamCommit {
                    capsules: &capsules,
                    rows,
                },
                history,
            )?;
        }
    }
    let store = session.store()?;
    for turned_off in store.turn_off(&package.off)? {
        turned_off?;
    }
    for followed in &package.followed_marketplaces {
        store.record_marketplace_follow(&MarketplaceFollowWrite::Follow {
            catalog: followed.catalog.clone(),
            at_ms: followed.followed_at_ms,
            read: None,
        })?;
    }
    Ok(LibraryImport {
        resources: package.resources.len(),
        sources: package.sources.len(),
        marketplaces: package.followed_marketplaces.len(),
    })
}
