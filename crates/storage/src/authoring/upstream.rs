//! Installing and resolving upstream sources through the canonical authoring journal.
//!
//! An install writes every member's canonical bytes (the upstream bytes verbatim, modes
//! included), its baseline capsule (the same bytes, which are the upstream bundle at the pin),
//! and the source and member rows in one authoring transaction. A resolve writes each member's
//! resolved bytes, its new baseline capsule, and the new pin the same way, under a
//! `HeadAndBundle` precondition per member. The journal recovers either to all of it or none, so
//! neither needs ledger states or recovery code of its own.
//!
//! Baseline capsules live in the Library's capsule directory, named by source, Resource, and
//! baseline digest, with a manifest that names their upstream owner.

use super::bundle_transaction::{
    CanonicalBundleWrite, UpstreamCommit, commit_authority_with_upstream, manifest_for,
    read_bundle, write_bundle_stage_with_reuse,
};
use super::folder_import::ImportedFolder;
use super::fs_support::{
    digest, io_error, read_limited_authoring, reject_symlink, remove_generated, sync_directory,
    write_new_file,
};
use super::resources::apply_resource_transition;
use super::validation::{validate_capsule_id, validate_generated};
use super::write_session::{current_resource_head, hydrate_for_write, load_for_write};
use super::{
    AdoptedResourceFile, AuthoringError, BundleContent, Clock, IdGenerator, LibraryWriteSession,
    NATIVE_CAPSULE_FILES_DIR, NATIVE_CAPSULE_MANIFEST, NATIVE_CAPSULES_DIR, ResourceAuthoring,
    StagedFileReuse, verified_capsule_files,
};
use crate::library_store::file_approvals::now_ms;
use crate::library_store::{
    LibraryStore, RevisionOrigins,
    upstream_sources::{
        MemberFollow, StoredUpstreamSource, UpstreamMemberRow, UpstreamPinChange,
        UpstreamRowsChange,
    },
};
use domain::{
    errors::{ConflictError, NotFoundError, ValidationError},
    identifiers::{BundleDigest, ResourceId, UpstreamSourceId},
    lineage::Precondition,
    resource::{Resource, ResourceFile, SourceStatus},
    revision::RevisionOrigin,
    three_way::{FileChoice, FileDecision, ThreeWayFiles, UndecidedRows, resolve_three_way},
    trust::{ApprovalKind, FileApproval},
    upstream::{UpstreamPath, UpstreamPin, UpstreamSourceKind},
};
use engine::mutations::ReplacedRevision;
use engine::upstream::{FollowUpdates, PauseReason};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub mod added_members;

/// Manifest version of an upstream baseline capsule (version 1 was the retired native capsule).
const UPSTREAM_BASELINE_VERSION: u8 = 2;

/// Who an upstream baseline capsule belongs to.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpstreamBaselineOwner {
    pub(crate) source_id: String,
    pub(crate) resource_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpstreamBaselineManifest {
    version: u8,
    upstream: UpstreamBaselineOwner,
    files: Vec<ResourceFile>,
}

/// One baseline capsule an authoring transaction writes.
pub(super) struct UpstreamCapsuleWrite<'a> {
    pub(super) capsule_id: String,
    pub(super) owner: UpstreamBaselineOwner,
    pub(super) bundle: &'a [BundleContent],
    pub(super) manifest: &'a [ResourceFile],
}

/// The capsule directory of one member's baseline at `baseline_digest`.
#[must_use]
pub(crate) fn upstream_baseline_capsule_id(
    source_id: &str,
    resource_id: &str,
    baseline_digest: &str,
) -> String {
    digest(format!("upstream\0{source_id}\0{resource_id}\0{baseline_digest}").as_bytes())
}

/// Stages one baseline capsule: its files, modes included, and a manifest naming its owner.
pub(super) fn write_upstream_capsule_stage(
    stage: &Path,
    capsule: &UpstreamCapsuleWrite<'_>,
    reusable_files: &mut StagedFileReuse,
) -> Result<(), AuthoringError> {
    fs::create_dir(stage)
        .map_err(|error| io_error("create upstream baseline stage", stage, error))?;
    write_bundle_stage_with_reuse(
        &stage.join(NATIVE_CAPSULE_FILES_DIR),
        capsule.bundle,
        Some(reusable_files),
    )?;
    let manifest_path = stage.join(NATIVE_CAPSULE_MANIFEST);
    let manifest_bytes = serde_json::to_vec(&UpstreamBaselineManifest {
        version: UPSTREAM_BASELINE_VERSION,
        upstream: capsule.owner.clone(),
        files: capsule.manifest.to_vec(),
    })
    .map_err(|error| AuthoringError::CapsuleEncode {
        path: manifest_path.clone(),
        source: error,
    })?;
    write_new_file(
        &manifest_path,
        &manifest_bytes,
        "write upstream baseline manifest",
    )?;
    sync_directory(stage)
}

