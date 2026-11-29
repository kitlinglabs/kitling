//! Bounded, metadata-only activity observations for native harnesses.
//!
//! Three transcript formats are supported (see [`TranscriptFormat`]). For Codex rollouts, a
//! same-turn skill link and injected skill block are confirmed evidence, and a completed `exec`
//! call containing an exact registered native Resource path is inferred evidence. Claude Code
//! session evidence is described in `claude_collector`, Cursor's in `cursor_collector`. Raw
//! record content never leaves this
//! adapter.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use engine::insights::activity::ActivityConfidence;

use crate::error::{HarnessError, IoContext as _, Result};
use crate::filesystem::confinement::validate_confined_absolute;
use crate::filesystem::inspection::file_identity;

pub mod claude_collector;
mod cursor_collector;
mod event_collector;
pub mod opencode_database;
pub mod path_matcher;
mod pi_collector;
pub mod rollout_files;

use claude_collector::{CLAUDE_SESSION_DEPTH, ClaudeSessionCollector};
use cursor_collector::{CursorTranscriptCollector, is_cursor_transcript, transcript_date_ms};
use event_collector::{
    CodexRolloutCollector, EventSink, FileEventOutcome, SessionStart, append_file_events,
};
use path_matcher::{ActivityPathMatcher, NameMatcher};
use pi_collector::PiSessionCollector;
use rollout_files::{
    collect_claude_candidates, collect_cursor_candidates, collect_rollout_candidates,
    mark_continuation_incomplete, open_rollout_file, page_continuation_from, relative_rollout_path,
    rollout_files, root_identity, sort_events,
};

/// Native transcript format read by an activity scan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptFormat {
    /// Codex rollout JSONL below date-partitioned `YYYY/MM/DD` directories.
    CodexRollout,
    /// Claude Code session JSONL below per-project directories, including subagent transcripts.
    ClaudeCodeProjects,
    /// Cursor agent transcript JSONL below `<project>/agent-transcripts/`, including subagent
    /// transcripts. Records carry no timestamps; each transcript is dated by its file.
    CursorAgentTranscripts,
    /// Pi session JSONL below per-working-directory folders (`<cwd folder>/<session>.jsonl`).
    PiSessions,
}

/// What each format's transcripts hold and where they lie: the one place a format's behaviour
/// is decided, so a new harness format is one variant here.
impl TranscriptFormat {
    /// Whether `relative`, a path below the sessions root, is one of this format's transcripts.
    #[must_use]
    pub(crate) fn accepts_path(self, relative: &Path) -> bool {
        let text = relative.to_str();
        !relative.is_absolute()
            && relative
                .extension()
                .and_then(|extension| extension.to_str())
                == Some("jsonl")
            && match self {
                Self::CodexRollout | Self::ClaudeCodeProjects => true,
                // Cursor's projects folder holds other data; only its transcripts are read.
                Self::CursorAgentTranscripts => text.is_some_and(is_cursor_transcript),
                Self::PiSessions => text.is_some_and(pi_collector::is_pi_session),
            }
    }

    /// Whether a transcript records one top-level session: every Codex rollout, a Claude Code
    /// `<project>/<session>.jsonl`, a Pi `<cwd folder>/<session>.jsonl`, and a Cursor
    /// `<project>/agent-transcripts/<id>/<id>.jsonl` (never a subagent's transcript).
    #[must_use]
    pub(crate) fn is_session_transcript(self, relative_path: &str) -> bool {
        match self {
            Self::CodexRollout => true,
            Self::ClaudeCodeProjects => {
                Path::new(relative_path).components().count() == CLAUDE_SESSION_DEPTH
            }
            Self::CursorAgentTranscripts => cursor_collector::is_cursor_session(relative_path),
            Self::PiSessions => pi_collector::is_pi_session(relative_path),
        }
    }

