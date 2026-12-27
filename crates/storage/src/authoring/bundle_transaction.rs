//! Journaled canonical bundle transactions and their authority commits.

use super::fs_support::{
    barrier_sync_directory, digest, ensure_absent, ensure_directory, io_error, reject_symlink,
    remove_generated, sync_directory, write_new_file,
};
use super::journal::{authority_committed, recover_locked, write_journal};
use super::validation::{
    validate_capsule_id, validate_internal_name, validate_relative_path, validate_resource_id,
};
use super::{
    AuthoringError, BundleContent, CANONICAL_BACKUP_DIR, CANONICAL_DIR, Checkpoint, IdGenerator,
    JOURNAL_FILE, LibraryWriteSession, NATIVE_CAPSULES_DIR, RESOURCES_DIR, StagedFileKey,
    StagedFileReuse, TransactionBundle, TransactionCapsule, TransactionJournal,
};
use crate::library_store::{ImportedChoices, RevisionOrigins};
use domain::{
    errors::{ConflictError, ValidationError},
    library::LibrarySnapshot,
    resource::{Resource, ResourceFile},
};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::fs::File;
use std::path::Path;
use uuid::Uuid;

pub(super) fn commit<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    resource_id: &str,
    bundle: &[BundleContent],
    origins: &RevisionOrigins,
    ids: &I,
) -> Result<(), AuthoringError> {
    commit_with_meta(session, next, resource_id, bundle, origins, ids, Vec::new())
}

pub(super) fn commit_with_meta<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    resource_id: &str,
    bundle: &[BundleContent],
    origins: &RevisionOrigins,
    ids: &I,
    meta: Vec<(String, String)>,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        &[CanonicalBundleWrite {
            resource_id,
            bundle,
        }],
        &[],
        origins,
        ids,
        None,
        None,
        None,
        meta,
        false,
    )
}

#[derive(Clone, Copy)]
pub(super) struct CanonicalBundleWrite<'a> {
    pub(super) resource_id: &'a str,
    pub(super) bundle: &'a [BundleContent],
}

#[derive(Clone, Copy)]
pub(super) struct CanonicalBundleRemoval<'a> {
    pub(super) resource_id: &'a str,
    pub(super) expected_bundle_digest: &'a str,
}

/// Commits the removal of `removals`. `others_unchanged` says `next` holds every other Resource
/// exactly as stored, so the publication touches only the removed ones; a caller that changed
/// another Resource (a removed Project's sources) passes `false` for the full publication.
pub(super) fn commit_authority_with_removals<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    removals: &[CanonicalBundleRemoval<'_>],
    ids: &I,
    others_unchanged: bool,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        &[],
        removals,
        &RevisionOrigins::default(),
        ids,
        None,
        None,
        None,
        Vec::new(),
        others_unchanged,
    )
}

/// Commits `bundle` as `resource_id`'s canonical bundle with `attempt`, the unpublished revision
/// that already holds exactly this content, as its new head: the ordinary journaled commit,
/// except that the stored attempt is selected instead of a new revision being appended.
pub(super) fn commit_attempt_publication<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    resource_id: &str,
    bundle: &[BundleContent],
    attempt: &domain::revision::ResourceRevision,
    ids: &I,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        &[CanonicalBundleWrite {
            resource_id,
            bundle,
        }],
        &[],
        &RevisionOrigins::default(),
        ids,
        None,
        Some(attempt),
        None,
        Vec::new(),
        false,
    )
}

pub(super) struct UpstreamCommit<'a> {
    pub(super) capsules: &'a [super::upstream::UpstreamCapsuleWrite<'a>],
    pub(super) rows: Vec<crate::library_store::upstream_sources::UpstreamRowsChange>,
}

/// Commits canonical bundles, upstream baseline capsules, and the source rows in one authoring
/// transaction: a crash at any checkpoint recovers to all of them or none.
pub(super) fn commit_authority_with_upstream<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    writes: &[CanonicalBundleWrite<'_>],
    origins: &RevisionOrigins,
    ids: &I,
    upstream: UpstreamCommit<'_>,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        writes,
        &[],
        origins,
        ids,
        Some(upstream),
        None,
        None,
        Vec::new(),
        false,
    )
}

