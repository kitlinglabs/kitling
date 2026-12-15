//! The transaction journal and recovery of interrupted authoring transactions.

use super::fs_support::{
    barrier_sync_directory, ensure_absent, io_error, read_optional_limited, reject_symlink,
    remove_empty_resource_root, remove_generated, sync_directory, write_new_file,
};
use super::validation::{validate_capsule_id, validate_internal_name, validate_resource_id};
use super::{
    AuthoringError, CANONICAL_BACKUP_DIR, CANONICAL_DIR, JOURNAL_FILE, LibraryWriteSession,
    MAX_JOURNAL_BYTES, NATIVE_CAPSULES_DIR, RESOURCES_DIR, TransactionJournal,
};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Runs recovery without otherwise changing library state.
#[cfg(test)]
pub(super) fn recover_authoring(data_root: &Path) -> Result<(), AuthoringError> {
    // Acquiring a session runs recovery.
    LibraryWriteSession::acquire(data_root).map(drop)
}

#[allow(clippy::too_many_lines)]
pub(super) fn recover_locked(session: &mut LibraryWriteSession) -> Result<(), AuthoringError> {
    let journal_path = session.data_root().join(JOURNAL_FILE);
    let Some(journal) = read_journal(&journal_path)? else {
        return Ok(());
    };
    validate_resource_id(&journal.transaction_id)?;
    let bundles = normalized_journal_bundles(&journal)?;
    let capsules = normalized_journal_capsules(&journal)?;
    let capsules_root = session.data_root().join(NATIVE_CAPSULES_DIR);
    let capsule_stage_root =
        capsules_root.join(format!(".capsules-{}.tmp", journal.transaction_id));
    let authority_operation_id = journal.authority_operation_id.as_deref().ok_or_else(|| {
        AuthoringError::RecoveryRequired(
            "authoring journal predates SQLite authority and cannot be resumed automatically"
                .into(),
        )
    })?;
    if authority_committed(session, authority_operation_id)? {
        super::bundle_transaction::crash_point(super::Checkpoint::FinalizingCommitted)?;
        let (data_root, store) = session.root_and_store()?;
        for bundle in &bundles {
            let canonical = bundle.resource_root(data_root).join(CANONICAL_DIR);
            if bundle.remove_canonical {
                if canonical.try_exists().map_err(|source| {
                    io_error("inspect removed canonical bundle", &canonical, source)
                })? {
                    return Err(AuthoringError::RecoveryRequired(format!(
                        "authority committed removal of {}, but its canonical bundle remains",
                        bundle.resource_id
                    )));
                }
                continue;
            }
            if !canonical.try_exists().map_err(|source| {
                io_error("inspect committed canonical bundle", &canonical, source)
            })? {
                return Err(AuthoringError::RecoveryRequired(format!(
                    "authority committed resource {}, but its canonical bundle is missing",
                    bundle.resource_id
                )));
            }
            let resource_id = domain::identifiers::ResourceId::try_new(bundle.resource_id.clone())?;
            let head = store.resource_head(&resource_id)?.ok_or_else(|| {
                AuthoringError::RecoveryRequired(format!(
                    "authority committed resource {}, but it has no selected revision",
                    bundle.resource_id
                ))
            })?;
            store.materialize_revision(&bundle.resource_id, head.revision_id.as_str())?;
        }
        for bundle in &bundles {
            let resource_root = bundle.resource_root(data_root);
            remove_generated(&resource_root.join(CANONICAL_BACKUP_DIR))?;
            remove_generated(&resource_root.join(&bundle.stage_name))?;
            if bundle.remove_canonical {
                remove_empty_resource_root(&resource_root, &data_root.join(RESOURCES_DIR))?;
            } else {
                sync_directory(&resource_root)?;
            }
        }
        for capsule in &capsules {
            let capsule_path = capsules_root.join(&capsule.capsule_id);
            if !capsule_path
                .try_exists()
                .map_err(|source| io_error("inspect committed capsule", &capsule_path, source))?
            {
                return Err(AuthoringError::RecoveryRequired(format!(
                    "authority committed capsule {}, but its bytes are missing",
                    capsule.capsule_id
                )));
            }
        }
        remove_generated(&capsule_stage_root)?;
        if !capsules.is_empty() {
            sync_directory(&capsules_root)?;
        }
        // The committed change is durable already; this cleanup is ordered ahead of the next
        // transaction by its journal's barrier, and a crash that loses it leaves the journal,
        // whose recovery finishes it.
        remove_generated(&journal_path)?;
        return Ok(());
    }

    let data_root = session.data_root();
    let rollback_name = format!(".canonical-{}.rollback", journal.transaction_id);
    validate_internal_name(&rollback_name)?;
    for bundle in &bundles {
        let resource_root = bundle.resource_root(data_root);
        let canonical = resource_root.join(CANONICAL_DIR);
        let backup = resource_root.join(CANONICAL_BACKUP_DIR);
        let stage = resource_root.join(&bundle.stage_name);
        let rollback_new = resource_root.join(&rollback_name);
        // A crash mid-rollback leaves the uncommitted bundle here; the authority never named it.
        remove_generated(&rollback_new)?;
        let backup_exists = backup
            .try_exists()
            .map_err(|source| io_error("inspect canonical backup", &backup, source))?;
        if backup_exists {
            if canonical
                .try_exists()
                .map_err(|source| io_error("inspect canonical bundle", &canonical, source))?
            {
                ensure_absent(&rollback_new, "rollback staging directory")?;
                fs::rename(&canonical, &rollback_new).map_err(|source| {
                    io_error("stage rolled-back canonical bundle", &canonical, source)
                })?;
                fs::rename(&backup, &canonical)
                    .map_err(|source| io_error("restore canonical bundle", &backup, source))?;
                remove_generated(&rollback_new)?;
            } else {
                fs::rename(&backup, &canonical)
                    .map_err(|source| io_error("restore canonical bundle", &backup, source))?;
            }
        } else if !bundle.had_canonical
            && canonical
                .try_exists()
                .map_err(|source| io_error("inspect new canonical bundle", &canonical, source))?
        {
            ensure_absent(&rollback_new, "rollback staging directory")?;
            fs::rename(&canonical, &rollback_new).map_err(|source| {
                io_error("stage uncommitted canonical bundle", &canonical, source)
            })?;
            remove_generated(&rollback_new)?;
        } else if bundle.had_canonical
            && !canonical.try_exists().map_err(|source| {
                io_error("inspect original canonical bundle", &canonical, source)
            })?
        {
            return Err(AuthoringError::RecoveryRequired(format!(
                "original canonical bundle for {} and its backup are both missing",
                bundle.resource_id
            )));
        }
        remove_generated(&stage)?;
        sync_directory(&resource_root)?;
    }
    for capsule in &capsules {
        if !capsule.had_capsule {
            remove_generated(&capsules_root.join(&capsule.capsule_id))?;
        }
    }
    remove_generated(&capsule_stage_root)?;
    // A crash before staging may leave no capsule directory at all: nothing to sync then.
    if !capsules.is_empty()
        && capsules_root
            .try_exists()
            .map_err(|source| io_error("inspect capsules", &capsules_root, source))?
    {
        sync_directory(&capsules_root)?;
    }
    // Restored bundles must be durable before recovery instructions can disappear.
    barrier_sync_directory(data_root)?;
    remove_generated(&journal_path)?;
    barrier_sync_directory(data_root)?;
    Ok(())
}

