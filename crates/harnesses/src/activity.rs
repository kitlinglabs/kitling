//! Bounded, metadata-only activity observations for native harnesses.
//!
//! Three transcript formats are supported (see [`TranscriptFormat`]). For Codex rollouts, a
//! same-turn skill link and injected skill block are confirmed evidence, and a completed `exec`
//! call containing an exact registered native Resource path is inferred evidence. Claude Code
//! session evidence is described in `claude_collector`, Cursor's in `cursor_collector`. Raw record
//! content never leaves this adapter.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use engine::insights::activity::ActivityConfidence;

use crate::error::{HarnessError, IoContext as _, Result};
use crate::filesystem::confinement::validate_confined_absolute;
use crate::filesystem::inspection::file_identity;

pub mod antigravity_database;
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
    CandidateLimits, is_denied, is_gone, mark_continuation_incomplete, open_rollout_file,
    page_continuation_from, relative_rollout_path, rollout_files, root_identity, sort_events,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptFormat {
    CodexRollout,
    ClaudeCodeProjects,
    CursorAgentTranscripts,
    PiSessions,
}

impl TranscriptFormat {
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

    /// The version of the rules that read this format's transcripts. A Library whose checkpoint
    /// records an older version reads the history again and drops what the older rules
    /// recorded, so a rule that changes how loads are keyed never counts a load twice. Claude
    /// Code 3: `Skill` tool calls count, keyed with their `Base directory` record. Pi 3: a `read`
    /// is keyed by its tool call, so omp's result for it is the same load.
    #[must_use]
    pub const fn observer_version(self) -> u32 {
        match self {
            Self::ClaudeCodeProjects | Self::PiSessions => 3,
            Self::CodexRollout | Self::CursorAgentTranscripts => 2,
        }
    }

    /// Whether the transcripts record which Skills each session offered, so a Skill's sessions
    /// are counted from those lists rather than inferred.
    #[must_use]
    pub const fn records_offered_skills(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects | Self::CodexRollout)
    }

    #[must_use]
    pub const fn times_loads(self) -> bool {
        !matches!(self, Self::CursorAgentTranscripts)
    }

    #[must_use]
    pub(crate) const fn names_resources(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects)
    }

    #[must_use]
    pub(crate) const fn records_working_folder(self) -> bool {
        !matches!(self, Self::CursorAgentTranscripts)
    }

    #[must_use]
    pub(crate) const fn groups_sessions_by_folder(self) -> bool {
        matches!(self, Self::ClaudeCodeProjects | Self::PiSessions)
    }
}

pub const DEFAULT_ACTIVITY_MAX_FILES: usize = 128;
pub const DEFAULT_ACTIVITY_MAX_TOTAL_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_ACTIVITY_MAX_EVENTS: usize = 10_000;
pub const DEFAULT_ACTIVITY_MAX_DIRECTORY_ENTRIES: usize = 4_096;

const MAX_OFFERED_PER_SESSION: usize = engine::insights::activity::MAX_OFFERED_PER_SESSION;

const MAX_SESSION_START_REPLAY_BYTES: u64 = 64 * 1024;

