//! Bounded, confined enumeration and opening of transcript files, with continuation paging.

use super::cursor_collector::{AGENT_TRANSCRIPTS, is_cursor_transcript};
use super::{ActivityContinuation, ActivityEvent, TranscriptFormat};
use crate::error::{HarnessError, IoContext as _, Result};
#[cfg(unix)]
use crate::filesystem::confinement::open_confined_parent;
use crate::filesystem::confinement::{validate_confined_absolute, validate_root};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
#[cfg(unix)]
use rustix::fs::{Mode, OFlags, openat};
use std::fs::{self, File};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub(super) struct RolloutFilePage {
    pub(super) files: Vec<PathBuf>,
    pub(super) truncated: bool,
    pub(super) continuation: Option<ActivityContinuation>,
    pub(super) upper_bound_relative_path: Option<String>,
    pub(super) cycle_incomplete: bool,
}

pub(super) fn relative_rollout_path(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .map(ToOwned::to_owned)
}

pub(super) fn continuation_at(
    root: &Path,
    upper_bound_relative_path: Option<&str>,
    path: &Path,
    cycle_incomplete: bool,
) -> Option<ActivityContinuation> {
    upper_bound_relative_path
        .map(ToOwned::to_owned)
        .zip(relative_rollout_path(root, path))
        .map(
            |(upper_bound_relative_path, next_relative_path)| ActivityContinuation {
                upper_bound_relative_path,
                next_relative_path,
                cycle_incomplete,
            },
        )
}

pub(super) const fn mark_continuation_incomplete(
    continuation: &mut Option<ActivityContinuation>,
    cycle_incomplete: bool,
) {
    if let Some(continuation) = continuation {
        continuation.cycle_incomplete |= cycle_incomplete;
    }
}

pub(super) fn page_continuation_from(
    root: &Path,
    page: &RolloutFilePage,
    file_index: usize,
    cycle_incomplete: bool,
) -> Option<ActivityContinuation> {
    let mut continuation = page.files.get(file_index).map_or_else(
        || page.continuation.clone(),
        |path| {
            continuation_at(
                root,
                page.upper_bound_relative_path.as_deref(),
                path,
                cycle_incomplete,
            )
        },
    );
    mark_continuation_incomplete(&mut continuation, cycle_incomplete);
    continuation
}

