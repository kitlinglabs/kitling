//! Bounded, confined enumeration and opening of transcript files, with continuation paging.

use super::cursor_collector::{AGENT_TRANSCRIPTS, is_cursor_transcript};
use super::{ActivityContinuation, ActivityEvent, TranscriptFormat};
use crate::error::{HarnessError, IoContext as _, Result};
#[cfg(unix)]
use crate::filesystem::confinement::open_confined_parent;
use crate::filesystem::confinement::{validate_confined_absolute, validate_root};
use chrono::NaiveDate;
#[cfg(unix)]
use rustix::fs::{Mode, OFlags, openat};
use std::fs::{self, File};
use std::ops::ControlFlow;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug)]
pub(super) struct RolloutFilePage {
    pub(super) files: Vec<PathBuf>,
    pub(super) truncated: bool,
    pub(super) continuation: Option<ActivityContinuation>,
    pub(super) cycle_incomplete: bool,
}

pub(super) fn relative_rollout_path(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .map(ToOwned::to_owned)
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
            Some(ActivityContinuation {
                next_relative_path: relative_rollout_path(root, path)?,
                cycle_incomplete,
            })
        },
    );
    mark_continuation_incomplete(&mut continuation, cycle_incomplete);
    continuation
}

/// How much of a transcripts folder one page may take.
#[derive(Clone, Copy, Debug)]
pub struct CandidateLimits {
    pub max_files: usize,
    /// How many transcripts are looked at and folders entered. The names in a folder on the way
    /// are always read in full: only their order says where the next page starts.
    pub max_directory_entries: usize,
}

#[derive(Debug)]
pub struct CandidatePage {
    pub files: Vec<PathBuf>,
    /// Where the next page starts: a transcript, or a folder (ending in `/`) with everything in
    /// it. `None` when every folder was read.
    pub next: Option<String>,
    /// Whether a folder on the way can't be read, and what it holds was left out.
    pub unreadable: bool,
}

/// Whether `error` says that one entry, still there, can't be read by this user.
pub(super) fn is_denied(error: &HarnessError) -> bool {
    has_kind(error, std::io::ErrorKind::PermissionDenied)
}

/// Whether `error` says that an entry is gone, as one removed since it was listed is.
pub(super) fn is_gone(error: &HarnessError) -> bool {
    has_kind(error, std::io::ErrorKind::NotFound)
}

fn has_kind(error: &HarnessError, kind: std::io::ErrorKind) -> bool {
    matches!(error, HarnessError::Io { source, .. } if source.kind() == kind)
}

/// Collects transcripts below `root`, the greatest relative path first, starting at `from` (a
/// [`CandidatePage::next`]).
///
/// A transcript last modified before `since_ms` is left out: it cannot contain a newer record.
/// The dates of Codex's folders (`YYYY/MM/DD/<rollout>.jsonl`) leave nothing out: a folder has
/// the local date its sessions began, and a session resumed later is still written there.
pub fn collect_candidates(
    format: TranscriptFormat,
    root: &Path,
    limits: CandidateLimits,
    since_ms: Option<i64>,
    from: Option<&str>,
) -> Result<CandidatePage> {
    validate_root(root)?;
    let mut walk = CandidateWalk {
        format,
        root,
        from,
        modified_since: modified_cutoff(since_ms),
        max_files: limits.max_files,
        // Every page gets at least one entry further.
        remaining: limits.max_directory_entries.max(1),
        page: CandidatePage {
            files: Vec::new(),
            next: None,
            unreadable: false,
        },
    };
    // A break only says the page is full; `next` holds where.
    let _ = walk.folder("")?;
    Ok(walk.page)
}

enum Folder {
    Skip,
    Enter,
    /// Only the folder of this name inside it holds transcripts.
    EnterOnly(&'static str),
}

struct CandidateWalk<'walk> {
    format: TranscriptFormat,
    root: &'walk Path,
    from: Option<&'walk str>,
    modified_since: Option<SystemTime>,
    max_files: usize,
    remaining: usize,
    page: CandidatePage,
}