    /// This format's transcripts below `root` modified since `since_ms`, newest first, and
    /// whether the directory-entry budget cut the listing short.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` is not a readable folder.
    pub(crate) fn candidates(
        self,
        root: &Path,
        max_directory_entries: usize,
        since_ms: Option<i64>,
    ) -> Result<(Vec<PathBuf>, bool)> {
        match self {
            Self::CodexRollout => collect_rollout_candidates(root, max_directory_entries, since_ms),
            // Pi's `<cwd folder>/<session>.jsonl` is Claude Code's layout; Pi writes no subagent
            // folders.
            Self::ClaudeCodeProjects | Self::PiSessions => {
                collect_claude_candidates(root, max_directory_entries, since_ms)
            }
            Self::CursorAgentTranscripts => {
                collect_cursor_candidates(root, max_directory_entries, since_ms)
            }
        }
    }

    /// The version of the rules that read this format's transcripts. A Library whose checkpoint
    /// records an older version reads the history again and drops what the older rules
    /// recorded, so a rule that changes how loads are keyed never counts a load twice. Claude
    /// Code 3: `Skill` tool calls count, keyed with their `Base directory` record.
    #[must_use]
    pub const fn observer_version(self) -> u32 {
        match self {
            Self::ClaudeCodeProjects => 3,
            Self::CodexRollout | Self::CursorAgentTranscripts | Self::PiSessions => 2,
        }
    }

    /// Whether the transcripts record which Skills each session offered, so a Skill's sessions
    /// are counted from those lists rather than inferred.
    #[must_use]
    pub const fn records_offered_skills(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects | Self::CodexRollout)
    }

    /// Whether each load carries the time it happened. Cursor's records have no times, so its
    /// loads are dated by their transcript file.
    #[must_use]
    pub const fn times_loads(self) -> bool {
        !matches!(self, Self::CursorAgentTranscripts)
    }

    /// Whether the transcripts name the Resources they use: Agents invoked by name and Skills
    /// listed by name, so those are matched by name as well as by path.
    #[must_use]
    pub(crate) const fn names_resources(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects)
    }

    /// Whether a transcript's opening records name the folder its session worked in (`"cwd"`).
    #[must_use]
    pub(crate) const fn records_working_folder(self) -> bool {
        !matches!(self, Self::CursorAgentTranscripts)
    }

    /// Whether transcripts are grouped in one folder per working folder, so the newest
    /// transcript of each folder speaks for all of them.
    #[must_use]
    pub(crate) const fn groups_sessions_by_folder(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects | Self::PiSessions)
    }
}

/// Default maximum number of transcript files inspected by one scan.
pub const DEFAULT_ACTIVITY_MAX_FILES: usize = 128;
/// Default maximum number of bytes read by one scan.
pub const DEFAULT_ACTIVITY_MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
/// Default maximum number of observations returned by one scan.
pub const DEFAULT_ACTIVITY_MAX_EVENTS: usize = 10_000;
/// Default maximum number of directory entries examined by one scan.
pub const DEFAULT_ACTIVITY_MAX_DIRECTORY_ENTRIES: usize = 4_096;

/// Most Resources one session transcript may report as offered: the engine's bound
/// ([`engine::insights::activity::MAX_OFFERED_PER_SESSION`]).
const MAX_OFFERED_PER_SESSION: usize = engine::insights::activity::MAX_OFFERED_PER_SESSION;

/// Most models one session transcript may report: the engine's bound
/// ([`engine::insights::activity::MAX_MODELS_PER_SESSION`]).
const MAX_MODELS_PER_SESSION: usize = engine::insights::activity::MAX_MODELS_PER_SESSION;

/// Most bytes of a transcript re-read from its start while no timestamped record has been read,
/// so a session caught mid-write is still counted without re-reading an untimed log forever.
const MAX_SESSION_START_REPLAY_BYTES: u64 = 64 * 1024;