/// Whether the `SQLite` authority's last publication is `operation_id`: the one fact that decides
/// between finishing a transaction and rolling it back.
pub(super) fn authority_committed(
    session: &mut LibraryWriteSession,
    operation_id: &str,
) -> Result<bool, AuthoringError> {
    let Some(store) = session.existing_store()? else {
        return Ok(false);
    };
    Ok(store.authoritative_operation_id()?.as_deref() == Some(operation_id))
}

struct NormalizedJournalBundle {
    resource_id: String,
    stage_name: String,
    had_canonical: bool,
    remove_canonical: bool,
}

struct NormalizedJournalCapsule {
    capsule_id: String,
    had_capsule: bool,
}

impl NormalizedJournalBundle {
    pub(super) fn resource_root(&self, data_root: &Path) -> PathBuf {
        data_root.join(RESOURCES_DIR).join(&self.resource_id)
    }
}

fn normalized_journal_bundles(
    journal: &TransactionJournal,
) -> Result<Vec<NormalizedJournalBundle>, AuthoringError> {
    if !journal.bundles.is_empty() {
        if journal.resource_id.is_some()
            || journal.stage_name.is_some()
            || journal.had_canonical.is_some()
        {
            return Err(AuthoringError::RecoveryRequired(
                "authoring journal mixes batch and single-resource bundle state".into(),
            ));
        }
        let stage_name = format!(".canonical-{}.tmp", journal.transaction_id);
        validate_internal_name(&stage_name)?;
        let mut seen = HashSet::with_capacity(journal.bundles.len());
        return journal
            .bundles
            .iter()
            .map(|bundle| {
                let resource_id = validate_resource_id(&bundle.resource_id)?;
                if !seen.insert(resource_id.clone()) {
                    return Err(AuthoringError::RecoveryRequired(format!(
                        "authoring journal contains duplicate resource {resource_id}"
                    )));
                }
                Ok(NormalizedJournalBundle {
                    resource_id: resource_id.to_string(),
                    stage_name: stage_name.clone(),
                    had_canonical: bundle.had_canonical,
                    remove_canonical: bundle.remove_canonical,
                })
            })
            .collect();
    }

    let (Some(resource_id), Some(stage_name), Some(had_canonical)) = (
        journal.resource_id.as_deref(),
        journal.stage_name.as_deref(),
        journal.had_canonical,
    ) else {
        if journal.bundles.is_empty()
            && journal.resource_id.is_none()
            && journal.stage_name.is_none()
            && journal.had_canonical.is_none()
        {
            return Ok(Vec::new());
        }
        return Err(AuthoringError::RecoveryRequired(
            "authoring journal contains no complete bundle state".into(),
        ));
    };
    let resource_id = validate_resource_id(resource_id)?;
    validate_internal_name(stage_name)?;
    Ok(vec![NormalizedJournalBundle {
        resource_id: resource_id.to_string(),
        stage_name: stage_name.to_owned(),
        had_canonical,
        remove_canonical: false,
    }])
}

