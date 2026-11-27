//! Transaction journals and sidecars: naming, parsing, validation, and inspection.

use super::artifact_files::{reject_non_files, write_new_file};
use super::atomic_replace::{crash, discard_tree, finish_discard, remap_entries};
use super::confinement::{
    confined_exchange, confined_rename, confined_unlink, metadata_if_present, sync_parent,
    validate_confined_absolute, validate_existing_ancestors,
};
use super::inspection::{InspectBudget, check_depth, list_confined_directory, read_confined_file};
use super::{
    JournalInspection, JournalObservation, JournalPhase, JournalRecoveryPlan, MAX_JOURNAL_BYTES,
    inspect_artifact,
};
use crate::catalog::TargetArtifactFile;
use crate::error::IoContext;
use crate::error::{HarnessError, Result};
use crate::fingerprint::target_fingerprint;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
pub(super) struct Journal {
    pub(super) artifact_name: String,
    pub(super) stage_name: String,
    pub(super) backup_name: String,
    pub(super) had_current: bool,
    pub(super) directory: bool,
    /// A hint only: recovery reads the layout on disk and uses this solely to choose between
    /// restoring and finalizing when both trees are whole.
    pub(super) phase: JournalPhase,
    /// What the transaction replaces and writes.
    pub(super) fingerprints: JournalFingerprints,
}

/// Target fingerprints of the two trees, remapped to the artifact path, so recovery can tell the
/// previous tree from the new one wherever each one sits.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
pub(super) struct JournalFingerprints {
    pub(super) previous: String,
    pub(super) desired: String,
}

pub(super) struct Sidecars {
    pub(super) parent: PathBuf,
    pub(super) artifact: PathBuf,
    pub(super) stage: PathBuf,
    pub(super) backup: PathBuf,
    pub(super) journal: PathBuf,
    /// Where an identified tree is moved before it is deleted, so a crash mid-delete leaves a
    /// name that can only hold this transaction's garbage.
    pub(super) discard: PathBuf,
}

pub(super) fn sidecars(artifact: &Path, id: Uuid) -> Result<Sidecars> {
    let parent = artifact
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(artifact.to_path_buf()))?
        .to_path_buf();
    let name = artifact
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| HarnessError::TargetShape(artifact.to_path_buf()))?;
    Ok(Sidecars {
        parent: parent.clone(),
        artifact: artifact.to_path_buf(),
        stage: parent.join(format!(".{name}.kitling-{id}.stage")),
        backup: parent.join(format!(".{name}.kitling-{id}.backup")),
        journal: parent.join(format!(".{name}.kitling-{id}.journal.json")),
        discard: parent.join(format!(".{name}.kitling-{id}.discard")),
    })
}

pub(crate) fn is_transaction_sidecar(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some((artifact, transaction)) = name
        .strip_prefix('.')
        .and_then(|name| name.rsplit_once(".kitling-"))
    else {
        return false;
    };
    let Some((id, suffix)) = transaction.split_once('.') else {
        return false;
    };
    if artifact.is_empty() || Uuid::parse_str(id).is_err() {
        return false;
    }
    // `remove` and `alias` are the quarantine names a removal renames the artifact to first;
    // `discard` holds a transaction's identified garbage while it is deleted.
    matches!(
        suffix,
        "stage" | "backup" | "journal.json" | "discard" | "remove" | "alias"
    ) || suffix
        .strip_prefix("journal.")
        .and_then(|suffix| suffix.strip_suffix(".tmp"))
        .is_some_and(|id| Uuid::parse_str(id).is_ok())
}

pub(super) fn journal_for(
    sidecars: &Sidecars,
    had_current: bool,
    directory: bool,
    phase: JournalPhase,
    fingerprints: (&str, &str),
) -> Result<Journal> {
    let name = |path: &Path| {
        path.file_name()
            .and_then(|value| value.to_str())
            .map(ToOwned::to_owned)
            .ok_or_else(|| HarnessError::InvalidJournal(path.to_path_buf()))
    };
    Ok(Journal {
        artifact_name: name(&sidecars.artifact)?,
        stage_name: name(&sidecars.stage)?,
        backup_name: name(&sidecars.backup)?,
        had_current,
        directory,
        phase,
        fingerprints: JournalFingerprints {
            previous: fingerprints.0.to_owned(),
            desired: fingerprints.1.to_owned(),
        },
    })
}