/// Bounds for one read-only activity scan.
#[allow(
    clippy::struct_field_names,
    reason = "`max_*` names match the public scan-limit vocabulary"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivityLimits {
    /// Maximum transcript files to inspect.
    pub max_files: usize,
    /// Maximum bytes to read across all transcript files.
    pub max_total_bytes: u64,
    /// Maximum observations returned by one scan.
    pub max_events: usize,
    /// Maximum directory entries to examine while discovering transcript files.
    pub max_directory_entries: usize,
}

impl Default for ActivityLimits {
    fn default() -> Self {
        Self {
            max_files: DEFAULT_ACTIVITY_MAX_FILES,
            max_total_bytes: DEFAULT_ACTIVITY_MAX_TOTAL_BYTES,
            max_events: DEFAULT_ACTIVITY_MAX_EVENTS,
            max_directory_entries: DEFAULT_ACTIVITY_MAX_DIRECTORY_ENTRIES,
        }
    }
}

/// One Resource that the activity observer may match.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActivityResource {
    /// Stable Resource identity supplied by the caller.
    pub resource_key: String,
    /// Exact absolute native paths owned by this Resource.
    pub native_paths: Vec<PathBuf>,
    /// Native agent names that invoke this Resource, for harnesses that invoke agents by name.
    pub agent_names: Vec<String>,
    /// Names a harness lists this Skill under when it records the Skills a session offered by
    /// name. A listed name with a plugin prefix (`plugin:name`) matches by the part after it.
    pub skill_names: Vec<String>,
}

/// The bounded evidence source that produced an activity event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivityDetectionMethod {
    /// A user turn contained both the skill link and Codex's injected `<skill>` block.
    CodexInjectedSkillBlock,
    /// A completed Codex `exec` call contained an exact registered native path.
    CompletedExecInputPath,
    /// Claude Code named the skill's base directory when loading it.
    ClaudeSkillBaseDirectory,
    /// Claude Code listed an instruction file in a session's `instructions` attachment.
    ClaudeInstructionsAttachment,
    /// A Claude Code `Skill` tool call named the skill.
    ClaudeSkillTool,
    /// A Claude Code `Agent` tool call named the agent's subagent type.
    ClaudeAgentSubagentType,
    /// A Claude Code `Bash` tool call contained an exact registered native path.
    ClaudeBashInputPath,
    /// A Cursor `Read` or `ReadFile` tool call named an exact registered native path.
    CursorReadToolPath,
    /// A completed `OpenCode` `skill` tool call named the skill's folder or id.
    OpenCodeSkillTool,
    /// The user invoked a skill in `OpenCode` (a `skill` session message).
    OpenCodeSkillCommand,
    /// A completed `OpenCode` `read` tool call named an exact registered native path.
    OpenCodeReadToolPath,
    /// A Pi `/skill:name` load named the skill's `SKILL.md` in its injected `<skill>` block.
    PiSkillBlock,
    /// A Pi `read` tool call named an exact registered native path.
    PiReadToolPath,
    /// A Pi `bash` tool call contained an exact registered native path.
    PiBashInputPath,
}

/// One metadata-only Resource activity observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityEvent {
    /// Stable Resource identity supplied in the scan request.
    pub resource_key: String,
    /// Timestamp emitted by the transcript record, in Unix milliseconds.
    pub observed_at_ms: i64,
    /// Stable hash of the transcript-relative path, record identity, and Resource identity.
    pub event_key: String,
    /// Evidence confidence.
    pub confidence: ActivityConfidence,
    /// Evidence source.
    pub detection_method: ActivityDetectionMethod,
}

/// The start of one top-level harness session, whether or not it loaded a Resource.
///
/// Reported only when a scan read the transcript from its first byte, so an appended transcript
/// read incrementally does not report its session again.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivitySession {
    /// Source-root-relative transcript path. Callers hash it; it is never persisted as is.
    pub relative_path: String,
    /// Timestamp of the session's first timestamped record, in Unix milliseconds.
    pub started_at_ms: i64,
}