pub(super) fn numeric_component(path: &Path, width: usize) -> Option<u32> {
    let value = path.file_name()?.to_str()?;
    (value.len() == width && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

#[derive(Debug)]
pub(super) struct DirectoryBudget {
    remaining: usize,
    truncated: bool,
}

pub(super) fn read_dir(path: &Path, budget: &mut DirectoryBudget) -> Result<Vec<fs::DirEntry>> {
    let mut directory = fs::read_dir(path).at(path)?;
    let mut entries = Vec::new();
    loop {
        let Some(entry) = directory.next() else {
            break;
        };
        if budget.remaining == 0 {
            budget.truncated = true;
            break;
        }
        entries.push(entry.at(path)?);
        budget.remaining -= 1;
    }
    Ok(entries)
}

pub(super) fn cutoff_date(since_ms: Option<i64>) -> Option<NaiveDate> {
    since_ms
        .and_then(DateTime::<Utc>::from_timestamp_millis)
        .map(|timestamp| timestamp.date_naive())
}

pub fn collect_rollout_candidates(
    root: &Path,
    max_directory_entries: usize,
    since_ms: Option<i64>,
) -> Result<(Vec<PathBuf>, bool)> {
    validate_root(root)?;
    let cutoff = cutoff_date(since_ms);
    let mut budget = DirectoryBudget {
        remaining: max_directory_entries,
        truncated: false,
    };
    let mut files = Vec::new();
    let mut years = read_dir(root, &mut budget)?;
    years.sort_by_key(fs::DirEntry::file_name);
    years.reverse();
    for year in years {
        let year_path = year.path();
        let metadata = fs::symlink_metadata(&year_path).at(&year_path)?;
        let Some(year_number) = numeric_component(&year_path, 4) else {
            continue;
        };
        if !metadata.is_dir()
            || cutoff.is_some_and(|date| year_number < date.year().cast_unsigned())
        {
            continue;
        }
        let mut months = read_dir(&year_path, &mut budget)?;
        months.sort_by_key(fs::DirEntry::file_name);
        months.reverse();
        for month in months {
            let month_path = month.path();
            let metadata = fs::symlink_metadata(&month_path).at(&month_path)?;
            let Some(month_number) = numeric_component(&month_path, 2) else {
                continue;
            };
            if !metadata.is_dir()
                || !(1..=12).contains(&month_number)
                || cutoff.is_some_and(|date| {
                    year_number == date.year().cast_unsigned() && month_number < date.month()
                })
            {
                continue;
            }
            let mut days = read_dir(&month_path, &mut budget)?;
            days.sort_by_key(fs::DirEntry::file_name);
            days.reverse();
            for day in days {
                let day_path = day.path();
                let metadata = fs::symlink_metadata(&day_path).at(&day_path)?;
                let Some(day_number) = numeric_component(&day_path, 2) else {
                    continue;
                };
                let Some(date) = NaiveDate::from_ymd_opt(
                    i32::try_from(year_number).unwrap_or(i32::MAX),
                    month_number,
                    day_number,
                ) else {
                    continue;
                };
                if !metadata.is_dir() || cutoff.is_some_and(|cutoff| date < cutoff) {
                    continue;
                }
                let mut day_files = read_dir(&day_path, &mut budget)?;
                day_files.sort_by_key(fs::DirEntry::file_name);
                day_files.reverse();
                files.extend(day_files.into_iter().filter_map(|entry| {
                    let path = entry.path();
                    let metadata = fs::symlink_metadata(&path).ok()?;
                    let is_rollout = metadata.is_file()
                        && path.extension().and_then(|value| value.to_str()) == Some("jsonl");
                    is_rollout.then_some(path)
                }));
            }
        }
    }
    files.sort_by(|left, right| right.cmp(left));
    Ok((files, budget.truncated))
}

/// Collects Claude Code session transcripts: `<project>/<session>.jsonl` and
/// `<project>/<session>/subagents/<agent>.jsonl`, newest relative path first.
///
/// Paths carry no dates, so a transcript last modified before `since_ms` is skipped instead: it
/// cannot contain a newer record.
pub fn collect_claude_candidates(
    root: &Path,
    max_directory_entries: usize,
    since_ms: Option<i64>,
) -> Result<(Vec<PathBuf>, bool)> {
    validate_root(root)?;
    let cutoff = modified_cutoff(since_ms);
    let is_candidate =
        |path: &Path, metadata: &fs::Metadata| is_recent_jsonl(path, metadata, cutoff);
    let mut budget = DirectoryBudget {
        remaining: max_directory_entries,
        truncated: false,
    };
    let mut files = Vec::new();
    for project in read_dir(root, &mut budget)? {
        let project_path = project.path();
        let metadata = fs::symlink_metadata(&project_path).at(&project_path)?;
        if !metadata.is_dir() {
            continue;
        }
        for entry in read_dir(&project_path, &mut budget)? {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if is_candidate(&path, &metadata) {
                files.push(path);
                continue;
            }
            let subagents = path.join("subagents");
            if !metadata.is_dir()
                || !fs::symlink_metadata(&subagents).is_ok_and(|metadata| metadata.is_dir())
            {
                continue;
            }
            files.extend(
                read_dir(&subagents, &mut budget)?
                    .into_iter()
                    .map(|entry| entry.path())
                    .filter(|path| {
                        fs::symlink_metadata(path)
                            .is_ok_and(|metadata| is_candidate(path, &metadata))
                    }),
            );
        }
    }
    // Continuations compare relative paths as strings, so order by bytes rather than components:
    // `<session>/subagents/…` and its sibling `<session>.jsonl` order differently under each.
    files.sort_by(|left, right| right.as_os_str().cmp(left.as_os_str()));
    Ok((files, budget.truncated))
}

/// The modification time a transcript must reach to hold a record at or after `since_ms`.
fn modified_cutoff(since_ms: Option<i64>) -> Option<std::time::SystemTime> {
    since_ms
        .and_then(|since| u64::try_from(since).ok())
        .map(|since| std::time::UNIX_EPOCH + std::time::Duration::from_millis(since))
}

/// Whether `path` is a JSONL file last modified at or after `cutoff`.
fn is_recent_jsonl(
    path: &Path,
    metadata: &fs::Metadata,
    cutoff: Option<std::time::SystemTime>,
) -> bool {
    metadata.is_file()
        && path.extension().and_then(|value| value.to_str()) == Some("jsonl")
        && cutoff.is_none_or(|cutoff| metadata.modified().is_ok_and(|modified| modified >= cutoff))
}

/// Collects Cursor agent transcripts: `<project>/agent-transcripts/<id>/<id>.jsonl` and
/// `<project>/agent-transcripts/<id>/subagents/<agent>.jsonl`, newest relative path first.
///
/// The projects folder holds other per-project data too, so only those two layouts are read.
/// As for Claude Code, a transcript last modified before `since_ms` is skipped.
pub(super) fn collect_cursor_candidates(
    root: &Path,
    max_directory_entries: usize,
    since_ms: Option<i64>,
) -> Result<(Vec<PathBuf>, bool)> {
    validate_root(root)?;
    let cutoff = modified_cutoff(since_ms);
    let mut budget = DirectoryBudget {
        remaining: max_directory_entries,
        truncated: false,
    };
    let is_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir());
    let mut files = Vec::new();
    let push_transcript = |path: PathBuf, files: &mut Vec<PathBuf>| {
        let accepted = fs::symlink_metadata(&path)
            .is_ok_and(|metadata| is_recent_jsonl(&path, &metadata, cutoff))
            && relative_rollout_path(root, &path)
                .is_some_and(|relative| is_cursor_transcript(&relative));
        if accepted {
            files.push(path);
        }
    };
    for project in read_dir(root, &mut budget)? {
        let transcripts = project.path().join(AGENT_TRANSCRIPTS);
        if !is_dir(&project.path()) || !is_dir(&transcripts) {
            continue;
        }
        for chat in read_dir(&transcripts, &mut budget)? {
            let chat_path = chat.path();
            if !is_dir(&chat_path) {
                continue;
            }
            for entry in read_dir(&chat_path, &mut budget)? {
                let path = entry.path();
                if entry.file_name() == "subagents" && is_dir(&path) {
                    for subagent in read_dir(&path, &mut budget)? {
                        push_transcript(subagent.path(), &mut files);
                    }
                } else {
                    push_transcript(path, &mut files);
                }
            }
        }
    }
    files.sort_by(|left, right| right.as_os_str().cmp(left.as_os_str()));
    Ok((files, budget.truncated))
}

pub(super) fn rollout_files(
    format: TranscriptFormat,
    root: &Path,
    max_files: usize,
    max_directory_entries: usize,
    since_ms: Option<i64>,
    continuation: Option<&ActivityContinuation>,
) -> Result<RolloutFilePage> {
    if let Some(continuation) = continuation {
        continuation.validate()?;
    }
    let (mut files, directory_truncated) =
        format.candidates(root, max_directory_entries, since_ms)?;
    let upper_bound = continuation
        .map(|cursor| cursor.upper_bound_relative_path.clone())
        .or_else(|| {
            files
                .first()
                .and_then(|path| relative_rollout_path(root, path))
        });
    files.retain(|path| {
        let Some(relative) = relative_rollout_path(root, path) else {
            return false;
        };
        continuation.is_none_or(|cursor| {
            relative <= cursor.upper_bound_relative_path && relative <= cursor.next_relative_path
        })
    });
    let file_truncated = files.len() > max_files;
    let next_relative_path = files
        .get(max_files)
        .and_then(|path| relative_rollout_path(root, path));
    files.truncate(max_files);
    let cycle_incomplete =
        directory_truncated || continuation.is_some_and(ActivityContinuation::cycle_incomplete);
    let next = file_truncated.then(|| {
        upper_bound.clone().zip(next_relative_path).map(
            |(upper_bound_relative_path, next_relative_path)| ActivityContinuation {
                upper_bound_relative_path,
                next_relative_path,
                cycle_incomplete,
            },
        )
    });
    Ok(RolloutFilePage {
        files,
        truncated: cycle_incomplete || file_truncated,
        continuation: next.flatten(),
        upper_bound_relative_path: upper_bound,
        cycle_incomplete,
    })
}

pub(super) fn sort_events(events: &mut [ActivityEvent]) {
    events.sort_by(|left, right| {
        left.observed_at_ms
            .cmp(&right.observed_at_ms)
            .then_with(|| left.event_key.cmp(&right.event_key))
    });
}

#[cfg(unix)]
pub fn open_rollout_file(root: &Path, path: &Path, root_identity: (u64, u64)) -> Result<File> {
    validate_confined_absolute(root, path)?;
    let (parent, name) = open_confined_parent(root, path)?;
    let descriptor = openat(
        &parent,
        &name,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|error| HarnessError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::from_raw_os_error(error.raw_os_error()),
    })?;
    let file = File::from(descriptor);
    let opened = file.metadata().at(path)?;
    if !opened.is_file() {
        return Err(HarnessError::TargetShape(path.to_path_buf()));
    }
    validate_confined_absolute(root, path)?;
    let root_metadata = fs::symlink_metadata(root).at(root)?;
    if (root_metadata.dev(), root_metadata.ino()) != root_identity {
        return Err(HarnessError::TargetChanged(root.to_path_buf()));
    }
    let named = fs::symlink_metadata(path).at(path)?;
    if named.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(path.to_path_buf()));
    }
    if !named.is_file() || (named.dev(), named.ino()) != (opened.dev(), opened.ino()) {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    Ok(file)
}

#[cfg(not(unix))]
pub fn open_rollout_file(root: &Path, path: &Path, _root_identity: ()) -> Result<File> {
    validate_confined_absolute(root, path)?;
    let before = fs::symlink_metadata(path).at(path)?;
    if before.file_type().is_symlink() {
        return Err(HarnessError::SymbolicLink(path.to_path_buf()));
    }
    let file = File::open(path).at(path)?;
    let opened = file.metadata().at(path)?;
    let after = fs::symlink_metadata(path).at(path)?;
    if after.file_type().is_symlink()
        || !opened.is_file()
        || !after.is_file()
        || opened.len() != after.len()
        || opened.modified().ok() != after.modified().ok()
    {
        return Err(HarnessError::TargetChanged(path.to_path_buf()));
    }
    validate_confined_absolute(root, path)?;
    Ok(file)
}

#[cfg(unix)]
pub fn root_identity(root: &Path) -> Result<(u64, u64)> {
    let metadata = fs::symlink_metadata(root).at(root)?;
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
pub fn root_identity(root: &Path) -> Result<()> {
    validate_root(root)
}