pub(super) fn write_journal(
    root: &Path,
    path: &Path,
    journal: &Journal,
    create: bool,
) -> Result<()> {
    let bytes = serde_json::to_vec(journal)?;
    let temporary = path.with_extension(format!("{}.tmp", Uuid::new_v4()));
    // `sync_all` issues `F_FULLFSYNC` on Apple platforms; the rename below then fsyncs the parent.
    write_new_file(
        root,
        &temporary,
        &TargetArtifactFile {
            relative_path: String::new(),
            target_relative_path: String::new(),
            content: bytes,
            executable: false,
            media_type: "application/json".to_owned(),
        },
        Some(0o600),
    )?;
    if create && metadata_if_present(path)?.is_some() {
        return Err(HarnessError::TransactionSidecarExists(path.to_path_buf()));
    }
    confined_rename(root, &temporary, path)
}

pub(super) fn invalid_journal(path: &Path) -> HarnessError {
    HarnessError::InvalidJournal(path.to_path_buf())
}

pub(super) fn is_single_normal_component(value: &str) -> bool {
    let path = Path::new(value);
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

pub(super) fn journal_sidecar_name<'a>(sidecar: &'a Path, journal_path: &Path) -> Result<&'a str> {
    sidecar
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| invalid_journal(journal_path))
}

pub(super) fn parse_journal_filename(path: &Path) -> Result<Sidecars> {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| invalid_journal(path))?;
    let identity = file_name
        .strip_prefix('.')
        .and_then(|value| value.strip_suffix(".journal.json"))
        .ok_or_else(|| invalid_journal(path))?;
    let (artifact_name, transaction_id) = identity
        .rsplit_once(".kitling-")
        .ok_or_else(|| invalid_journal(path))?;
    if artifact_name.is_empty()
        || artifact_name.contains('\0')
        || artifact_name.contains('\\')
        || !is_single_normal_component(artifact_name)
    {
        return Err(invalid_journal(path));
    }
    let transaction_id = Uuid::parse_str(transaction_id).map_err(|_| invalid_journal(path))?;
    if file_name != format!(".{artifact_name}.kitling-{transaction_id}.journal.json") {
        return Err(invalid_journal(path));
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid_journal(path))?
        .to_path_buf();
    Ok(Sidecars {
        artifact: parent.join(artifact_name),
        stage: parent.join(format!(".{artifact_name}.kitling-{transaction_id}.stage")),
        backup: parent.join(format!(".{artifact_name}.kitling-{transaction_id}.backup")),
        journal: path.to_path_buf(),
        discard: parent.join(format!(".{artifact_name}.kitling-{transaction_id}.discard")),
        parent,
    })
}

pub(super) fn parse_journal(path: &Path) -> Result<(Journal, Sidecars)> {
    let sidecars = parse_journal_filename(path)?;
    let Some(metadata) = metadata_if_present(path)? else {
        return Err(invalid_journal(path));
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(invalid_journal(path));
    }
    let bytes = read_confined_file(&sidecars.parent, path, &metadata, MAX_JOURNAL_BYTES)?;
    let journal: Journal = serde_json::from_slice(&bytes).map_err(|_| invalid_journal(path))?;
    if journal.artifact_name != journal_sidecar_name(&sidecars.artifact, path)?
        || journal.stage_name != journal_sidecar_name(&sidecars.stage, path)?
        || journal.backup_name != journal_sidecar_name(&sidecars.backup, path)?
    {
        return Err(invalid_journal(path));
    }
    Ok((journal, sidecars))
}