/// Loads and verifies one member's baseline: its owner must be this member and its files must
/// reproduce `baseline_digest`. A missing or invalid baseline fails closed.
///
/// # Errors
///
/// Returns a recovery error when the baseline is missing, malformed, or does not match.
pub(super) fn load_upstream_baseline(
    data_root: &Path,
    source_id: &str,
    resource_id: &str,
    baseline_digest: &str,
) -> Result<Vec<BundleContent>, AuthoringError> {
    let capsule_id = upstream_baseline_capsule_id(source_id, resource_id, baseline_digest);
    validate_capsule_id(&capsule_id)?;
    let capsule_root = data_root.join(NATIVE_CAPSULES_DIR).join(&capsule_id);
    reject_symlink(&capsule_root)?;
    let manifest_path = capsule_root.join(NATIVE_CAPSULE_MANIFEST);
    reject_symlink(&manifest_path)?;
    let bytes = read_limited_authoring(&manifest_path, 512 * 1024).map_err(|_| {
        AuthoringError::RecoveryRequired(format!(
            "the baseline of {resource_id} is missing; read the pinned commit again to rebuild it"
        ))
    })?;
    let manifest: UpstreamBaselineManifest =
        serde_json::from_slice(&bytes).map_err(|source| AuthoringError::CapsuleDecode {
            path: manifest_path.clone(),
            source,
        })?;
    if manifest.version != UPSTREAM_BASELINE_VERSION
        || manifest.upstream
            != (UpstreamBaselineOwner {
                source_id: source_id.to_owned(),
                resource_id: resource_id.to_owned(),
            })
        || BundleDigest::of_manifest(&manifest.files).as_str() != baseline_digest
    {
        return Err(AuthoringError::RecoveryRequired(format!(
            "the baseline of {resource_id} does not match its source"
        )));
    }
    verified_capsule_files(&capsule_root, &manifest.files)
}

/// Whether the capsule already at `capsule.capsule_id` is the verified baseline `capsule` would
/// write: same owner, digest, and file bytes and modes. A crash between a commit and its prune can
/// leave such a capsule behind, and a later revert to that baseline reuses it.
pub(super) fn upstream_capsule_matches(
    data_root: &Path,
    capsule: &UpstreamCapsuleWrite<'_>,
) -> bool {
    let digest = BundleDigest::of_manifest(capsule.manifest);
    if capsule.capsule_id
        != upstream_baseline_capsule_id(
            &capsule.owner.source_id,
            &capsule.owner.resource_id,
            digest.as_str(),
        )
    {
        return false;
    }
    let key = |file: &BundleContent| {
        (
            file.relative_path.clone(),
            file.content.clone(),
            file.executable,
        )
    };
    load_upstream_baseline(
        data_root,
        &capsule.owner.source_id,
        &capsule.owner.resource_id,
        digest.as_str(),
    )
    .is_ok_and(|existing| {
        let mut existing = existing.iter().map(key).collect::<Vec<_>>();
        let mut written = capsule.bundle.iter().map(key).collect::<Vec<_>>();
        existing.sort();
        written.sort();
        existing == written
    })
}

/// Removes every capsule directory no upstream member's baseline refers to, so a baseline that
/// belongs to no member now, and a native capsule older builds kept, are swept. Staging
/// directories (dot-prefixed) belong to a transaction and are left to its recovery.
pub(super) fn prune_capsules(session: &mut LibraryWriteSession) -> Result<(), AuthoringError> {
    let capsules_root = session.data_root().join(NATIVE_CAPSULES_DIR);
    let Ok(entries) = fs::read_dir(&capsules_root) else {
        return Ok(());
    };
    let keep = session
        .store()?
        .upstream_baselines()?
        .into_iter()
        .map(|(source_id, resource_id, baseline_digest)| {
            upstream_baseline_capsule_id(&source_id, &resource_id, &baseline_digest)
        })
        .collect::<std::collections::HashSet<_>>();
    for entry in entries {
        let entry =
            entry.map_err(|source| io_error("read capsule directory", &capsules_root, source))?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') || keep.contains(name) {
            continue;
        }
        remove_generated(&path)?;
    }
    Ok(())
}

/// The bundle a resolve writes: each selected manifest entry's verified bytes, from whichever
/// side holds them.
fn materialize_selected_manifest(
    canonical: &[BundleContent],
    incoming: &[BundleContent],
    selected: &[ResourceFile],
) -> Result<Vec<BundleContent>, AuthoringError> {
    selected
        .iter()
        .map(|manifest| {
            canonical
                .iter()
                .chain(incoming.iter())
                .find(|file| {
                    file.relative_path == manifest.relative_path
                        && digest(&file.content) == manifest.digest
                })
                // A per-file decision may take bytes from one side and the executable bit from
                // the other, so the mode comes from the selected manifest.
                .map(|file| BundleContent {
                    executable: manifest.executable,
                    ..file.clone()
                })
                .ok_or_else(|| {
                    AuthoringError::RecoveryRequired(format!(
                        "selected manifest file {} has no verified bytes",
                        manifest.relative_path
                    ))
                })
        })
        .collect()
}

/// The bundle and manifest of a baseline, for a three-way plan.
///
/// # Errors
///
/// Returns a typed authoring failure when the baseline cannot be read or verified.
pub fn upstream_baseline_manifest(
    data_root: &Path,
    source_id: &str,
    resource_id: &str,
    baseline_digest: &str,
) -> Result<Vec<ResourceFile>, AuthoringError> {
    manifest_for(&load_upstream_baseline(
        data_root,
        source_id,
        resource_id,
        baseline_digest,
    )?)
}

/// One member folder to install: what the folder reader found, bound to its reviewed digest.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamInstallMember {
    pub upstream_path: Option<UpstreamPath>,
    pub folder: ImportedFolder,
    /// The member's reviewed bundle digest.
    pub expected_digest: BundleDigest,
    /// Decision rows the user allowed.
    pub allowed: Vec<FileApproval>,
    /// Decision rows the user declined, remembered so they do not wait.
    pub declined: Vec<FileApproval>,
    pub excluded_targets: Vec<String>,
    /// Which Resource the member becomes.
    pub becomes: MemberResource,
}

/// Which Resource one member of an install becomes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemberResource {
    /// A new Resource under the folder's name.
    New,
    /// An existing Resource of the same kind follows the source instead of a new one: its files
    /// stay, and the member's upstream files become its baseline.
    Link(ResourceId),
    /// An existing Resource of the same kind follows the source with the member's files as its
    /// newest revision; its earlier revisions stay. One that followed another source leaves
    /// it. It must have no harness copy left: one baseline is in charge.
    Replace(ResourceId),
}