fn normalized_journal_capsules(
    journal: &TransactionJournal,
) -> Result<Vec<NormalizedJournalCapsule>, AuthoringError> {
    let mut seen = HashSet::with_capacity(journal.capsules.len());
    journal
        .capsules
        .iter()
        .map(|capsule| {
            validate_capsule_id(&capsule.capsule_id)?;
            if !seen.insert(capsule.capsule_id.clone()) {
                return Err(AuthoringError::RecoveryRequired(format!(
                    "authoring journal contains duplicate capsule {}",
                    capsule.capsule_id
                )));
            }
            Ok(NormalizedJournalCapsule {
                capsule_id: capsule.capsule_id.clone(),
                had_capsule: capsule.had_capsule,
            })
        })
        .collect()
}

pub(super) fn write_journal(
    data_root: &Path,
    journal: &TransactionJournal,
) -> Result<(), AuthoringError> {
    /// Builds before Phase 3 require a `phase` field, though they never act on it: a fixed valid
    /// value keeps a journal readable after a downgrade. Recovery here ignores it on read.
    #[derive(serde::Serialize)]
    struct Written<'a> {
        #[serde(flatten)]
        journal: &'a TransactionJournal,
        phase: &'static str,
    }
    let path = data_root.join(JOURNAL_FILE);
    reject_symlink(&path)?;
    let temporary = data_root.join(format!(".{JOURNAL_FILE}.{}.tmp", journal.transaction_id));
    remove_generated(&temporary)?;
    let written = Written {
        journal,
        phase: "preparing",
    };
    let bytes = serde_json::to_vec(&written).map_err(|source| AuthoringError::JournalDecode {
        path: path.clone(),
        source,
    })?;
    write_new_file(&temporary, &bytes, "write authoring journal")?;
    // The journal is ordered on the drive by the staged barrier that follows the staging, before
    // anything destructive; a crash ahead of it leaves only staged files, which maintenance
    // sweeps (`sweep_abandoned_stages`).
    fs::rename(&temporary, &path)
        .map_err(|source| io_error("commit authoring journal", &temporary, source))
}