pub(super) fn commit_authority_with_files<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    writes: &[CanonicalBundleWrite<'_>],
    origins: &RevisionOrigins,
    ids: &I,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        writes,
        &[],
        origins,
        ids,
        None,
        None,
        None,
        Vec::new(),
        false,
    )
}

pub(super) type ImportedRevisions = (
    Vec<(
        domain::revision::ResourceRevision,
        engine::canonical_bundle::CanonicalBundle,
    )>,
    Vec<(
        domain::identifiers::ResourceId,
        domain::identifiers::RevisionId,
    )>,
);

#[derive(Default)]
pub(super) struct ImportedLibrary {
    /// Its revisions as they are; without them each Resource starts with a new revision.
    pub(super) history: Option<ImportedRevisions>,
    pub(super) choices: ImportedChoices,
}

/// Commits an imported Library in one authoring transaction: its canonical bundles, its
/// baseline capsules and source rows, its history, and its choices.
pub(super) fn commit_imported_library<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    writes: &[CanonicalBundleWrite<'_>],
    ids: &I,
    upstream: UpstreamCommit<'_>,
    imported: ImportedLibrary,
) -> Result<(), AuthoringError> {
    commit_authority_with_changes(
        session,
        next,
        writes,
        &[],
        &RevisionOrigins::default(),
        ids,
        Some(upstream),
        None,
        Some(imported),
        Vec::new(),
        false,
    )
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn commit_authority_with_changes<I: IdGenerator>(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    writes: &[CanonicalBundleWrite<'_>],
    removals: &[CanonicalBundleRemoval<'_>],
    origins: &RevisionOrigins,
    ids: &I,
    upstream: Option<UpstreamCommit<'_>>,
    attempt: Option<&domain::revision::ResourceRevision>,
    imported: Option<ImportedLibrary>,
    meta: Vec<(String, String)>,
    others_unchanged: bool,
) -> Result<(), AuthoringError> {
    let capsules = upstream
        .as_ref()
        .map_or(&[][..], |upstream| upstream.capsules);
    let upstream_rows = upstream.map_or_default(|upstream| upstream.rows);
    let has_capsules = !capsules.is_empty();
    if writes.is_empty() && !has_capsules && removals.is_empty() {
        return Err(AuthoringError::RecoveryRequired(
            "authoring transaction contains no filesystem writes".into(),
        ));
    }
    for resource in &next.resources {
        resource.validate()?;
    }
    let transaction_id = validate_resource_id(&ids.next_id())?;
    let library_resources = session.data_root().join(RESOURCES_DIR);
    if !writes.is_empty() {
        ensure_directory(&library_resources)?;
    }
    let stage_name = format!(".canonical-{transaction_id}.tmp");
    let capsule_stage_name = format!(".capsules-{transaction_id}.tmp");
    validate_internal_name(&stage_name)?;
    validate_internal_name(&capsule_stage_name)?;
    let journal_path = session.data_root().join(JOURNAL_FILE);
    ensure_absent(&journal_path, "authoring journal")?;

    let mut seen_resource_ids = HashSet::with_capacity(writes.len() + removals.len());
    let mut bundles = Vec::with_capacity(writes.len() + removals.len());
    for write in writes {
        let resource_id = validate_resource_id(write.resource_id)?;
        if !seen_resource_ids.insert(resource_id.clone()) {
            return Err(AuthoringError::RecoveryRequired(format!(
                "canonical transaction contains duplicate resource {resource_id}"
            )));
        }
        let resource_root = library_resources.join(&resource_id);
        ensure_directory(&resource_root)?;
        let canonical = resource_root.join(CANONICAL_DIR);
        reject_symlink(&canonical)?;
        ensure_absent(
            &resource_root.join(CANONICAL_BACKUP_DIR),
            "canonical transaction backup",
        )?;
        ensure_absent(
            &resource_root.join(&stage_name),
            "canonical staging directory",
        )?;
        let had_canonical = canonical
            .try_exists()
            .map_err(|source| io_error("inspect current canonical bundle", &canonical, source))?;
        bundles.push(TransactionBundle {
            resource_id: resource_id.to_string(),
            had_canonical,
            remove_canonical: false,
        });
    }
    // Each removal's current Resource is read by its id, and their bundles verified together
    // through the stat-keyed cache once each removal is checked.
    let mut current_resources = HashMap::with_capacity(removals.len());
    for removal in removals {
        let resource_id = validate_resource_id(removal.resource_id)?;
        if let Some(resource) = session
            .store()?
            .resource_metadata(resource_id.as_str())
            .map_err(AuthoringError::Library)?
        {
            current_resources.insert(resource.id.clone(), resource);
        }
    }
    let mut removed_resources = Vec::with_capacity(removals.len());
    for removal in removals {
        let resource_id = validate_resource_id(removal.resource_id)?;
        if !seen_resource_ids.insert(resource_id.clone()) {
            return Err(AuthoringError::RecoveryRequired(format!(
                "canonical transaction contains duplicate resource {resource_id}"
            )));
        }
        if next
            .resources
            .iter()
            .any(|resource| resource.id == resource_id)
        {
            return Err(AuthoringError::RecoveryRequired(format!(
                "canonical removal {resource_id} is still present in the next snapshot"
            )));
        }
        let current_resource = current_resources.remove(&resource_id).ok_or_else(|| {
            AuthoringError::RecoveryRequired(format!(
                "canonical removal {resource_id} is absent from current authority"
            ))
        })?;
        if current_resource.bundle_digest != removal.expected_bundle_digest {
            return Err(AuthoringError::Conflict(ConflictError::new(
                "The canonical Resource changed during deletion",
                current_resource.bundle_digest.clone(),
            )));
        }
        let resource_root = library_resources.join(&resource_id);
        ensure_directory(&resource_root)?;
        let canonical = resource_root.join(CANONICAL_DIR);
        reject_symlink(&canonical)?;
        ensure_absent(
            &resource_root.join(CANONICAL_BACKUP_DIR),
            "canonical transaction backup",
        )?;
        let had_canonical = canonical
            .try_exists()
            .map_err(|source| io_error("inspect canonical removal", &canonical, source))?;
        if !had_canonical {
            return Err(AuthoringError::RecoveryRequired(format!(
                "canonical bundle for removal {resource_id} is missing"
            )));
        }
        bundles.push(TransactionBundle {
            resource_id: resource_id.to_string(),
            had_canonical,
            remove_canonical: true,
        });
        removed_resources.push(current_resource);
    }
    if !removed_resources.is_empty() {
        session
            .store()?
            .verify_resource_files_cached(&removed_resources)
            .map_err(AuthoringError::Library)?;
    }

    let capsules_root = session.data_root().join(NATIVE_CAPSULES_DIR);
    let mut seen_capsule_ids = HashSet::with_capacity(capsules.len());
    let mut transaction_capsules = Vec::with_capacity(capsules.len());
    for capsule in capsules {
        let capsule_id = &capsule.capsule_id;
        validate_capsule_id(capsule_id)?;
        if !seen_capsule_ids.insert(capsule_id.clone()) {
            return Err(AuthoringError::RecoveryRequired(format!(
                "authoring transaction contains duplicate baseline capsule {capsule_id}"
            )));
        }
        let destination = capsules_root.join(capsule_id);
        // An upstream baseline is addressed by its owner and digest: one already there with
        // exactly these bytes (left by a crash before a prune) is kept, not rewritten.
        let had_capsule = destination.try_exists().unwrap_or(false)
            && super::upstream::upstream_capsule_matches(session.data_root(), capsule);
        if !had_capsule {
            ensure_absent(&destination, "baseline capsule transaction destination")?;
        }
        transaction_capsules.push(TransactionCapsule {
            capsule_id: capsule_id.clone(),
            had_capsule,
        });
    }
    let kept_capsules = transaction_capsules
        .iter()
        .filter(|capsule| capsule.had_capsule)
        .map(|capsule| capsule.capsule_id.clone())
        .collect::<HashSet<_>>();

    let journal = TransactionJournal {
        transaction_id: transaction_id.to_string(),
        bundles,
        capsules: transaction_capsules,
        resource_id: None,
        stage_name: None,
        had_canonical: None,
        authority_operation_id: Some(transaction_id.to_string()),
    };
    write_journal(session.data_root(), &journal)?;

    let outcome = (|| {
        crash_point(Checkpoint::Preparing)?;
        if has_capsules {
            ensure_directory(&capsules_root)?;
            let capsule_stage_root = capsules_root.join(&capsule_stage_name);
            ensure_absent(&capsule_stage_root, "baseline capsule staging directory")?;
            fs::create_dir(&capsule_stage_root).map_err(|source| {
                io_error(
                    "create baseline capsule staging directory",
                    &capsule_stage_root,
                    source,
                )
            })?;
            let mut reusable_files = StagedFileReuse::default();
            for capsule in capsules
                .iter()
                .filter(|capsule| !kept_capsules.contains(&capsule.capsule_id))
            {
                super::upstream::write_upstream_capsule_stage(
                    &capsule_stage_root.join(&capsule.capsule_id),
                    capsule,
                    &mut reusable_files,
                )?;
            }
            sync_directory(&capsule_stage_root)?;
            sync_directory(&capsules_root)?;
        }
        for write in writes {
            let stage = library_resources.join(write.resource_id).join(&stage_name);
            write_bundle_stage(&stage, write.bundle)?;
            sync_directory(&library_resources.join(write.resource_id))?;
        }
        if !writes.is_empty() {
            sync_directory(&library_resources)?;
        }
        barrier_sync_directory(session.data_root())?;
        crash_point(Checkpoint::Staged)?;

        if has_capsules {
            let capsule_stage_root = capsules_root.join(&capsule_stage_name);
            for capsule in journal
                .capsules
                .iter()
                .filter(|capsule| !capsule.had_capsule)
            {
                let stage = capsule_stage_root.join(&capsule.capsule_id);
                let destination = capsules_root.join(&capsule.capsule_id);
                fs::rename(&stage, &destination)
                    .map_err(|source| io_error("commit baseline capsule", &stage, source))?;
            }
            remove_generated(&capsule_stage_root)?;
            sync_directory(&capsules_root)?;
        }
        if has_capsules {
            barrier_sync_directory(session.data_root())?;
            crash_point(Checkpoint::CapsulesSwapped)?;
        }

        for bundle in &journal.bundles {
            if bundle.had_canonical {
                let resource_root = library_resources.join(&bundle.resource_id);
                let canonical = resource_root.join(CANONICAL_DIR);
                let backup = resource_root.join(CANONICAL_BACKUP_DIR);
                fs::rename(&canonical, &backup)
                    .map_err(|source| io_error("back up canonical bundle", &canonical, source))?;
                sync_directory(&resource_root)?;
            }
        }
        // No barrier between the backup and the swap: both are renames in the Resource's own
        // folder, which the filesystem journals in order, and the staged bytes they expose were
        // ordered ahead of both above. Recovery handles a crash after either.
        crash_point(Checkpoint::BackedUp)?;

        for bundle in journal
            .bundles
            .iter()
            .filter(|bundle| !bundle.remove_canonical)
        {
            let resource_root = library_resources.join(&bundle.resource_id);
            let canonical = resource_root.join(CANONICAL_DIR);
            let stage = resource_root.join(&stage_name);
            fs::rename(&stage, &canonical)
                .map_err(|source| io_error("commit canonical bundle", &stage, source))?;
            sync_directory(&resource_root)?;
        }
        barrier_sync_directory(session.data_root())?;
        crash_point(Checkpoint::BundleSwapped)?;

        let (data_root, store) = session.root_and_store()?;
        // Removing Resources when the caller changed no other one: no revision is prepared, and
        // the publication reads and rewrites only what the removal changes.
        let removal_only = others_unchanged
            && writes.is_empty()
            && !has_capsules
            && !removals.is_empty()
            && imported.is_none()
            && attempt.is_none();
        let incremental_resource =
            (writes.len() == 1 && !has_capsules && removals.is_empty() && imported.is_none())
                .then(|| {
                    next.resources
                        .iter()
                        .find(|resource| resource.id == writes[0].resource_id)
                })
                .flatten();
        let ImportedLibrary { history, choices } = imported.unwrap_or_default();
        // Removing Resources appends no revision: it changes no other one.
        let prepared = if removal_only {
            crate::library_store::PreparedRevisionPublication::default()
        } else if let Some((revisions, heads)) = history {
            store.prepare_imported_history(revisions, heads)?
        } else {
            match (incremental_resource, attempt) {
                (Some(resource), Some(attempt)) => {
                    store.prepare_attempt_publication(&next.projects, resource, attempt.clone())?
                }
                (None, Some(_)) => {
                    return Err(AuthoringError::RecoveryRequired(
                        "an attempt is published only on its own".into(),
                    ));
                }
                (Some(resource), None) => {
                    store.prepare_resource_revision(&next.projects, resource, origins)?
                }
                (None, None) => store.prepare_revision_publication(next, origins)?,
            }
        }
        .with_upstream(upstream_rows.clone())
        .with_meta(meta)
        .with_choices(choices);
        // Every preparer that pins revision bytes orders them with its own barrier
        // (`flush_revision_publication`), and nothing is written between it and the commit.
        crash_point(Checkpoint::RevisionsPinned)?;
        if removal_only {
            let removed = removals
                .iter()
                .map(|removal| removal.resource_id.to_owned())
                .collect::<Vec<_>>();
            store.publish_resource_removals_prepared(
                next,
                &removed,
                &journal.transaction_id,
                &prepared,
            )?;
        } else if let Some(resource) = incremental_resource {
            store.publish_resource_revision_prepared(
                next,
                resource,
                &journal.transaction_id,
                &prepared,
            )?;
        } else {
            store.publish_authoritative_snapshot_prepared(
                next,
                &journal.transaction_id,
                &prepared,
            )?;
        }
        // Ordered after every phase before it, not flushed to the device: a power loss may
        // undo the newest commits, each whole, never part of one.
        barrier_sync_directory(data_root)?;
        crash_point(Checkpoint::AuthorityCommitted)?;
        recover_locked(session)
    })();

    if let Err(error) = outcome {
        if is_simulated_crash(&error) {
            // The process "died" here: nothing below runs, so recovery at the next open is what
            // a test checks.
            return Err(error);
        }
        // The authority decides: a publication that committed is the caller's success, even if
        // the cleanup after it fails now; the next lock's recovery finishes that cleanup.
        if authority_committed(session, &transaction_id)? {
            if let Err(cleanup) = recover_locked(session) {
                tracing::warn!(error = %error, cleanup = %cleanup, "authoring transaction committed; cleanup is incomplete and resumes at the next lock");
            } else {
                tracing::warn!(error = %error, "authoring transaction committed; post-commit step failed and was recovered");
            }
            return Ok(());
        }
        recover_locked(session)?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
thread_local! {
    pub(super) static CRASH_AFTER: std::cell::Cell<Option<Checkpoint>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
const SIMULATED_CRASH: &str = "simulated crash";

#[cfg(test)]
thread_local! {
    pub(super) static FAIL_AFTER: std::cell::Cell<Option<Checkpoint>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(super) fn crash_point(phase: Checkpoint) -> Result<(), AuthoringError> {
    if CRASH_AFTER.with(std::cell::Cell::get) == Some(phase) {
        CRASH_AFTER.with(|crash| crash.set(None));
        return Err(AuthoringError::RecoveryRequired(SIMULATED_CRASH.into()));
    }
    // Sticky until the test clears it, so a retried recovery fails the same way.
    if FAIL_AFTER.with(std::cell::Cell::get) == Some(phase) {
        return Err(AuthoringError::RecoveryRequired(
            "simulated I/O failure".into(),
        ));
    }
    Ok(())
}

#[cfg(not(test))]
#[allow(clippy::unnecessary_wraps)]
#[inline]
pub(super) const fn crash_point(_phase: Checkpoint) -> Result<(), AuthoringError> {
    Ok(())
}

#[cfg(test)]
pub(super) fn is_simulated_crash(error: &AuthoringError) -> bool {
    matches!(error, AuthoringError::RecoveryRequired(message) if message == SIMULATED_CRASH)
}

#[cfg(not(test))]
const fn is_simulated_crash(_error: &AuthoringError) -> bool {
    false
}

/// Commits `next` where, besides Projects, Targets, receipts and history, only the metadata of
/// the Resources in `changed` differs from what is stored. No other Resource is read.
pub(super) fn commit_resource_metadata(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    changed: &[domain::identifiers::ResourceId],
) -> Result<(), AuthoringError> {
    let store = session.store()?;
    let operation_id = Uuid::new_v4().to_string();
    if changed.is_empty() {
        store.publish_authoritative_receipts(next, &operation_id)
    } else {
        store.publish_authoritative_resources(next, changed, &operation_id)
    }
    .map_err(AuthoringError::from)
}

/// Commits `next` where any Resource's metadata may differ: every Resource is verified.
pub(super) fn commit_metadata(
    session: &mut LibraryWriteSession,
    next: &LibrarySnapshot,
    origins: &RevisionOrigins,
) -> Result<(), AuthoringError> {
    let store = session.store()?;
    let operation_id = Uuid::new_v4().to_string();
    store
        .publish_authoritative_snapshot_with_origins(next, &operation_id, origins)
        .map_err(AuthoringError::from)
}

pub(super) fn read_bundle(
    data_root: &Path,
    resource: &Resource,
) -> Result<Vec<BundleContent>, AuthoringError> {
    let canonical = crate::canonical_resource_root(data_root, &resource.id)?;
    resource
        .files
        .iter()
        .map(|file| {
            let path = crate::confined_file(&canonical, &file.relative_path)?;
            Ok(BundleContent {
                relative_path: file.relative_path.clone(),
                content: crate::read_limited(&path, crate::MAX_FILE_BYTES)?,
                executable: file.executable,
                media_type: file.media_type.clone(),
            })
        })
        .collect()
}

pub(super) fn manifest_for(bundle: &[BundleContent]) -> Result<Vec<ResourceFile>, AuthoringError> {
    if bundle.is_empty() || bundle.len() > crate::MAX_BUNDLE_FILES {
        return Err(ValidationError::new(
            "Bundle file count is outside the allowed range",
            "files",
        )
        .into());
    }
    let mut total = 0_u64;
    let mut seen = HashSet::with_capacity(bundle.len());
    let mut manifest = Vec::with_capacity(bundle.len());
    for file in bundle {
        validate_relative_path(&file.relative_path)?;
        if !seen.insert(file.relative_path.clone()) {
            return Err(ValidationError::new("Bundle contains a duplicate path", "files").into());
        }
        let size = u64::try_from(file.content.len()).unwrap_or(u64::MAX);
        if size > crate::MAX_FILE_BYTES {
            return Err(
                ValidationError::new("Bundle file exceeds the size limit", "content").into(),
            );
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| ValidationError::new("Bundle size overflowed", "content"))?;
        if total > crate::MAX_BUNDLE_BYTES {
            return Err(ValidationError::new("Bundle exceeds the size limit", "content").into());
        }
        manifest.push(ResourceFile {
            relative_path: file.relative_path.clone(),
            digest: digest(&file.content),
            size,
            media_type: file.media_type.clone(),
            executable: file.executable,
        });
    }
    manifest.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    Ok(manifest)
}

pub(super) fn write_bundle_stage(
    stage: &Path,
    bundle: &[BundleContent],
) -> Result<(), AuthoringError> {
    write_bundle_stage_with_reuse(stage, bundle, None)
}

pub(super) fn write_bundle_stage_with_reuse(
    stage: &Path,
    bundle: &[BundleContent],
    mut reusable_files: Option<&mut StagedFileReuse>,
) -> Result<(), AuthoringError> {
    fs::create_dir(stage).map_err(|source| io_error("create canonical stage", stage, source))?;
    for file in bundle {
        validate_relative_path(&file.relative_path)?;
        let destination = stage.join(&file.relative_path);
        let parent = destination.parent().ok_or_else(|| {
            AuthoringError::RecoveryRequired("staged bundle path had no parent".into())
        })?;
        fs::create_dir_all(parent)
            .map_err(|source| io_error("create staged bundle directory", parent, source))?;
        let reuse_key = StagedFileKey {
            relative_path: file.relative_path.clone(),
            digest: digest(&file.content),
            executable: file.executable,
        };
        if let Some(reusable_files) = reusable_files.as_deref_mut() {
            if let Some(existing) = reusable_files.files.get(&reuse_key) {
                fs::hard_link(existing, &destination)
                    .map_err(|source| io_error("reuse staged bundle file", &destination, source))?;
            } else {
                write_new_file(&destination, &file.content, "write staged bundle file")?;
                reusable_files.files.insert(reuse_key, destination.clone());
            }
        } else {
            write_new_file(&destination, &file.content, "write staged bundle file")?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(
                &destination,
                fs::Permissions::from_mode(if file.executable { 0o755 } else { 0o644 }),
            )
            .map_err(|source| io_error("set staged bundle permissions", &destination, source))?;
        }
        // Permissions are part of the durable bundle, so submit them after chmod as well.
        File::open(&destination)
            .and_then(|file| crate::durability::sync_file(&file))
            .map_err(|source| io_error("sync staged bundle file", &destination, source))?;
    }
    crate::durability::sync_directory_tree(stage)
        .map_err(|source| io_error("sync staged bundle directories", stage, source))
}