pub(super) fn validate_recovery_tree(
    path: &Path,
    directory: bool,
    journal_path: &Path,
) -> Result<()> {
    let Some(metadata) = metadata_if_present(path)? else {
        return Err(invalid_journal(journal_path));
    };
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(invalid_journal(journal_path));
    }
    if !directory {
        return Ok(());
    }

    let root = path.parent().ok_or_else(|| invalid_journal(journal_path))?;
    let mut budget = InspectBudget::default();
    let mut pending = vec![(path.to_path_buf(), metadata, 0_usize)];
    while let Some((directory, directory_metadata, depth)) = pending.pop() {
        check_depth(&directory, depth)?;
        for child in list_confined_directory(root, &directory, &directory_metadata)? {
            budget.visit()?;
            let child_path = directory.join(child);
            let metadata = fs::symlink_metadata(&child_path).at(&child_path)?;
            if metadata.file_type().is_symlink() {
                return Err(invalid_journal(journal_path));
            }
            if metadata.is_dir() {
                pending.push((child_path, metadata, depth + 1));
            } else if !metadata.is_file() {
                return Err(invalid_journal(journal_path));
            }
        }
    }
    Ok(())
}

pub(crate) fn journal_paths(artifact: &Path) -> Result<Vec<PathBuf>> {
    let parent = artifact
        .parent()
        .ok_or_else(|| HarnessError::TargetShape(artifact.to_path_buf()))?;
    let metadata = fs::symlink_metadata(parent).at(parent)?;
    if metadata.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(parent.to_path_buf()));
    }
    if !metadata.is_dir() {
        return Err(HarnessError::NonDirectoryAncestor(parent.to_path_buf()));
    }
    let artifact_name = artifact
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| HarnessError::TargetShape(artifact.to_path_buf()))?;
    let prefix = format!(".{artifact_name}.kitling-");
    let suffix = ".journal.json";
    let entries = fs::read_dir(parent)
        .at(parent)?
        .collect::<std::io::Result<Vec<_>>>()
        .at(parent)?;
    let mut journals = entries
        .into_iter()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            (name.starts_with(&prefix) && name.ends_with(suffix)).then(|| entry.path())
        })
        .collect::<Vec<_>>();
    journals.sort();
    Ok(journals)
}

pub(super) fn sidecar_fingerprint(
    sidecars: &Sidecars,
    sidecar: &Path,
    artifact: &Path,
) -> Result<String> {
    let entries = inspect_artifact(&sidecars.parent, sidecar)?;
    reject_non_files(&entries)?;
    let remapped = remap_entries(&entries, sidecar, artifact)?;
    Ok(target_fingerprint(&remapped))
}

/// What one of the three transaction names holds, judged by its content.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Content {
    Absent,
    Previous,
    New,
    Unknown,
}

/// The one safe way out of an interrupted transaction's layout.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Recovery {
    /// Put the previous artifact (or its absence) back and discard every other copy.
    Restore,
    /// The new artifact is committed in place; discard the previous copy.
    Finalize,
    /// A tree can't be identified, or the previous one is gone before commit. Touch nothing.
    /// `invalid` marks a tree of the wrong shape, a link, or a special file.
    Review { invalid: bool },
}

/// The layout of one interrupted transaction as read from disk. Every recovery path, read-only or
/// not, acts on this and nothing else.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Layout {
    pub(super) artifact: Content,
    pub(super) stage: Content,
    pub(super) backup: Content,
    pub(super) had_current: bool,
    pub(super) recovery: Recovery,
}

impl Layout {
    pub(super) const fn plan(self) -> JournalRecoveryPlan {
        match self.recovery {
            Recovery::Restore
                if self.had_current && !matches!(self.artifact, Content::Previous) =>
            {
                JournalRecoveryPlan::RestorePrevious
            }
            Recovery::Restore => JournalRecoveryPlan::CleanupStaged,
            Recovery::Finalize => JournalRecoveryPlan::FinalizeCommitted,
            Recovery::Review { .. } => JournalRecoveryPlan::Review,
        }
    }
}