/// A reviewed install of a new source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamInstallInput {
    pub source_id: UpstreamSourceId,
    pub kind: UpstreamSourceKind,
    pub pin: UpstreamPin,
    pub members: Vec<UpstreamInstallMember>,
    pub request_id: Option<String>,
    pub approved_at_ms: i64,
    /// The Project the new Resources belong to (never user scope); `None` for every project.
    pub project_id: Option<String>,
}

/// One member of a reviewed resolve.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamResolveMember {
    pub resource_id: ResourceId,
    pub precondition: Precondition,
    pub decisions: Vec<FileDecision>,
    /// The member's incoming files at the new pin, as the folder reader found them.
    pub incoming: Vec<AdoptedResourceFile>,
    /// Decision rows of the incoming files the user allowed.
    pub allowed: Vec<FileApproval>,
    /// Decision rows of the incoming files answered Don't allow. One is recorded only on a path
    /// the user never approved for the Resource (at any digest), so a changed permission they
    /// had approved waits in Approvals and one they had not stays declined.
    pub declined: Vec<FileApproval>,
}

/// A reviewed resolve of a whole source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpstreamResolveInput {
    pub source_id: UpstreamSourceId,
    /// The pin the update was reviewed against; the resolve refuses a source that moved.
    pub base_pin: UpstreamPin,
    pub pin: UpstreamPin,
    pub members: Vec<UpstreamResolveMember>,
    pub approved_at_ms: i64,
    /// The source's new kind when Change source folder moves it to another folder.
    pub repoint: Option<UpstreamSourceKind>,
}

fn bundle_of(files: Vec<AdoptedResourceFile>) -> Vec<BundleContent> {
    files
        .into_iter()
        .map(|file| BundleContent {
            relative_path: file.relative_path,
            content: file.content,
            executable: file.executable,
            media_type: file.media_type,
        })
        .collect()
}