#[allow(
    clippy::struct_field_names,
    reason = "`max_*` names match the public scan-limit vocabulary"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivityLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
    pub max_events: usize,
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActivityResource {
    pub resource_key: String,
    pub native_paths: Vec<PathBuf>,
    pub agent_names: Vec<String>,
    pub skill_names: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivityDetectionMethod {
    CodexInjectedSkillBlock,
    CompletedExecInputPath,
    ClaudeSkillBaseDirectory,
    ClaudeInstructionsAttachment,
    ClaudeSkillTool,
    ClaudeAgentSubagentType,
    ClaudeBashInputPath,
    CursorReadToolPath,
    OpenCodeSkillTool,
    OpenCodeSkillCommand,
    OpenCodeReadToolPath,
    AntigravityReadToolPath,
    AntigravitySubagentTool,
    PiSkillBlock,
    PiReadToolPath,
    PiBashInputPath,
    OmpSkillPrompt,
}

impl ActivityDetectionMethod {
    #[must_use]
    pub const fn wire_id(self) -> &'static str {
        match self {
            Self::CodexInjectedSkillBlock => "codex-injected-skill-block-v1",
            Self::CompletedExecInputPath => "completed-exec-input-path",
            Self::ClaudeSkillBaseDirectory => "claude-skill-base-directory-v1",
            Self::ClaudeInstructionsAttachment => "claude-instructions-attachment-v1",
            Self::ClaudeSkillTool => "claude-skill-tool-v1",
            Self::ClaudeAgentSubagentType => "claude-agent-subagent-type-v1",
            Self::ClaudeBashInputPath => "claude-bash-input-path-v1",
            Self::CursorReadToolPath => "cursor-read-tool-path-v1",
            Self::OpenCodeSkillTool => "opencode-skill-tool-v1",
            Self::OpenCodeSkillCommand => "opencode-skill-command-v1",
            Self::OpenCodeReadToolPath => "opencode-read-tool-path-v1",
            Self::AntigravityReadToolPath => "antigravity-read-tool-path-v1",
            Self::AntigravitySubagentTool => "antigravity-subagent-tool-v1",
            Self::PiSkillBlock => "pi-skill-block-v1",
            Self::PiReadToolPath => "pi-read-tool-path-v1",
            Self::PiBashInputPath => "pi-bash-input-path-v1",
            Self::OmpSkillPrompt => "omp-skill-prompt-v1",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityEvent {
    pub resource_key: String,
    pub observed_at_ms: i64,
    pub event_key: String,
    pub confidence: ActivityConfidence,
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
    pub resource_key: String,
}

/// What one read of a harness's SQLite session database found.
#[derive(Debug)]
pub struct DatabaseScan {
    pub report: ActivityReport,
    /// Set when the read stopped at its row bound: the time the next read resumes from.
    pub resume_from_ms: Option<i64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityReport {
    pub events: Vec<ActivityEvent>,
    pub sessions: Vec<ActivitySession>,
    pub offers: Vec<ActivityOffer>,
    pub files_scanned: usize,
    pub bytes_scanned: u64,
    pub truncated: bool,
    pub continuation: Option<ActivityContinuation>,
    pub file_cursors: Vec<ActivityFileCursor>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ActivityFileCursor {
    /// Source-root-relative path. Absolute session paths are never persisted.
    pub relative_path: String,
    pub offset: u64,
    #[serde(default)]
    pub device: Option<u64>,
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
/// A relative path is used so the cursor does not persist the user's absolute sessions path. A
/// cycle only moves on to lesser paths, so newly-created files never move the older-file
/// frontier. Start a new cycle after this continuation becomes `None` to discover files created
/// while the previous cycle was in progress.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ActivityContinuation {
    /// A transcript, or a folder ending in `/` when the page stopped before entering it.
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
        let path = Path::new(&self.next_relative_path);
        if self.next_relative_path.is_empty()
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
/// caller advance its activity high-water mark. A cursorless truncated page means an aggregate
/// bound prevented completeness and the previous high-water mark must be retained. Start
/// a fresh cycle with `None` to discover transcripts created during an older-file scan cycle.
/// A transcript or folder that can't be read is left out, and the cycle is then incomplete.
/// Matching is against exact registered native path strings and agent names; malformed or
/// unsupported records are ignored. The report contains no command input, turn identifiers, or
/// transcript content, and file cursors contain only root-relative paths and positions.
///
/// `cursors` are the places earlier scans read each file up to, for the same `resources`: a file
/// is read on from there, and one that did not grow is not read at all.
pub fn observe_activity_page(
    format: TranscriptFormat,
    sessions_root: &Path,
    resources: &[ActivityResource],
    since_ms: Option<i64>,
    continuation: Option<&ActivityContinuation>,
    cursors: &[ActivityFileCursor],
    limits: ActivityLimits,
) -> Result<ActivityReport> {
    let root_identity = root_identity(sessions_root)?;
    let page = rollout_files(
        format,
        sessions_root,
        CandidateLimits {
            max_files: limits.max_files,
            max_directory_entries: limits.max_directory_entries,
        },
        since_ms,
        continuation,
    )?;
    let mut truncated = page.truncated;
    let mut cycle_incomplete = page.cycle_incomplete;
    let mut next_continuation = page.continuation.clone();
    let cursor_by_path = cursors_by_path(cursors);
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
        let file = match open_rollout_file(sessions_root, path, root_identity) {
            Ok(file) => file,
            Err(error) if is_gone(&error) => continue,
            Err(error) if is_denied(&error) => {
                tracing::warn!(%error, "a transcript can't be read");
                cycle_incomplete = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().at(path)?;
        let relative = relative_rollout_path(sessions_root, path).unwrap_or_default();
        let start_offset = start_offset(&cursor_by_path, &relative, &metadata);
        let unread = metadata.len().saturating_sub(start_offset);
        if start_offset > 0 && unread == 0 {
            scan.keep_cursor(relative, start_offset, &metadata);
            continue;
        }
        let remaining = limits.max_total_bytes.saturating_sub(scan.bytes_scanned);
        if scan.files_scanned > 0 && unread > remaining {
            truncated = true;
            next_continuation =
                page_continuation_from(sessions_root, &page, file_index, cycle_incomplete);
            break;
        }
        let scanned = scan.scan_rollout_file(file, path, relative, start_offset, &metadata)?;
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
/// skipped; one that can't be read is too, and the report is then truncated.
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
    let cursor_by_path = cursors_by_path(cursors);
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
            Err(error) if is_gone(&error) => continue,
            Err(error) if is_denied(&error) => {
                tracing::warn!(%error, "a transcript can't be read");
                truncated = true;
                continue;
            }
            // A dangling rollout symlink fails the no-follow open (`ELOOP`) instead of reporting
            // `NotFound`; like a deleted path, it names no rollout to scan.
            Err(_) if !path.exists() => continue,
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().at(&path)?;
        let start_offset = start_offset(&cursor_by_path, &relative, &metadata);
        let unread = metadata.len().saturating_sub(start_offset);
        if unread == 0 {
            scan.keep_cursor(relative, start_offset, &metadata);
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

fn cursors_by_path(cursors: &[ActivityFileCursor]) -> HashMap<&str, &ActivityFileCursor> {
    cursors
        .iter()
        .map(|cursor| (cursor.relative_path.as_str(), cursor))
        .collect()
}

/// Where a scan goes on in the file at `relative`: where its cursor stopped, or the first byte
/// when it has none, is another file now, or shrank.
fn start_offset(
    cursor_by_path: &HashMap<&str, &ActivityFileCursor>,
    relative: &str,
    metadata: &std::fs::Metadata,
) -> u64 {
    let (device, inode) = file_identity(metadata);
    cursor_by_path
        .get(relative)
        .filter(|cursor| {
            cursor.device == device && cursor.inode == inode && cursor.offset <= metadata.len()
        })
        .map_or(0, |cursor| cursor.offset)
}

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
    line_buffer: Vec<u8>,
    file_cursors: Vec<ActivityFileCursor>,
    bytes_scanned: u64,
    files_scanned: usize,
}

type CollectedRecords = std::io::Result<(FileEventOutcome, u64, bool, u64)>;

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
            line_buffer: Vec::with_capacity(8 * 1024),
            file_cursors: Vec::new(),
            bytes_scanned: 0,
            files_scanned: 0,
        }
    }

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
        let Some((appended, session)) = self.collect_records(
            &mut reader,
            read_limit,
            start_offset,
            &relative,
            metadata,
            session,
            &mut offered,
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
        }
        self.keep_cursor(relative, resume_offset, metadata);
        self.bytes_scanned = self.bytes_scanned.saturating_add(bytes_read);
        self.files_scanned += 1;
        Ok(RolloutFileScan { outcome, exceeded })
    }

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

    fn keep_cursor(&mut self, relative_path: String, offset: u64, metadata: &std::fs::Metadata) {
        let (device, inode) = file_identity(metadata);
        self.file_cursors.push(ActivityFileCursor {
            relative_path,
            offset,
            device,
            inode,
        });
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
            files_scanned: self.files_scanned,
            bytes_scanned: self.bytes_scanned,
            truncated,
            continuation,
            file_cursors: self.file_cursors,
        }
    }
}

#[cfg(test)]
mod antigravity_tests;
#[cfg(test)]
mod claude_tests;
#[cfg(test)]
mod cursor_tests;
#[cfg(test)]
mod format_contract_tests;
#[cfg(test)]
mod opencode_tests;
#[cfg(test)]
mod pi_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