/// One Resource a top-level session offered, from the list the harness recorded for it.
///
/// Reported for every session transcript a scan reads, from whatever bytes it read, so a list
/// appended later in a session is still seen. Callers key it by the same session digest as
/// [`ActivitySession`] and keep each pair once.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ActivityOffer {
    /// Source-root-relative transcript path. Callers hash it; it is never persisted as is.
    pub relative_path: String,
    /// Stable Resource identity supplied in the scan request.
    pub resource_key: String,
}

/// One model a top-level session ran on, by the model id its records name, never what the model
/// was sent or said.
///
/// Reported like [`ActivityOffer`]: for every session transcript a scan reads, from whatever
/// bytes it read. Callers key it by the same session digest as [`ActivitySession`] and keep each
/// pair once.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ActivityModel {
    /// Source-root-relative transcript path. Callers hash it; it is never persisted as is.
    pub relative_path: String,
    /// The model id ([`engine::insights::activity::model_id`]).
    pub model: String,
}

/// Result of one bounded activity scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityReport {
    /// Deduplicated activity events in deterministic order.
    pub events: Vec<ActivityEvent>,
    /// Sessions whose start this scan read, ordered by relative path. At most one per file.
    pub sessions: Vec<ActivitySession>,
    /// Resources the sessions read by this scan offered, ordered by path then Resource.
    pub offers: Vec<ActivityOffer>,
    /// Models the sessions read by this scan ran on, ordered by path then model.
    pub models: Vec<ActivityModel>,
    /// Number of transcript files examined.
    pub files_scanned: usize,
    /// Number of bytes read from transcript files.
    pub bytes_scanned: u64,
    /// Whether a configured bound stopped the scan before all candidate data was read.
    pub truncated: bool,
    /// Deterministic cursor for the next older file page in this scan cycle.
    pub continuation: Option<ActivityContinuation>,
    /// Safe resumable positions for files inspected by this page.
    pub file_cursors: Vec<ActivityFileCursor>,
}

/// Adapter-owned position for incrementally reading one transcript file.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ActivityFileCursor {
    /// Source-root-relative path. Absolute session paths are never persisted.
    pub relative_path: String,
    /// Beginning of the last possibly incomplete turn, or the last complete JSONL boundary.
    pub offset: u64,
    /// Filesystem device identity used to detect replacement on Unix.
    #[serde(default)]
    pub device: Option<u64>,
    /// Filesystem inode identity used to detect replacement on Unix.
    #[serde(default)]
    pub inode: Option<u64>,
}

impl ActivityReport {
    /// Whether this page completed its scan cycle without leaving bounded evidence unread.
    ///
    /// Persistence may advance an activity high-water mark only when this returns `true`.
    #[must_use]
    pub const fn cycle_complete(&self) -> bool {
        self.continuation.is_none() && !self.truncated
    }
}

/// Typed continuation for a deterministic transcript scan cycle.
///
/// Relative paths are used so the cursor does not persist the user's absolute sessions path. The
/// upper bound freezes the cycle's newest candidate, preventing newly-created files from moving
/// the older-file frontier. Start a new cycle after this continuation becomes `None` to discover
/// files created while the previous cycle was in progress.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ActivityContinuation {
    upper_bound_relative_path: String,
    next_relative_path: String,
    #[serde(default)]
    cycle_incomplete: bool,
}

impl ActivityContinuation {
    /// Whether an earlier page encountered evidence that cannot be resumed at file granularity.
    ///
    /// This state is carried to the last page so it cannot be mistaken for a complete cycle.
    #[must_use]
    pub const fn cycle_incomplete(&self) -> bool {
        self.cycle_incomplete
    }