/// The answers of `allowed` (approvals, or declines) whose file the final
/// `manifest` holds as reviewed: an answer never carries over to other bytes, or to a script
/// the resolve did not keep executable.
#[allow(clippy::suspicious_operation_groupings)] // `path` and `relative_path` name the same thing.
fn kept_approvals(
    resource_id: &ResourceId,
    allowed: &[FileApproval],
    manifest: &[ResourceFile],
) -> Vec<(ResourceId, FileApproval)> {
    allowed
        .iter()
        .filter(|approval| {
            manifest.iter().any(|file| {
                file.relative_path == approval.path
                    && file.digest == approval.digest
                    && (approval.kind == ApprovalKind::Permissions || file.executable)
            })
        })
        .map(|approval| (resource_id.clone(), approval.clone()))
        .collect()
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Installs a reviewed upstream source as new Resources, one per member, in one authoring
    /// transaction with their baselines and the source rows. A name already in use takes the
    /// first free slug; a linked member joins its existing Resource, whose files stay, and a
    /// replacing member joins its existing Resource with the member's files as its newest
    /// revision (either joins the Project the source installs into). Returns the new and the
    /// replaced Resources, whose files changed.
    ///
    /// # Errors
    ///
    /// Returns a conflict when a member's files no longer match the review, and a validation,
    /// lock, recovery, or persistence error otherwise.
    #[allow(clippy::too_many_lines)]
    pub fn install_from_upstream(
        &self,
        data_root: &Path,
        input: UpstreamInstallInput,
    ) -> Result<(Vec<Resource>, Vec<ReplacedRevision>), AuthoringError> {
        let checked = input
            .members
            .into_iter()
            .map(|member| {
                Ok((
                    member.folder.check(&member.expected_digest)?,
                    member.upstream_path,
                    (member.allowed, member.declined),
                    member.excluded_targets,
                    member.becomes,
                ))
            })
            .collect::<Result<Vec<_>, AuthoringError>>()?;
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let store = session.store()?;
        // One source per kind, checked under the Library lock so a second install (a double
        // click, or a stale "installed" list) refuses instead of adding a duplicate.
        if store.has_upstream_source_of_kind(&input.kind)? {
            return Err(domain::upstream::SourceAlreadyAdded {
                identity: input.kind.identity(),
            }
            .into());
        }
        // The plugin's sources found moved to another repository go in this transaction; their
        // Resources stay, follow nothing, and may be linked again.
        let replaced = store.moved_upstream_sources_of_kind(&input.kind)?;
        let mut followed = store.upstream_member_ids()?;
        for (_, members) in &replaced {
            followed.retain(|resource_id| !members.contains(resource_id));
        }
        let mut snapshot = load_for_write(&mut session, true)?;
        // The Project must still be registered: an install into it never falls back to user
        // scope.
        let project_index = input
            .project_id
            .as_deref()
            .map(|project_id| {
                snapshot
                    .projects
                    .iter()
                    .position(|project| project.id == project_id)
                    .ok_or_else(|| {
                        NotFoundError::new(
                            "The selected Project is no longer registered",
                            "Project",
                            project_id.to_owned(),
                        )
                    })
            })
            .transpose()?;
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let mut resources = Vec::with_capacity(checked.len());
        let identity = input.kind.short_name();
        let mut rows = UpstreamRowsChange {
            source_id: input.source_id.clone(),
            pin: input.pin.clone(),
            change: UpstreamPinChange::Insert {
                kind: input.kind,
                added_at: timestamp.clone(),
                request_id: input.request_id,
                replaces: replaced
                    .iter()
                    .map(|(source_id, _)| source_id.clone())
                    .collect(),
                switches: Vec::new(),
            },
            members: Vec::with_capacity(checked.len()),
            approvals: Vec::new(),
            declines: Vec::new(),
            excluded_targets: Vec::new(),
            approved_at_ms: input.approved_at_ms,
        };
        // Every member's baseline; canonical bytes only for new and replaced Resources (a
        // linked Resource keeps its own files).
        let mut baselines = Vec::with_capacity(checked.len());
        let mut new_ids = Vec::with_capacity(checked.len());
        let mut switches = Vec::new();
        let mut replaced_heads = Vec::new();
        for (folder, upstream_path, (allowed, declined), excluded_targets, becomes) in checked {
            let existing_index = |resource_id: &ResourceId| {
                snapshot
                    .resources
                    .iter()
                    .position(|resource| resource.id.as_str() == resource_id.as_str())
                    .ok_or_else(|| {
                        AuthoringError::from(NotFoundError::new(
                            "the Resource the member joins was not found",
                            "resource",
                            resource_id.as_str(),
                        ))
                    })
            };
            // Read under the lock: a Resource another member of this install already joined.
            let joined_twice = |resource_id: &ResourceId| {
                rows.members
                    .iter()
                    .any(|member| &member.resource_id == resource_id)
            };
            let resource_id = match becomes {
                MemberResource::Link(linked) => {
                    let existing = &snapshot.resources[existing_index(&linked)?];
                    if existing.kind != folder.kind() {
                        return Err(ValidationError::new(
                            "a member links only to a Resource of its kind",
                            "link",
                        )
                        .into());
                    }
                    // Read under the lock: a Resource another install linked, or one with a
                    // harness copy, since the preview cannot follow this source too.
                    if followed.contains(linked.as_str())
                        || !existing.sources.is_empty()
                        || joined_twice(&linked)
                    {
                        return Err(ConflictError::new(
                            "Source changed. Nothing installed.",
                            linked.as_str(),
                        )
                        .into());
                    }
                    // It joins the Project the source installs into, as a new member does.
                    if let Some(index) = project_index {
                        snapshot.projects[index].assign_resource(linked.to_string());
                    }
                    linked
                }
                MemberResource::Replace(replaced) => {
                    let index = existing_index(&replaced)?;
                    // One baseline is in charge: its harness copies left their folders before
                    // the install (`retire_replaced_copies`), and their sources go with it. A
                    // copy still there refuses the install.
                    if snapshot.resources[index]
                        .sources
                        .iter()
                        .any(|source| source.status != SourceStatus::Missing)
                        || joined_twice(&replaced)
                    {
                        return Err(ConflictError::new(
                            "Source changed. Nothing installed.",
                            replaced.as_str(),
                        )
                        .into());
                    }
                    if followed.contains(replaced.as_str()) {
                        switches.push(replaced.clone());
                    }
                    // Read under the lock, so Undo replace goes back to exactly this version.
                    let before = current_resource_head(&mut session, replaced.as_str())?
                        .ok_or_else(|| {
                            ValidationError::new("The replaced Resource has no version", "members")
                        })?;
                    replaced_heads.push((replaced.clone(), before));
                    hydrate_for_write(data_root, &mut snapshot.resources[index])?;
                    let mut current = snapshot.resources[index].clone();
                    current.replace_sources(Vec::new())?;
                    let transition = folder.replacing(&current, timestamp.clone())?;
                    apply_resource_transition(&mut snapshot, index, transition)?;
                    rows.approvals
                        .extend(kept_approvals(&replaced, &allowed, &folder.manifest));
                    rows.declines
                        .extend(kept_approvals(&replaced, &declined, &folder.manifest));
                    rows.excluded_targets.extend(
                        excluded_targets
                            .into_iter()
                            .map(|target| (replaced.clone(), target)),
                    );
                    if let Some(project) = project_index {
                        snapshot.projects[project].assign_resource(replaced.to_string());
                    }
                    resources.push(snapshot.resources[index].clone());
                    new_ids.push(replaced.clone());
                    replaced
                }
                MemberResource::New => {
                    let resource =
                        folder.new_resource(&snapshot, &self.ids.next_id(), &timestamp)?;
                    let resource_id = ResourceId::try_new(resource.id.to_string())?;
                    rows.approvals
                        .extend(kept_approvals(&resource_id, &allowed, &folder.manifest));
                    rows.declines
                        .extend(kept_approvals(&resource_id, &declined, &folder.manifest));
                    rows.excluded_targets.extend(
                        excluded_targets
                            .into_iter()
                            .map(|target| (resource_id.clone(), target)),
                    );
                    if let Some(index) = project_index {
                        snapshot.projects[index].assign_resource(resource.id.to_string());
                    }
                    snapshot.resources.insert(0, resource.clone());
                    resources.push(resource);
                    new_ids.push(resource_id.clone());
                    resource_id
                }
            };
            rows.members.push(UpstreamMemberRow {
                resource_id: resource_id.clone(),
                upstream_path,
                baseline_digest: folder.bundle_digest.clone(),
                follow: MemberFollow::default(),
            });
            baselines.push((resource_id, folder.bundle, folder.manifest));
        }
        let switched_any = !switches.is_empty();
        if let UpstreamPinChange::Insert {
            switches: switched, ..
        } = &mut rows.change
        {
            *switched = switches;
        }
        let writes = baselines
            .iter()
            .filter(|(resource_id, _, _)| new_ids.contains(resource_id))
            .map(|(resource_id, bundle, _)| CanonicalBundleWrite {
                resource_id: resource_id.as_str(),
                bundle,
            })
            .collect::<Vec<_>>();
        let capsules = baselines
            .iter()
            .zip(&rows.members)
            .map(
                |((resource_id, bundle, manifest), member)| UpstreamCapsuleWrite {
                    capsule_id: upstream_baseline_capsule_id(
                        input.source_id.as_str(),
                        resource_id.as_str(),
                        member.baseline_digest.as_str(),
                    ),
                    owner: UpstreamBaselineOwner {
                        source_id: input.source_id.to_string(),
                        resource_id: resource_id.to_string(),
                    },
                    bundle,
                    manifest,
                },
            )
            .collect::<Vec<_>>();
        commit_authority_with_upstream(
            &mut session,
            &snapshot,
            &writes,
            &RevisionOrigins::every(RevisionOrigin::ReceivedFromUpstream {
                source: identity,
                commit: input.pin.commit.to_string(),
            }),
            &self.ids,
            UpstreamCommit {
                capsules: &capsules,
                rows: vec![rows],
            },
        )?;
        // Still under the lock: the versions the install made.
        let replaced_revisions = replaced_heads
            .into_iter()
            .map(|(resource_id, previous_revision_id)| {
                let revision_id = current_resource_head(&mut session, resource_id.as_str())?
                    .ok_or_else(|| {
                        ValidationError::new("The replaced Resource has no version", "members")
                    })?;
                Ok(ReplacedRevision {
                    resource_id,
                    previous_revision_id,
                    revision_id,
                })
            })
            .collect::<Result<Vec<_>, AuthoringError>>()?;
        if !replaced.is_empty() || switched_any {
            // The baselines of the moved sources, and of the members that switched to this one,
            // belong to no member now.
            prune_capsules(&mut session)?;
        }
        Ok((resources, replaced_revisions))
    }

    /// Resolves a reviewed update of a whole source: each member's bytes from its decisions,
    /// its new baseline, and the new pin, in one authoring transaction. Every member must carry
    /// a `HeadAndBundle` precondition that still holds and a decision for every plan row.
    ///
    /// # Errors
    ///
    /// Returns a conflict when a member or the pin moved since the review, a validation error
    /// for a missing decision or precondition, and a lock, recovery, or persistence error
    /// otherwise.
    #[allow(clippy::too_many_lines)]
    pub fn resolve_upstream(
        &self,
        data_root: &Path,
        input: UpstreamResolveInput,
    ) -> Result<Vec<Resource>, AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let stored = session
            .store()?
            .upstream_source(input.source_id.as_str())?
            .ok_or_else(|| {
                NotFoundError::new(
                    "Source was not found",
                    "UpstreamSource",
                    input.source_id.to_string(),
                )
            })?;
        if stored.pin != input.base_pin {
            return Err(ConflictError::new(
                "Source changed. Nothing installed.",
                input.source_id.as_str(),
            )
            .into());
        }
        if stored.members.len() != input.members.len()
            || input
                .members
                .iter()
                .any(|member| stored.member(member.resource_id.as_str()).is_none())
        {
            return Err(ConflictError::new(
                "The source's members changed since it was reviewed",
                input.source_id.as_str(),
            )
            .into());
        }
        let mut snapshot = load_for_write(&mut session, false)?;
        let timestamp = validate_generated(&self.clock.now(), "clock")?;
        let mut origins = RevisionOrigins::default();
        let mut rows = UpstreamRowsChange {
            source_id: input.source_id.clone(),
            pin: input.pin.clone(),
            change: UpstreamPinChange::Move {
                expected: input.base_pin,
                repoint: input.repoint,
            },
            members: Vec::with_capacity(input.members.len()),
            approvals: Vec::new(),
            declines: Vec::new(),
            excluded_targets: Vec::new(),
            approved_at_ms: input.approved_at_ms,
        };
        let mut canonical_writes = Vec::new();
        let mut baselines = Vec::new();
        let mut resolved = Vec::with_capacity(input.members.len());
        for member in input.members {
            let Precondition::HeadAndBundle { .. } = &member.precondition else {
                return Err(ValidationError::new(
                    "Resolving an update needs the reviewed head and bundle",
                    "precondition",
                )
                .into());
            };
            let row = stored
                .member(member.resource_id.as_str())
                .ok_or_else(|| ValidationError::new("Not a member", "resourceId"))?
                .clone();
            // The answers were read before this lock, so a pause set since then is not in them:
            // a member paused now keeps its copy on every row, whatever the review saw.
            let decisions = if row.follow.paused.is_some() {
                member
                    .decisions
                    .into_iter()
                    .map(|decision| FileDecision {
                        choice: FileChoice::Canonical,
                        ..decision
                    })
                    .collect()
            } else {
                member.decisions
            };
            let index = snapshot
                .resources
                .iter()
                .position(|resource| resource.id == member.resource_id.as_str())
                .ok_or_else(|| {
                    NotFoundError::new(
                        "Resource was not found",
                        "Resource",
                        member.resource_id.to_string(),
                    )
                })?;
            let head = current_resource_head(&mut session, member.resource_id.as_str())?;
            member.precondition.check(
                &member.resource_id,
                head.as_ref(),
                &snapshot.resources[index],
            )?;
            hydrate_for_write(data_root, &mut snapshot.resources[index])?;
            let current = snapshot.resources[index].clone();
            let baseline = manifest_for(&load_upstream_baseline(
                data_root,
                input.source_id.as_str(),
                member.resource_id.as_str(),
                row.baseline_digest.as_str(),
            )?)?;
            let canonical_bundle = read_bundle(data_root, &current)?;
            let canonical = manifest_for(&canonical_bundle)?;
            let incoming_bundle = bundle_of(member.incoming);
            let incoming = if incoming_bundle.is_empty() {
                Vec::new()
            } else {
                manifest_for(&incoming_bundle)?
            };
            let selected = resolve_three_way(
                ThreeWayFiles {
                    baseline: &baseline,
                    canonical: &canonical,
                    observed: &incoming,
                },
                &decisions,
                UndecidedRows::Refuse,
            )
            .map_err(|error| ValidationError::new(error.to_string(), "decisions"))?;
            let bundle =
                materialize_selected_manifest(&canonical_bundle, &incoming_bundle, &selected)?;
            let manifest = manifest_for(&bundle)?;
            let incoming_digest = BundleDigest::of_manifest(&incoming);
            rows.approvals.extend(kept_approvals(
                &member.resource_id,
                &member.allowed,
                &manifest,
            ));
            let approved = session
                .store()?
                .file_approvals(member.resource_id.as_str())?;
            let declined = member
                .declined
                .into_iter()
                .filter(|decline| {
                    !approved.iter().any(|approval| {
                        approval.kind == decline.kind && approval.path == decline.path
                    })
                })
                .collect::<Vec<_>>();
            rows.declines
                .extend(kept_approvals(&member.resource_id, &declined, &manifest));
            if !domain::reconciliation::bundle_manifests_match(&canonical, &manifest) {
                let entrypoint = bundle
                    .iter()
                    .find(|file| file.relative_path == current.entrypoint_path)
                    .ok_or_else(|| {
                        ValidationError::new(
                            "The resolved files leave out the entrypoint",
                            "decisions",
                        )
                    })?;
                let entrypoint_content =
                    String::from_utf8(entrypoint.content.clone()).map_err(|_| {
                        ValidationError::new("The entrypoint must be UTF-8 text", "decisions")
                    })?;
                let transition = current.replace_bundle(
                    current.format,
                    current.entrypoint_path.clone(),
                    entrypoint_content,
                    BundleDigest::of_manifest(&manifest),
                    manifest.clone(),
                    timestamp.clone(),
                )?;
                let resource_id = apply_resource_transition(&mut snapshot, index, transition)?;
                // Taking every upstream row is receiving the update; anything else merged.
                origins.insert(
                    resource_id,
                    if domain::reconciliation::bundle_manifests_match(&incoming, &manifest) {
                        RevisionOrigin::ReceivedFromUpstream {
                            source: stored.kind.short_name(),
                            commit: input.pin.commit.to_string(),
                        }
                    } else {
                        RevisionOrigin::Merged
                    },
                );
                canonical_writes.push((member.resource_id.clone(), bundle));
            }
            let follow = resolved_follow(
                &row,
                ResolvedFiles {
                    baseline: &baseline,
                    canonical: &canonical,
                    incoming: &incoming,
                    resolved: &manifest,
                },
                &incoming_digest,
            );
            if incoming_digest != row.baseline_digest {
                baselines.push((member.resource_id.clone(), incoming_bundle, incoming));
            }
            rows.members.push(UpstreamMemberRow {
                resource_id: member.resource_id.clone(),
                upstream_path: row.upstream_path.clone(),
                baseline_digest: incoming_digest,
                follow,
            });
            resolved.push(member.resource_id);
        }
        if canonical_writes.is_empty() && baselines.is_empty() {
            // Nothing a member holds moved (files outside every member folder did): only the
            // pin moves, in one transaction.
            session.store()?.apply_upstream_rows(&rows)?;
        } else {
            let writes = canonical_writes
                .iter()
                .map(|(resource_id, bundle)| CanonicalBundleWrite {
                    resource_id: resource_id.as_str(),
                    bundle,
                })
                .collect::<Vec<_>>();
            let capsules = baselines
                .iter()
                .map(|(resource_id, bundle, manifest)| UpstreamCapsuleWrite {
                    capsule_id: upstream_baseline_capsule_id(
                        input.source_id.as_str(),
                        resource_id.as_str(),
                        BundleDigest::of_manifest(manifest).as_str(),
                    ),
                    owner: UpstreamBaselineOwner {
                        source_id: input.source_id.to_string(),
                        resource_id: resource_id.to_string(),
                    },
                    bundle,
                    manifest,
                })
                .collect::<Vec<_>>();
            commit_authority_with_upstream(
                &mut session,
                &snapshot,
                &writes,
                &origins,
                &self.ids,
                UpstreamCommit {
                    capsules: &capsules,
                    rows: vec![rows],
                },
            )?;
            prune_capsules(&mut session)?;
        }
        Ok(snapshot
            .resources
            .into_iter()
            .filter(|resource| resolved.iter().any(|id| resource.id == id.as_str()))
            .collect())
    }
}