/// Reads which tree each name holds and decides the one way out.
///
/// Trees are identified by the journal's fingerprints; reviewed ones a caller supplies must agree
/// with them.
pub(super) fn classify(
    journal: &Journal,
    sidecars: &Sidecars,
    journal_path: &Path,
    reviewed: Option<(&str, &str)>,
) -> Result<Layout> {
    let review = |invalid| Layout {
        artifact: Content::Unknown,
        stage: Content::Unknown,
        backup: Content::Unknown,
        had_current: journal.had_current,
        recovery: Recovery::Review { invalid },
    };
    let artifact_exists = metadata_if_present(&sidecars.artifact)?.is_some();
    let stage_exists = metadata_if_present(&sidecars.stage)?.is_some();
    let backup_exists = metadata_if_present(&sidecars.backup)?.is_some();
    for (path, exists) in [
        (&sidecars.artifact, artifact_exists),
        (&sidecars.stage, stage_exists),
        (&sidecars.backup, backup_exists),
    ] {
        if exists {
            match validate_recovery_tree(path, journal.directory, journal_path) {
                Ok(()) => {}
                Err(HarnessError::InvalidJournal(_)) => return Ok(review(true)),
                Err(error) => return Err(error),
            }
        }
    }

    let (previous, desired) = (
        journal.fingerprints.previous.as_str(),
        journal.fingerprints.desired.as_str(),
    );
    if reviewed.is_some_and(|reviewed| reviewed != (previous, desired)) {
        return Ok(review(false));
    }
    let identify = |path: &Path, exists: bool| -> Result<Content> {
        if !exists {
            return Ok(Content::Absent);
        }
        let fingerprint = sidecar_fingerprint(sidecars, path, &sidecars.artifact)?;
        let is_previous = journal.had_current && fingerprint == previous;
        let is_new = fingerprint == desired;
        // When the two trees are byte-identical either reading is safe; the phase picks one.
        Ok(match (is_previous, is_new) {
            (true, true) if journal.phase == JournalPhase::Committed => Content::New,
            (true, _) => Content::Previous,
            (false, true) => Content::New,
            (false, false) => Content::Unknown,
        })
    };
    let artifact = identify(&sidecars.artifact, artifact_exists)?;
    let stage = identify(&sidecars.stage, stage_exists)?;
    let backup = identify(&sidecars.backup, backup_exists)?;

    let positions = [artifact, stage, backup];
    let recovery = if positions.contains(&Content::Unknown) {
        Recovery::Review { invalid: false }
    } else if journal.phase == JournalPhase::Committed {
        // A committed replacement is durable: finish it, or leave it, but never undo it.
        if artifact == Content::New {
            Recovery::Finalize
        } else {
            Recovery::Review { invalid: false }
        }
    } else if !journal.had_current || positions.contains(&Content::Previous) {
        Recovery::Restore
    } else {
        Recovery::Review { invalid: false }
    };
    Ok(Layout {
        artifact,
        stage,
        backup,
        had_current: journal.had_current,
        recovery,
    })
}

/// Carries out a layout's recovery. Every tree removed was identified by `classify`; a previous
/// tree is only ever renamed back, never deleted, unless the transaction committed.
pub(super) fn recover_layout(
    root: &Path,
    journal: &Journal,
    sidecars: &Sidecars,
    journal_path: &Path,
    layout: Layout,
) -> Result<()> {
    if let Recovery::Review { .. } = layout.recovery {
        return Err(invalid_journal(journal_path));
    }
    finish_discard(root, sidecars)?;
    if layout.recovery == Recovery::Restore {
        let source = if layout.backup == Content::Previous {
            Some(&sidecars.backup)
        } else if layout.stage == Content::Previous {
            Some(&sidecars.stage)
        } else {
            None
        };
        match (layout.artifact, source) {
            (Content::Previous, _) => {}
            (_, Some(source)) => {
                put_back(root, source, sidecars, layout.artifact, journal.directory)?;
            }
            (Content::New, None) => discard_tree(root, sidecars, &sidecars.artifact)?,
            _ => {}
        }
    }
    for path in [&sidecars.stage, &sidecars.backup] {
        if metadata_if_present(path)?.is_some() {
            discard_tree(root, sidecars, path)?;
        }
    }
    confined_unlink(root, journal_path, false)?;
    sync_parent(root, journal_path)
}

/// Moves the previous tree back to the artifact name. A new directory in the way is exchanged
/// out where the filesystem can swap, or else moved to the discard name first, so the new tree is
/// only deleted once the previous one is back.
fn put_back(
    root: &Path,
    source: &Path,
    sidecars: &Sidecars,
    artifact: Content,
    directory: bool,
) -> Result<()> {
    if artifact == Content::New && directory {
        // Tests simulate a filesystem without exchange, where recovery must use the fallback.
        if !crash::exchange_disabled() && confined_exchange(root, source, &sidecars.artifact)? {
            return Ok(());
        }
        confined_rename(root, &sidecars.artifact, &sidecars.discard)?;
        crash::point("put-back-aside");
    }
    // A file rename replaces the new file atomically.
    confined_rename(root, source, &sidecars.artifact)?;
    finish_discard(root, sidecars)
}