    fn validate(&self) -> Result<()> {
        for value in [
            self.upper_bound_relative_path.as_str(),
            self.next_relative_path.as_str(),
        ] {
            let path = Path::new(value);
            if value.is_empty()
                || path.is_absolute()
                || path.components().any(|component| {
                    matches!(
                        component,
                        std::path::Component::ParentDir
                            | std::path::Component::RootDir
                            | std::path::Component::Prefix(_)
                    )
                })
            {
                return Err(HarnessError::UnsafeRelativePath(value.to_owned()));
            }
        }
        if self.next_relative_path > self.upper_bound_relative_path {
            return Err(HarnessError::UnsafeRelativePath(
                self.next_relative_path.clone(),
            ));
        }
        Ok(())
    }
}

/// Scans one deterministic page of transcript JSONL activity.
///
/// Pass `None` to begin a newest-first cycle. If the returned report contains a continuation,
/// persist it and call this function again with that cursor and the same `since_ms`. A cycle is
/// complete only when [`ActivityReport::cycle_complete`] returns `true`; only then may the
/// caller advance its activity high-water mark. A cursorless truncated page means a directory or
/// aggregate bound prevented completeness and the previous high-water mark must be retained. Start
/// a fresh cycle with `None` to discover transcripts created during an older-file scan cycle.
/// Matching is against exact registered native path strings and agent names; malformed or
/// unsupported records are ignored. The report contains no command input, turn identifiers, or
/// transcript content, and file cursors contain only root-relative paths and positions.
///
/// # Errors
///
/// Returns an error when the session root or continuation is unsafe, a rollout descriptor cannot
/// be revalidated, or bounded filesystem reads fail.
pub fn observe_activity_page(
    format: TranscriptFormat,
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    continuation: Option<&ActivityContinuation>,
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    let root_identity = root_identity(sessions_root)?;
    let page = rollout_files(
        format,
        sessions_root,
        limits.max_files,
        limits.max_directory_entries,
        since_ms,
        continuation,
    )?;
    let mut truncated = page.truncated;
    let mut cycle_incomplete = page.cycle_incomplete;
    let mut next_continuation = page.continuation.clone();
    let path_matcher = ActivityPathMatcher::new(resources);
    let agent_matcher = NameMatcher::agents(resources);
    let skill_matcher = NameMatcher::skills(resources);
    let mut scan = ActivityScan::new(
        format,
        &path_matcher,
        &agent_matcher,
        &skill_matcher,
        since_ms,
        limits,
    );
    for (file_index, path) in page.files.iter().enumerate() {
        let file = open_rollout_file(sessions_root, path, root_identity)?;
        let metadata = file.metadata().at(path)?;
        let remaining = limits.max_total_bytes.saturating_sub(scan.bytes_scanned);
        if scan.files_scanned > 0 && metadata.len() > remaining {
            truncated = true;
            next_continuation =
                page_continuation_from(sessions_root, &page, file_index, cycle_incomplete);
            break;
        }
        let relative = relative_rollout_path(sessions_root, path).unwrap_or_default();
        let scanned = scan.scan_rollout_file(file, path, relative, 0, &metadata)?;
        if scanned.exceeded {
            truncated = true;
            cycle_incomplete = true;
        }
        match scanned.outcome {
            FileEventOutcome::Complete => {}
            FileEventOutcome::RetryFile => {
                truncated = true;
                next_continuation =
                    page_continuation_from(sessions_root, &page, file_index, cycle_incomplete);
                break;
            }
            FileEventOutcome::PartialFile => {
                truncated = true;
                cycle_incomplete = true;
                next_continuation = page_continuation_from(
                    sessions_root,
                    &page,
                    file_index.saturating_add(1),
                    cycle_incomplete,
                );
                break;
            }
        }
        if scanned.exceeded && scan.bytes_scanned >= limits.max_total_bytes {
            next_continuation = page_continuation_from(
                sessions_root,
                &page,
                file_index.saturating_add(1),
                cycle_incomplete,
            );
            break;
        }
    }
    mark_continuation_incomplete(&mut next_continuation, cycle_incomplete);
    truncated |= cycle_incomplete || next_continuation.is_some();
    Ok(scan.into_report(truncated, next_continuation))
}