impl<I, C> ResourceAuthoring<I, C>
where
    I: IdGenerator,
    C: Clock,
{
    /// Replaces `resource_id`'s content with its source's files at the pin (its baseline): the
    /// update it did not take. The old content stays in its history, its updates resume, and a
    /// permission of the new files is declined on a path the user never approved, as an
    /// update's is. Returns the source and, when the content changed, the Resource.
    ///
    /// # Errors
    ///
    /// Returns a not-found error when the Resource follows no source, and a validation, lock,
    /// recovery, or persistence error otherwise.
    pub fn use_source_version(
        &self,
        rules: &dyn engine::ports::DeliveryRules,
        data_root: &Path,
        resource_id: &ResourceId,
    ) -> Result<(UpstreamSourceId, Option<Resource>), AuthoringError> {
        let mut session = LibraryWriteSession::acquire(data_root)?;
        let (source, mut row) = followed_source(session.store()?, resource_id)?
            .ok_or_else(|| follows_no_source(resource_id))?;
        row.follow = MemberFollow::default();
        let mut snapshot = load_for_write(&mut session, false)?;
        let index = snapshot
            .resources
            .iter()
            .position(|resource| resource.id == resource_id.as_str())
            .ok_or_else(|| {
                NotFoundError::new(
                    "Resource was not found",
                    "Resource",
                    resource_id.to_string(),
                )
            })?;
        hydrate_for_write(data_root, &mut snapshot.resources[index])?;
        let current = snapshot.resources[index].clone();
        let bundle = load_upstream_baseline(
            data_root,
            source.id.as_str(),
            resource_id.as_str(),
            row.baseline_digest.as_str(),
        )?;
        let manifest = manifest_for(&bundle)?;
        if domain::reconciliation::bundle_manifests_match(
            &manifest_for(&read_bundle(data_root, &current)?)?,
            &manifest,
        ) {
            session.store()?.apply_upstream_rows(&follow_rows(
                &source,
                row,
                Vec::new(),
                now_ms(),
            ))?;
            return Ok((source.id, None));
        }
        let entrypoint = bundle
            .iter()
            .find(|file| file.relative_path == current.entrypoint_path)
            .ok_or_else(|| {
                ValidationError::new("The source's files leave out the entrypoint", "resourceId")
            })?;
        let entrypoint_content = String::from_utf8(entrypoint.content.clone())
            .map_err(|_| ValidationError::new("The entrypoint must be UTF-8 text", "resourceId"))?;
        let transition = current.replace_bundle(
            current.format,
            current.entrypoint_path.clone(),
            entrypoint_content,
            BundleDigest::of_manifest(&manifest),
            manifest.clone(),
            validate_generated(&self.clock.now(), "clock")?,
        )?;
        apply_resource_transition(&mut snapshot, index, transition)?;
        let declines = declined_on_new_paths(
            rules,
            &session.store()?.file_approvals(resource_id.as_str())?,
            resource_id,
            &current,
            &bundle,
            &manifest,
        );
        let mut origins = RevisionOrigins::default();
        origins.insert(
            resource_id.to_string(),
            RevisionOrigin::ReceivedFromUpstream {
                source: source.kind.short_name(),
                commit: source.pin.commit.to_string(),
            },
        );
        commit_authority_with_upstream(
            &mut session,
            &snapshot,
            &[CanonicalBundleWrite {
                resource_id: resource_id.as_str(),
                bundle: &bundle,
            }],
            &origins,
            &self.ids,
            UpstreamCommit {
                capsules: &[],
                rows: vec![follow_rows(&source, row, declines, now_ms())],
            },
        )?;
        let resource = snapshot
            .resources
            .into_iter()
            .find(|resource| resource.id == resource_id.as_str())
            .ok_or_else(|| {
                NotFoundError::new(
                    "Resource was not found",
                    "Resource",
                    resource_id.to_string(),
                )
            })?;
        Ok((source.id, Some(resource)))
    }
}