impl CandidateWalk<'_> {
    /// Walks one folder, whose path relative to the root is empty or ends in `/`.
    ///
    /// Entries are taken in the order of their relative paths as text, where a folder counts
    /// with its `/`, so `<session>/subagents/…` and its sibling `<session>.jsonl` have one order
    /// wherever a page starts.
    fn folder(&mut self, folder: &str) -> Result<ControlFlow<()>> {
        let path = self.root.join(folder);
        let mut entries = Vec::new();
        for entry in fs::read_dir(&path).at(&path)? {
            let entry = entry.at(&path)?;
            let name = entry.file_name();
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else {
                continue;
            };
            let relative = if kind.is_dir() {
                format!("{folder}{name}/")
            } else {
                format!("{folder}{name}")
            };
            let wanted = if kind.is_dir() {
                !matches!(self.enters(&relative), Folder::Skip)
            } else {
                self.is_transcript(&relative)
            };
            if wanted && !self.from.is_some_and(|from| is_before(&relative, from)) {
                entries.push(relative);
            }
        }
        entries.sort_unstable_by(|left, right| right.cmp(left));
        for relative in entries {
            // The folders an earlier page stopped in were counted there.
            if !(relative.ends_with('/')
                && self.from.is_some_and(|from| from.starts_with(&relative)))
            {
                if self.remaining == 0 {
                    self.page.next = Some(relative);
                    return Ok(ControlFlow::Break(()));
                }
                self.remaining -= 1;
            }
            if self.entry(relative)?.is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }

    /// A folder below the root that is gone or can't be read leaves the others to be read.
    fn inner_folder(&mut self, folder: &str) -> Result<ControlFlow<()>> {
        match self.folder(folder) {
            Err(error) if is_gone(&error) => Ok(ControlFlow::Continue(())),
            Err(error) if is_denied(&error) => {
                tracing::warn!(%error, "a folder of transcripts can't be read");
                self.page.unreadable = true;
                Ok(ControlFlow::Continue(()))
            }
            walked => walked,
        }
    }

    fn entry(&mut self, relative: String) -> Result<ControlFlow<()>> {
        if relative.ends_with('/') {
            return match self.enters(&relative) {
                Folder::Skip => Ok(ControlFlow::Continue(())),
                Folder::Enter => self.inner_folder(&relative),
                Folder::EnterOnly(name) => {
                    let only = format!("{relative}{name}");
                    if fs::symlink_metadata(self.root.join(&only))
                        .is_ok_and(|metadata| metadata.is_dir())
                    {
                        self.inner_folder(&format!("{only}/"))
                    } else {
                        Ok(ControlFlow::Continue(()))
                    }
                }
            };
        }
        let path = self.root.join(&relative);
        let recent = fs::symlink_metadata(&path).is_ok_and(|metadata| {
            metadata.is_file()
                && self
                    .modified_since
                    .is_none_or(|since| metadata.modified().is_ok_and(|modified| modified >= since))
        });
        if recent {
            if self.page.files.len() == self.max_files {
                self.page.next = Some(relative);
                return Ok(ControlFlow::Break(()));
            }
            self.page.files.push(path);
        }
        Ok(ControlFlow::Continue(()))
    }

    fn enters(&self, relative: &str) -> Folder {
        let parts = relative
            .trim_end_matches('/')
            .split('/')
            .collect::<Vec<_>>();
        match (self.format, parts.as_slice()) {
            (TranscriptFormat::CodexRollout, [_] | [_, _] | [_, _, _]) if is_dated(&parts) => {
                Folder::Enter
            }
            (TranscriptFormat::ClaudeCodeProjects | TranscriptFormat::PiSessions, [_])
            | (
                TranscriptFormat::CursorAgentTranscripts,
                [_, AGENT_TRANSCRIPTS, _] | [_, AGENT_TRANSCRIPTS, _, "subagents"],
            ) => Folder::Enter,
            (TranscriptFormat::ClaudeCodeProjects | TranscriptFormat::PiSessions, [_, _]) => {
                Folder::EnterOnly("subagents")
            }
            (TranscriptFormat::CursorAgentTranscripts, [_]) => Folder::EnterOnly(AGENT_TRANSCRIPTS),
            _ => Folder::Skip,
        }
    }

    fn is_transcript(&self, relative: &str) -> bool {
        let depth = relative.split('/').count();
        let in_place = match self.format {
            TranscriptFormat::CodexRollout => depth == 4,
            TranscriptFormat::ClaudeCodeProjects | TranscriptFormat::PiSessions => {
                matches!(depth, 2 | 4)
            }
            TranscriptFormat::CursorAgentTranscripts => is_cursor_transcript(relative),
        };
        in_place
            && Path::new(relative)
                .extension()
                .is_some_and(|value| value == "jsonl")
    }
}

/// Whether a page starting at `from` leaves out `relative`, a transcript or a folder ending in
/// `/`, because an earlier page took all of it.
fn is_before(relative: &str, from: &str) -> bool {
    relative > from && !(from.ends_with('/') && relative.starts_with(from))
}

/// Whether a folder's path is a year, a year and month, or a whole date.
fn is_dated(parts: &[&str]) -> bool {
    let number = |index: usize, width: usize| {
        let Some(text) = parts.get(index) else {
            return Some(1);
        };
        (text.len() == width && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u32>().ok())
            .flatten()
    };
    number(0, 4)
        .and_then(|year| i32::try_from(year).ok())
        .zip(number(1, 2).zip(number(2, 2)))
        .is_some_and(|(year, (month, day))| NaiveDate::from_ymd_opt(year, month, day).is_some())
}

fn modified_cutoff(since_ms: Option<i64>) -> Option<SystemTime> {
    since_ms
        .and_then(|since| u64::try_from(since).ok())
        .map(|since| UNIX_EPOCH + Duration::from_millis(since))
}

pub(super) fn rollout_files(
    format: TranscriptFormat,
    root: &Path,
    limits: CandidateLimits,
    since_ms: Option<i64>,
    continuation: Option<&ActivityContinuation>,
) -> Result<RolloutFilePage> {
    if let Some(continuation) = continuation {
        continuation.validate()?;
    }
    let page = collect_candidates(
        format,
        root,
        limits,
        since_ms,
        continuation.map(|continuation| continuation.next_relative_path.as_str()),
    )?;
    let cycle_incomplete =
        page.unreadable || continuation.is_some_and(ActivityContinuation::cycle_incomplete);
    Ok(RolloutFilePage {
        files: page.files,
        truncated: cycle_incomplete || page.next.is_some(),
        continuation: page.next.map(|next_relative_path| ActivityContinuation {
            next_relative_path,
            cycle_incomplete,
        }),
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