/// Scans only changed transcript files, resuming each one at its last safe JSONL boundary.
///
/// For Codex the cursor deliberately rewinds to the beginning of the newest user turn. This
/// bounded replay lets a skill link and its injected block arrive in separate appends without
/// persisting turn identifiers or transcript content. A changed path that no longer exists is
/// skipped.
///
/// # Errors
///
/// Returns an error when a changed path escapes the sessions root or a rollout cannot be opened
/// and revalidated safely.
pub fn observe_activity_changes(
    format: TranscriptFormat,
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    changed_paths: &[PathBuf],
    cursors: &[ActivityFileCursor],
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    let root_identity = root_identity(sessions_root)?;
    let path_matcher = ActivityPathMatcher::new(resources);
    let agent_matcher = NameMatcher::agents(resources);
    let skill_matcher = NameMatcher::skills(resources);
    let cursor_by_path = cursors
        .iter()
        .map(|cursor| (cursor.relative_path.as_str(), cursor))
        .collect::<HashMap<_, _>>();
    let mut relative_paths = changed_paths
        .iter()
        .filter(|path| format.accepts_path(path))
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    relative_paths.sort();
    relative_paths.dedup();

    let mut scan = ActivityScan::new(
        format,
        &path_matcher,
        &agent_matcher,
        &skill_matcher,
        since_ms,
        limits,
    );
    let mut truncated = false;
    for relative in relative_paths {
        if scan.files_scanned >= limits.max_files {
            truncated = true;
            break;
        }
        let path = sessions_root.join(&relative);
        validate_confined_absolute(sessions_root, &path)?;
        // Opening is the existence check: a rollout deleted since the change event is skipped
        // without a separate, racy `exists` probe.
        let file = match open_rollout_file(sessions_root, &path, root_identity) {
            Ok(file) => file,
            Err(HarnessError::Io { source, .. })
                if source.kind() == std::io::ErrorKind::NotFound =>
            {
                continue;
            }
            // A dangling rollout symlink fails the no-follow open (`ELOOP`) instead of reporting
            // `NotFound`; like a deleted path, it names no rollout to scan.
            Err(_) if !path.exists() => continue,
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().at(&path)?;
        let (device, inode) = file_identity(&metadata);
        let captured_eof = metadata.len();
        let start_offset = cursor_by_path.get(relative.as_str()).map_or(0, |cursor| {
            let same_file = cursor.device == device && cursor.inode == inode;
            if same_file && cursor.offset <= captured_eof {
                cursor.offset
            } else {
                0
            }
        });
        let unread = captured_eof.saturating_sub(start_offset);
        if unread == 0 {
            scan.file_cursors.push(ActivityFileCursor {
                relative_path: relative,
                offset: start_offset,
                device,
                inode,
            });
            continue;
        }
        if scan.files_scanned > 0
            && scan.bytes_scanned.saturating_add(unread) > limits.max_total_bytes
        {
            truncated = true;
            break;
        }
        let scanned = scan.scan_rollout_file(file, &path, relative, start_offset, &metadata)?;
        if scanned.outcome != FileEventOutcome::Complete || scanned.exceeded {
            truncated = true;
            break;
        }
    }
    Ok(scan.into_report(truncated, None))
}

/// Events, cursors, and counters accumulated across the transcript files of one report.
struct ActivityScan<'scan, 'resources> {
    format: TranscriptFormat,
    path_matcher: &'scan ActivityPathMatcher<'resources>,
    agent_matcher: &'scan NameMatcher<'resources>,
    skill_matcher: &'scan NameMatcher<'resources>,
    since_ms: Option<i64>,
    max_events: usize,
    events: Vec<ActivityEvent>,
    seen: HashSet<String>,
    sessions: Vec<ActivitySession>,
    session_paths: HashSet<String>,
    offers: BTreeSet<ActivityOffer>,
    models: BTreeSet<ActivityModel>,
    line_buffer: Vec<u8>,
    file_cursors: Vec<ActivityFileCursor>,
    bytes_scanned: u64,
    files_scanned: usize,
}

/// What reading one transcript's records produced: how the read ended, bytes read, whether a
/// line was cut off, and the offset a later scan resumes from ([`append_file_events`]).
type CollectedRecords = std::io::Result<(FileEventOutcome, u64, bool, u64)>;

/// How one rollout file scan ended.
struct RolloutFileScan {
    outcome: FileEventOutcome,
    exceeded: bool,
}

impl<'scan, 'resources> ActivityScan<'scan, 'resources> {
    fn new(
        format: TranscriptFormat,
        path_matcher: &'scan ActivityPathMatcher<'resources>,
        agent_matcher: &'scan NameMatcher<'resources>,
        skill_matcher: &'scan NameMatcher<'resources>,
        since_ms: Option<i64>,
        limits: ActivityLimits,
    ) -> Self {
        Self {
            format,
            path_matcher,
            agent_matcher,
            skill_matcher,
            since_ms,
            max_events: limits.max_events,
            events: Vec::with_capacity(limits.max_events.min(1_024)),
            seen: HashSet::with_capacity(limits.max_events.min(1_024)),
            sessions: Vec::new(),
            session_paths: HashSet::new(),
            offers: BTreeSet::new(),
            models: BTreeSet::new(),
            line_buffer: Vec::with_capacity(8 * 1024),
            file_cursors: Vec::new(),
            bytes_scanned: 0,
            files_scanned: 0,
        }
    }

    /// Reads one opened rollout from `start_offset` to the end captured in `metadata`, collecting
    /// its events and recording the offset a later scan resumes from.
    fn scan_rollout_file(
        &mut self,
        mut file: File,
        path: &Path,
        relative: String,
        start_offset: u64,
        metadata: &std::fs::Metadata,
    ) -> Result<RolloutFileScan> {
        let read_limit = metadata.len().saturating_sub(start_offset);
        if start_offset > 0 {
            file.seek(SeekFrom::Start(start_offset)).at(path)?;
        }
        let mut reader = BufReader::new(file.take(read_limit));
        // Only a read from the first byte sees a session's first record.
        let session_transcript = self.format.is_session_transcript(&relative);
        let session = if start_offset == 0 && session_transcript {
            SessionStart::Pending
        } else {
            SessionStart::NotTracked
        };
        let mut offered = BTreeSet::new();
        let mut models = BTreeSet::new();
        let Some((appended, session)) = self.collect_records(
            &mut reader,
            read_limit,
            start_offset,
            &relative,
            metadata,
            session,
            &mut offered,
            &mut models,
        ) else {
            // An undated Cursor transcript cannot be placed in any window.
            return Ok(RolloutFileScan {
                outcome: FileEventOutcome::Complete,
                exceeded: false,
            });
        };
        let (outcome, bytes_read, exceeded, mut resume_offset) = appended.at(path)?;
        // A transcript caught before its first timestamped record is read from its first byte
        // again, so its session is still counted; past a small prefix it never will be.
        if session == SessionStart::Pending && resume_offset <= MAX_SESSION_START_REPLAY_BYTES {
            resume_offset = 0;
        }
        if let SessionStart::Found { started_at_ms } = session
            && self.session_paths.insert(relative.clone())
        {
            self.sessions.push(ActivitySession {
                relative_path: relative.clone(),
                started_at_ms,
            });
        }
        if session_transcript {
            self.offers
                .extend(offered.into_iter().map(|resource_key| ActivityOffer {
                    relative_path: relative.clone(),
                    resource_key: resource_key.to_owned(),
                }));
            self.models
                .extend(models.into_iter().map(|model| ActivityModel {
                    relative_path: relative.clone(),
                    model,
                }));
        }
        let (device, inode) = file_identity(metadata);
        self.file_cursors.push(ActivityFileCursor {
            relative_path: relative,
            offset: resume_offset,
            device,
            inode,
        });
        self.bytes_scanned = self.bytes_scanned.saturating_add(bytes_read);
        self.files_scanned += 1;
        Ok(RolloutFileScan { outcome, exceeded })
    }

    /// Reads the records of one transcript with its format's interpreter. `None` when a
    /// Cursor transcript has no file date to give its records.
    #[allow(
        clippy::too_many_arguments,
        reason = "one transcript read's position, identity and per-session outputs"
    )]
    fn collect_records(
        &mut self,
        reader: &mut impl std::io::BufRead,
        read_limit: u64,
        start_offset: u64,
        relative: &str,
        metadata: &std::fs::Metadata,
        session: SessionStart,
        offered: &mut BTreeSet<&'resources str>,
        models: &mut BTreeSet<String>,
    ) -> Option<(CollectedRecords, SessionStart)> {
        let sink = EventSink {
            events: &mut self.events,
            seen: &mut self.seen,
            max_events: self.max_events,
        };
        let line_buffer = &mut self.line_buffer;
        Some(match self.format {
            TranscriptFormat::CodexRollout => {
                let mut collector = CodexRolloutCollector {
                    rollout_relative_path: relative,
                    path_matcher: self.path_matcher,
                    since_ms: self.since_ms,
                    sink,
                    skill_evidence: HashMap::new(),
                    last_turn: None,
                    session,
                    offered,
                    models,
                    subagent_session: false,
                };
                let appended = append_file_events(
                    reader,
                    read_limit,
                    start_offset,
                    line_buffer,
                    &mut collector,
                );
                (appended, collector.session)
            }
            TranscriptFormat::ClaudeCodeProjects => {
                let mut collector = ClaudeSessionCollector {
                    transcript_relative_path: relative,
                    path_matcher: self.path_matcher,
                    agent_matcher: self.agent_matcher,
                    skill_matcher: self.skill_matcher,
                    since_ms: self.since_ms,
                    sink,
                    session,
                    offered,
                    models,
                };
                let appended = append_file_events(
                    reader,
                    read_limit,
                    start_offset,
                    line_buffer,
                    &mut collector,
                );
                (appended, collector.session)
            }
            TranscriptFormat::PiSessions => {
                let mut collector = PiSessionCollector {
                    transcript_relative_path: relative,
                    path_matcher: self.path_matcher,
                    since_ms: self.since_ms,
                    sink,
                    session,
                    models,
                };
                let appended = append_file_events(
                    reader,
                    read_limit,
                    start_offset,
                    line_buffer,
                    &mut collector,
                );
                (appended, collector.session)
            }
            TranscriptFormat::CursorAgentTranscripts => {
                let mut collector = CursorTranscriptCollector {
                    transcript_relative_path: relative,
                    path_matcher: self.path_matcher,
                    dated_ms: transcript_date_ms(metadata)?,
                    sink,
                    session,
                };
                let appended = append_file_events(
                    reader,
                    read_limit,
                    start_offset,
                    line_buffer,
                    &mut collector,
                );
                (appended, collector.session)
            }
        })
    }

    fn into_report(
        mut self,
        truncated: bool,
        continuation: Option<ActivityContinuation>,
    ) -> ActivityReport {
        sort_events(&mut self.events);
        self.sessions
            .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        ActivityReport {
            events: self.events,
            sessions: self.sessions,
            offers: self.offers.into_iter().collect(),
            models: self.models.into_iter().collect(),
            files_scanned: self.files_scanned,
            bytes_scanned: self.bytes_scanned,
            truncated,
            continuation,
            file_cursors: self.file_cursors,
        }
    }
}

#[cfg(test)]
mod claude_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod opencode_tests;
#[cfg(test)]
mod pi_tests;
#[cfg(test)]
mod tests;