/// The permissions of `bundle` (with its `manifest`) as `current`'s new files, declined on every
/// path the user never approved for the Resource: taking a source's files never grants trust,
/// and a path they had approved waits for them again, as after an update.
fn declined_on_new_paths(
    rules: &dyn engine::ports::DeliveryRules,
    approved: &domain::trust::ApprovedFiles,
    resource_id: &ResourceId,
    current: &Resource,
    bundle: &[BundleContent],
    manifest: &[ResourceFile],
) -> Vec<(ResourceId, FileApproval)> {
    let mut files = bundle.iter().filter_map(|file| {
        manifest
            .iter()
            .find(|entry| entry.relative_path == file.relative_path)
            .map(|entry| engine::ports::BundleFileRef {
                path: &file.relative_path,
                digest: &entry.digest,
                content: &file.content,
            })
    });
    rules
        .approvable(current.kind, &current.entrypoint_path, &mut files)
        .iter()
        .flat_map(engine::install_preview::InstallDecision::approvals)
        .filter(|decline| {
            !approved
                .iter()
                .any(|approval| approval.kind == decline.kind && approval.path == decline.path)
        })
        .map(|decline| (resource_id.clone(), decline))
        .collect()
}

/// One member's manifests in a resolve: its baseline at the old pin, its Library copy before,
/// the incoming files, and what the resolve gave it.
#[derive(Clone, Copy)]
struct ResolvedFiles<'a> {
    baseline: &'a [ResourceFile],
    canonical: &'a [ResourceFile],
    incoming: &'a [ResourceFile],
    resolved: &'a [ResourceFile],
}