fn read_journal(path: &Path) -> Result<Option<TransactionJournal>, AuthoringError> {
    reject_symlink(path)?;
    let Some(bytes) = read_optional_limited(path, MAX_JOURNAL_BYTES)? else {
        return Ok(None);
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| AuthoringError::JournalDecode {
            path: path.to_path_buf(),
            source,
        })
}

/// Removes what an authoring transaction staged before a crash that came ahead of its journal
/// reaching the drive: a stage folder (`.canonical-<id>.tmp`) inside a Resource's folder, a
/// Resource folder left holding nothing else, a capsule stage (`.capsules-<id>.tmp`), and an
/// unrenamed journal (`.<journal>.<id>.tmp`). A journal that did reach the drive is recovered
/// when the session is acquired, so with none present nothing staged belongs to a live
/// transaction; the caller holds the session.
pub(super) fn sweep_abandoned_stages(session: &LibraryWriteSession) -> Result<(), AuthoringError> {
    let data_root = session.data_root();
    if data_root
        .join(JOURNAL_FILE)
        .try_exists()
        .map_err(|source| io_error("inspect authoring journal", data_root, source))?
    {
        return Ok(());
    }
    let staged = |name: &str, prefix: &str| {
        name.starts_with(prefix) && Path::new(name).extension().is_some_and(|ext| ext == "tmp")
    };
    let entries = |folder: &Path| -> Result<Vec<(String, PathBuf, bool)>, AuthoringError> {
        match fs::read_dir(folder) {
            Ok(read) => read
                .map(|entry| {
                    let entry =
                        entry.map_err(|source| io_error("list library folder", folder, source))?;
                    let kind = entry
                        .file_type()
                        .map_err(|source| io_error("list library folder", folder, source))?;
                    Ok((
                        entry.file_name().to_string_lossy().into_owned(),
                        entry.path(),
                        kind.is_dir(),
                    ))
                })
                .collect(),
            Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(source) => Err(io_error("list library folder", folder, source)),
        }
    };
    let journal_temporary = format!(".{JOURNAL_FILE}.");
    for (name, path, _) in entries(data_root)? {
        if staged(&name, &journal_temporary) {
            remove_generated(&path)?;
        }
    }
    for (name, path, _) in entries(&data_root.join(NATIVE_CAPSULES_DIR))? {
        if staged(&name, ".capsules-") {
            remove_generated(&path)?;
        }
    }
    let resources_root = data_root.join(RESOURCES_DIR);
    for (_, resource_root, is_dir) in entries(&resources_root)? {
        if !is_dir {
            continue;
        }
        let mut removed = false;
        for (name, path, _) in entries(&resource_root)? {
            if staged(&name, ".canonical-") {
                remove_generated(&path)?;
                removed = true;
            }
        }
        if removed {
            remove_empty_resource_root(&resource_root, &resources_root)?;
        }
    }
    Ok(())
}