/// What sits beside an artifact: no journal, one that can't be acted on, or one read and
/// classified.
enum Found {
    Nothing,
    Unusable(JournalInspection),
    Open(Box<OpenTransaction>),
}

struct OpenTransaction {
    journal: Journal,
    sidecars: Sidecars,
    journal_path: PathBuf,
    layout: Layout,
}

const fn unusable(observation: JournalObservation) -> Found {
    Found::Unusable(JournalInspection {
        observation,
        phase: None,
        plan: JournalRecoveryPlan::Review,
    })
}

fn find_transaction(root: &Path, artifact: &Path, reviewed: (&str, &str)) -> Result<Found> {
    validate_existing_ancestors(root, artifact)?;
    let journals = journal_paths(artifact)?;
    let Some(journal_path) = journals.first() else {
        return Ok(Found::Nothing);
    };
    if journals.len() > 1 {
        return Ok(unusable(JournalObservation::Ambiguous));
    }
    let (journal, sidecars) = match parse_journal(journal_path) {
        Ok(value) => value,
        Err(HarnessError::InvalidJournal(_)) => return Ok(unusable(JournalObservation::Invalid)),
        Err(error) => return Err(error),
    };
    for path in [&sidecars.artifact, &sidecars.stage, &sidecars.backup] {
        validate_confined_absolute(root, path)?;
        validate_existing_ancestors(root, path)?;
    }
    let layout = classify(&journal, &sidecars, journal_path, Some(reviewed))?;
    Ok(Found::Open(Box::new(OpenTransaction {
        journal,
        sidecars,
        journal_path: journal_path.clone(),
        layout,
    })))
}

/// Inspects a native transaction journal without changing the target or sidecars.
///
/// The fingerprints are the reviewed pre-transaction target and the rendered desired target. They
/// must agree with the ones the journal recorded, if any, and identify which tree each sidecar
/// holds.
pub(crate) fn inspect_transaction(
    root: &Path,
    artifact: &Path,
    expected_current_fingerprint: &str,
    expected_desired_fingerprint: &str,
) -> Result<JournalInspection> {
    let reviewed = (expected_current_fingerprint, expected_desired_fingerprint);
    Ok(match find_transaction(root, artifact, reviewed)? {
        Found::Nothing => JournalInspection {
            observation: JournalObservation::None,
            phase: None,
            plan: JournalRecoveryPlan::None,
        },
        Found::Unusable(inspection) => inspection,
        Found::Open(open) => JournalInspection {
            observation: if open.layout.recovery == (Recovery::Review { invalid: true }) {
                JournalObservation::Invalid
            } else {
                match open.journal.phase {
                    JournalPhase::Staged => JournalObservation::Staged,
                    JournalPhase::BackedUp => JournalObservation::BackedUp,
                    JournalPhase::Committed => JournalObservation::Committed,
                }
            },
            phase: Some(open.journal.phase),
            plan: open.layout.plan(),
        },
    })
}

/// Carries out the plan [`inspect_transaction`] gave, after reading the layout again.
pub(crate) fn resolve_inspected_transaction(
    root: &Path,
    artifact: &Path,
    reviewed: (&str, &str),
    requested_plan: JournalRecoveryPlan,
) -> Result<()> {
    match find_transaction(root, artifact, reviewed)? {
        Found::Nothing => Ok(()),
        Found::Unusable(inspection) if inspection.observation == JournalObservation::Ambiguous => {
            Err(HarnessError::TransactionSidecarExists(
                artifact.to_path_buf(),
            ))
        }
        Found::Unusable(_) => Err(HarnessError::InvalidJournal(artifact.to_path_buf())),
        Found::Open(open) => {
            if open.layout.plan() != requested_plan {
                return Err(HarnessError::TargetChanged(artifact.to_path_buf()));
            }
            recover_layout(
                root,
                &open.journal,
                &open.sidecars,
                &open.journal_path,
                open.layout,
            )
        }
    }
}