/// Whether the resolve kept the Library copy of a file the update changed: the update was not
/// (all) taken, so it waits on the member to be used.
fn keeps_an_update_back(files: ResolvedFiles<'_>) -> bool {
    let file = |manifest: &[ResourceFile], path: &str| {
        manifest
            .iter()
            .find(|file| file.relative_path == path)
            .map(|file| (file.digest.clone(), file.executable))
    };
    files
        .baseline
        .iter()
        .chain(files.incoming)
        .map(|file| file.relative_path.as_str())
        .any(|path| {
            let incoming = file(files.incoming, path);
            file(files.baseline, path) != incoming && file(files.resolved, path) != incoming
        })
}

/// How a member takes its source's updates after a resolve: its pause stays; an update it kept
/// its copy over waits at the new baseline (`incoming_digest`), and one it took waits no more;
/// "resumed as it is" holds only while the resolve left its copy alone.
fn resolved_follow(
    row: &UpstreamMemberRow,
    files: ResolvedFiles<'_>,
    incoming_digest: &BundleDigest,
) -> MemberFollow {
    let held_digest = if keeps_an_update_back(files) {
        Some(incoming_digest.clone())
    } else if domain::reconciliation::bundle_manifests_match(files.incoming, files.resolved) {
        None
    } else {
        row.follow.held_digest.clone()
    };
    let resumed_digest =
        domain::reconciliation::bundle_manifests_match(files.canonical, files.resolved)
            .then(|| row.follow.resumed_digest.clone())
            .flatten();
    MemberFollow {
        paused: row.follow.paused,
        held_digest,
        resumed_digest,
    }
}

/// The source rows that change only how `member` of `source` takes its updates: the source
/// stays at its pin and the member at its baseline.
pub(super) fn follow_rows(
    source: &StoredUpstreamSource,
    member: UpstreamMemberRow,
    declines: Vec<(ResourceId, FileApproval)>,
    approved_at_ms: i64,
) -> UpstreamRowsChange {
    UpstreamRowsChange {
        source_id: source.id.clone(),
        pin: source.pin.clone(),
        change: UpstreamPinChange::Stay {
            expected: source.pin.clone(),
        },
        members: vec![member],
        approvals: Vec::new(),
        declines,
        excluded_targets: Vec::new(),
        approved_at_ms,
    }
}

/// The source `resource_id` follows and its member row.
///
/// # Errors
///
/// Returns a not-found error when it follows none, and a storage error otherwise.
pub(super) fn followed_source(
    store: &LibraryStore,
    resource_id: &ResourceId,
) -> Result<Option<(StoredUpstreamSource, UpstreamMemberRow)>, AuthoringError> {
    let Some(source) = store.upstream_source_of(resource_id.as_str())? else {
        return Ok(None);
    };
    let row = source
        .member(resource_id.as_str())
        .cloned()
        .ok_or_else(|| ConflictError::new("The source changed", resource_id.as_str()))?;
    Ok(Some((source, row)))
}

fn follows_no_source(resource_id: &ResourceId) -> AuthoringError {
    NotFoundError::new(
        "The Resource follows no source",
        "UpstreamMember",
        resource_id.to_string(),
    )
    .into()
}

/// Pauses or resumes the updates of `resource_id`. Resuming forgets an update it did not take
/// and marks its copy as it is now as not the user's edit, so the next update replaces it.
///
/// # Errors
///
/// Returns a not-found error when the Resource follows no source, and a lock or persistence
/// error otherwise.
pub fn set_upstream_updates(
    data_root: &Path,
    resource_id: &ResourceId,
    updates: FollowUpdates,
) -> Result<(), AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    let store = session.store()?;
    let (source, mut row) =
        followed_source(store, resource_id)?.ok_or_else(|| follows_no_source(resource_id))?;
    match updates {
        FollowUpdates::Paused => {
            row.follow.paused.get_or_insert(PauseReason::Chosen);
        }
        // A pause the user chose (or a version they went back to) stays theirs. A check's
        // result held for the user goes back to checking (Run check again).
        FollowUpdates::HeldForCheck => {
            if matches!(
                row.follow.paused,
                None | Some(
                    PauseReason::Regressed | PauseReason::Unfinished | PauseReason::TooClose
                )
            ) {
                row.follow.paused = Some(PauseReason::Checking);
            }
        }
        FollowUpdates::Regressed => {
            if matches!(row.follow.paused, None | Some(PauseReason::Checking)) {
                row.follow.paused = Some(PauseReason::Regressed);
            }
        }
        FollowUpdates::Unfinished => {
            if matches!(row.follow.paused, None | Some(PauseReason::Checking)) {
                row.follow.paused = Some(PauseReason::Unfinished);
            }
        }
        FollowUpdates::TooClose => {
            if matches!(row.follow.paused, None | Some(PauseReason::Checking)) {
                row.follow.paused = Some(PauseReason::TooClose);
            }
        }
        FollowUpdates::Following => {
            let resource = store
                .resource_summary_for_upstream(resource_id.as_str())?
                .ok_or_else(|| {
                    NotFoundError::new(
                        "Resource was not found",
                        "Resource",
                        resource_id.to_string(),
                    )
                })?;
            row.follow = MemberFollow {
                paused: None,
                held_digest: None,
                resumed_digest: Some(BundleDigest::of_manifest(&resource.files)),
            };
        }
    }
    store.apply_upstream_rows(&follow_rows(&source, row, Vec::new(), now_ms()))?;
    Ok(())
}

/// Removes an upstream source: every member stops following it and its baseline capsules are
/// pruned. The Resources and their revisions stay. Returns the former members.
///
/// # Errors
///
/// Returns a typed authoring failure when the Library lock or a write fails.
pub fn remove_upstream_source(
    data_root: &Path,
    source_id: &UpstreamSourceId,
) -> Result<Vec<ResourceId>, AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    let Some(members) = session
        .store()?
        .remove_upstream_source(source_id.as_str())?
    else {
        return Err(NotFoundError::new(
            "The source is not in the Library",
            "UpstreamSource",
            source_id.to_string(),
        )
        .into());
    };
    prune_capsules(&mut session)?;
    Ok(members)
}

/// Stops `resource_id` following its source. The Resource and its revisions stay; the member row
/// goes (and the source with its last member), and its baseline is pruned.
///
/// # Errors
///
/// Returns a not-found error when the Resource follows no source, and a lock or persistence error
/// otherwise.
pub fn stop_upstream_updates(
    data_root: &Path,
    resource_id: &ResourceId,
) -> Result<(), AuthoringError> {
    let mut session = LibraryWriteSession::acquire(data_root)?;
    if !session
        .store()?
        .stop_upstream_updates(resource_id.as_str())?
    {
        return Err(NotFoundError::new(
            "The Resource follows no source",
            "UpstreamMember",
            resource_id.to_string(),
        )
        .into());
    }
    prune_capsules(&mut session)
}

/// The update waiting for `resource_id`: its source's files at the pin, when the Resource follows
/// a source whose newer version it hasn't taken. Nothing is applied.
///
/// # Errors
///
/// Returns a typed authoring failure when the source or its baseline capsule can't be read.
pub fn eval_incoming(
    data_root: &Path,
    resource_id: &ResourceId,
) -> Result<Option<engine::eval_records::EvalIncoming>, AuthoringError> {
    let store = LibraryStore::open(data_root)?;
    let Some((source, row)) = followed_source(&store, resource_id)? else {
        return Ok(None);
    };
    if row.follow.held_digest.as_ref() != Some(&row.baseline_digest) {
        return Ok(None);
    }
    let files = load_upstream_baseline(
        data_root,
        source.id.as_str(),
        resource_id.as_str(),
        row.baseline_digest.as_str(),
    )?
    .into_iter()
    .map(|file| domain::upstream::UpstreamFile {
        path: file.relative_path,
        content: file.content,
        executable: file.executable,
    })
    .collect();
    Ok(Some(engine::eval_records::EvalIncoming {
        baseline_digest: row.baseline_digest.clone(),
        paused: row.follow.paused,
        files,
    }))
}
