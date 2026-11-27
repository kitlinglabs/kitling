//! The folders agents recently worked in, read from their own session history.
//!
//! Kitling suggests a repository as a Project only because an agent already ran there, so the
//! evidence is the agents' session logs, never a scan of the disk. Every harness whose usage
//! transcripts record a session's working folder is read
//! ([`crate::activity::TranscriptFormat::records_working_folder`]):
//!
//! - Claude Code writes `<config>/projects/<encoded cwd>/<session>.jsonl`, whose records carry
//!   a `"cwd"` field. The folder name encodes the path lossily (`/` and `.` both become `-`),
//!   so the newest session file of each folder is read for its `cwd`. Pi's
//!   `<sessions>/<cwd folder>/<session>.jsonl` is read the same way, its `session` header naming
//!   the `cwd`.
//! - Codex writes `<config>/sessions/YYYY/MM/DD/rollout-*.jsonl`, whose first record is a
//!   `session_meta` with `payload.cwd`.
//!
//! The read is bounded: only the first few KiB of each file, a total file and byte budget, and
//! the directory-entry budget the usage scan uses. An unreadable or malformed file is skipped,
//! never fatal. Nothing read here leaves the machine.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use domain::harness::HarnessId;

use crate::activity::rollout_files::{open_rollout_file, root_identity};
use crate::inventory::{HarnessEnvironment, supported_harnesses};
use crate::spec::spec;

/// How far back sessions count by default: a repository last used a month ago is still one the
/// user works in.
pub const DEFAULT_SESSION_WINDOW: Duration = Duration::from_hours(30 * 24);

/// One folder an agent ran a session in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecentSessionFolder {
    /// The session's working folder, as the agent recorded it.
    pub path: PathBuf,
    /// When the newest session read there was last written.
    pub last_used: SystemTime,
    /// The agent whose history named it.
    pub harness: HarnessId,
}

/// Bounds for one read of the session history.
#[allow(
    clippy::struct_field_names,
    reason = "`max_*` names match the activity scan's limit vocabulary"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionFolderLimits {
    /// Most session files opened, across every agent.
    pub max_files: usize,
    /// Most bytes read from the start of one file. A session's folder is recorded in its first
    /// records (Claude Code's at about 4 KiB, Codex's in its first line).
    pub max_bytes_per_file: u64,
    /// Most bytes read across every file.
    pub max_total_bytes: u64,
    /// Most directory entries examined per agent while finding session files.
    pub max_directory_entries: usize,
}

impl Default for SessionFolderLimits {
    fn default() -> Self {
        Self {
            max_files: 64,
            max_bytes_per_file: 16 * 1024,
            max_total_bytes: 1024 * 1024,
            max_directory_entries: crate::activity::DEFAULT_ACTIVITY_MAX_DIRECTORY_ENTRIES,
        }
    }
}

/// What is left of a read's file and byte budget.
struct ReadBudget {
    files: usize,
    bytes: u64,
    per_file: u64,
}

impl ReadBudget {
    /// Reads the start of `path` below `root` within the budget; `None` once the budget is
    /// spent or when the file cannot be opened safely or read.
    fn read_prefix(&mut self, root: &Path, path: &Path) -> Option<Vec<u8>> {
        if self.files == 0 || self.bytes == 0 {
            return None;
        }
        self.files -= 1;
        let identity = root_identity(root).ok()?;
        let file = open_rollout_file(root, path, identity).ok()?;
        let mut prefix = Vec::new();
        file.take(self.per_file.min(self.bytes))
            .read_to_end(&mut prefix)
            .ok()?;
        self.bytes = self
            .bytes
            .saturating_sub(u64::try_from(prefix.len()).unwrap_or(u64::MAX));
        Some(prefix)
    }
}

/// The folders agents ran sessions in since `since`, newest first, each once.
#[must_use]
pub fn recent_session_folders(
    environment: &HarnessEnvironment,
    since: SystemTime,
    limits: SessionFolderLimits,
) -> Vec<RecentSessionFolder> {
    let since_ms = since
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|since| i64::try_from(since.as_millis()).ok());
    let mut budget = ReadBudget {
        files: limits.max_files,
        bytes: limits.max_total_bytes,
        per_file: limits.max_bytes_per_file,
    };
    let mut found = Vec::new();
    for harness in supported_harnesses() {
        for source in &spec(harness).usage {
            let Some(format) = source
                .parser
                .transcripts()
                .filter(|format| format.records_working_folder())
            else {
                continue;
            };
            let Some(root) = environment
                .root(&spec(harness).id, &source.root)
                .map(|root| root.join(&source.path))
            else {
                continue;
            };
            let sessions = format
                .candidates(&root, limits.max_directory_entries, since_ms)
                .map(|(files, _)| {
                    if format.groups_sessions_by_folder() {
                        newest_per_folder(&root, files)
                    } else {
                        with_modified(files)
                    }
                });
            // A missing or unreadable history folder means this agent has nothing to say.
            let Ok(sessions) = sessions else {
                continue;
            };
            for (path, modified) in sessions {
                if modified < since {
                    continue;
                }
                let Some(prefix) = budget.read_prefix(&root, &path) else {
                    continue;
                };
                if let Some(folder) = session_cwd(&prefix) {
                    found.push(RecentSessionFolder {
                        path: folder,
                        last_used: modified,
                        harness,
                    });
                }
            }
        }
    }
    newest_first_once(found)
}

/// Each file with its modification time, keeping the given order; a file whose time cannot be
/// read is dropped.
fn with_modified(files: Vec<PathBuf>) -> Vec<(PathBuf, SystemTime)> {
    files
        .into_iter()
        .filter_map(|path| {
            let modified = std::fs::symlink_metadata(&path).ok()?.modified().ok()?;
            Some((path, modified))
        })
        .collect()
}

/// The newest session transcript of each Claude Code project folder (subagent transcripts
/// repeat their session's folder), newest first: one read per folder is enough to learn it.
fn newest_per_folder(root: &Path, files: Vec<PathBuf>) -> Vec<(PathBuf, SystemTime)> {
    let mut newest = BTreeMap::<PathBuf, (PathBuf, SystemTime)>::new();
    for (path, modified) in with_modified(files) {
        let Some(folder) = path.parent().filter(|folder| folder.parent() == Some(root)) else {
            continue;
        };
        let folder = folder.to_path_buf();
        if newest.get(&folder).is_none_or(|(_, seen)| modified > *seen) {
            newest.insert(folder, (path, modified));
        }
    }
    let mut sessions = newest.into_values().collect::<Vec<_>>();
    sessions.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    sessions
}

/// `folders` newest first, each path once at its newest use.
fn newest_first_once(mut folders: Vec<RecentSessionFolder>) -> Vec<RecentSessionFolder> {
    folders.sort_by_key(|folder| std::cmp::Reverse(folder.last_used));
    let mut seen = std::collections::BTreeSet::new();
    folders.retain(|folder| seen.insert(folder.path.clone()));
    folders
}

/// The first absolute `"cwd"` value in a session file's first bytes.
///
/// Codex's first record carries the session's instructions and runs to tens of KiB, so a
/// bounded prefix can cut it short: the key is found in the raw bytes and only its value is
/// parsed. Inside a JSON string a quote is escaped (`\"cwd\"`), so a raw `"cwd"` is always a key.
fn session_cwd(prefix: &[u8]) -> Option<PathBuf> {
    const KEY: &[u8] = b"\"cwd\"";
    let mut rest = prefix;
    while let Some(at) = rest.windows(KEY.len()).position(|window| window == KEY) {
        rest = &rest[at + KEY.len()..];
        let value = rest.trim_ascii_start();
        let Some(value) = value.strip_prefix(b":") else {
            continue;
        };
        let parsed = serde_json::Deserializer::from_slice(value)
            .into_iter::<String>()
            .next();
        if let Some(Ok(path)) = parsed {
            let path = PathBuf::from(path);
            if path.is_absolute() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;

    /// A Claude Code session in `projects/<folder>/<session>.jsonl` whose records name `cwd`.
    fn claude_session(home: &Path, folder: &str, session: &str, cwd: &Path) -> TestResult {
        let directory = home.join(".claude/projects").join(folder);
        fs::create_dir_all(&directory)?;
        let lines = [
            serde_json::json!({"type": "session-owner", "sessionId": session}).to_string(),
            serde_json::json!({
                "type": "user", "cwd": cwd, "sessionId": session,
                "timestamp": "2026-11-20T10:00:00.000Z",
            })
            .to_string(),
        ];
        fs::write(directory.join(format!("{session}.jsonl")), lines.join("\n"))?;
        Ok(())
    }

    /// A Codex rollout whose first line is a `session_meta` naming `cwd`, after `padding` bytes
    /// of instructions, as Codex's first record carries them.
    fn codex_rollout(home: &Path, name: &str, cwd: &Path, padding: usize) -> TestResult {
        let directory = codex_day(home);
        fs::create_dir_all(&directory)?;
        // Written by hand so the padding always comes before `cwd`: `serde_json`'s key order
        // depends on whether some crate in the build turns on `preserve_order`.
        let meta = format!(
            r#"{{"timestamp":"2026-11-20T10:00:00.000Z","type":"session_meta","payload":{{"id":{},"base_instructions":"{}","cwd":{}}}}}"#,
            serde_json::to_string(name)?,
            "x".repeat(padding),
            serde_json::to_string(cwd)?,
        );
        fs::write(
            directory.join(format!("rollout-{name}.jsonl")),
            format!("{meta}\n"),
        )?;
        Ok(())
    }

    /// Today's Codex sessions folder: Codex dates its folders, and older days fall outside the
    /// window.
    fn codex_day(home: &Path) -> PathBuf {
        home.join(".codex/sessions")
            .join(chrono::Utc::now().format("%Y/%m/%d").to_string())
    }

    fn set_modified(path: &Path, at: SystemTime) -> TestResult {
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(at)?;
        Ok(())
    }

    fn paths(folders: &[RecentSessionFolder]) -> Vec<(PathBuf, HarnessId)> {
        folders
            .iter()
            .map(|folder| (folder.path.clone(), folder.harness))
            .collect()
    }

    #[test]
    fn both_agents_folders_are_read_newest_first_and_once() -> TestResult {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        let app = Path::new("/work/comfy-app");
        let api = Path::new("/work/api");
        claude_session(home.path(), "-work-comfy-app", "old", app)?;
        claude_session(home.path(), "-work-comfy-app", "new", app)?;
        codex_rollout(home.path(), "a", api, 64)?;
        codex_rollout(home.path(), "b", app, 64)?;
        let now = SystemTime::now();
        let claude = home.path().join(".claude/projects/-work-comfy-app");
        set_modified(&claude.join("old.jsonl"), now - Duration::from_secs(300))?;
        set_modified(&claude.join("new.jsonl"), now - Duration::from_secs(100))?;
        let codex = codex_day(home.path());
        set_modified(
            &codex.join("rollout-a.jsonl"),
            now - Duration::from_secs(200),
        )?;
        set_modified(
            &codex.join("rollout-b.jsonl"),
            now - Duration::from_secs(400),
        )?;

        let folders = recent_session_folders(
            &environment,
            now - DEFAULT_SESSION_WINDOW,
            SessionFolderLimits::default(),
        );

        assert_eq!(
            paths(&folders),
            vec![
                (app.to_path_buf(), HarnessId::ClaudeCode),
                (api.to_path_buf(), HarnessId::Codex),
            ]
        );
        assert_eq!(folders[0].last_used, now - Duration::from_secs(100));
        Ok(())
    }

    #[test]
    fn sessions_before_the_window_are_left_out() -> TestResult {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        claude_session(home.path(), "-work-old", "s", Path::new("/work/old"))?;
        let now = SystemTime::now();
        set_modified(
            &home.path().join(".claude/projects/-work-old/s.jsonl"),
            now - DEFAULT_SESSION_WINDOW - Duration::from_secs(60),
        )?;
        let folders = recent_session_folders(
            &environment,
            now - DEFAULT_SESSION_WINDOW,
            SessionFolderLimits::default(),
        );
        assert_eq!(folders, Vec::new());
        Ok(())
    }

    /// A `cwd` past the per-file limit is not read, and a malformed or folderless file is
    /// skipped without stopping the others.
    #[test]
    fn unreadable_and_oversized_files_are_skipped() -> TestResult {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        codex_rollout(home.path(), "far", Path::new("/work/far"), 32 * 1024)?;
        let sessions = codex_day(home.path());
        fs::write(
            sessions.join("rollout-broken.jsonl"),
            b"{\"cwd\": 12, not json",
        )?;
        fs::write(
            sessions.join("rollout-relative.jsonl"),
            b"{\"cwd\":\"work\"}\n",
        )?;
        codex_rollout(home.path(), "near", Path::new("/work/near"), 64)?;
        let limits = SessionFolderLimits {
            max_bytes_per_file: 4 * 1024,
            ..SessionFolderLimits::default()
        };
        let folders = recent_session_folders(
            &environment,
            SystemTime::now() - DEFAULT_SESSION_WINDOW,
            limits,
        );
        assert_eq!(
            paths(&folders),
            vec![(PathBuf::from("/work/near"), HarnessId::Codex)]
        );
        Ok(())
    }

    /// The file budget stops the read: with room for one file, only the newest is opened.
    #[test]
    fn the_file_budget_bounds_the_read() -> TestResult {
        let home = tempfile::tempdir()?;
        let environment = HarnessEnvironment::for_home(home.path());
        codex_rollout(home.path(), "2", Path::new("/work/two"), 64)?;
        codex_rollout(home.path(), "1", Path::new("/work/one"), 64)?;
        let limits = SessionFolderLimits {
            max_files: 1,
            ..SessionFolderLimits::default()
        };
        let folders = recent_session_folders(
            &environment,
            SystemTime::now() - DEFAULT_SESSION_WINDOW,
            limits,
        );
        assert_eq!(
            paths(&folders),
            vec![(PathBuf::from("/work/two"), HarnessId::Codex)]
        );
        Ok(())
    }

    #[test]
    fn no_history_reads_as_no_folders() {
        let environment = HarnessEnvironment::for_home("/nonexistent/kitling-session-home");
        assert_eq!(
            recent_session_folders(&environment, UNIX_EPOCH, SessionFolderLimits::default()),
            Vec::new()
        );
    }

    #[test]
    fn every_harness_whose_transcripts_name_a_folder_is_read() -> TestResult {
        let home = tempfile::tempdir()?;
        let directory = home.path().join(".pi/agent/sessions/--work-pi-app--");
        fs::create_dir_all(&directory)?;
        let header = serde_json::json!({
            "type": "session", "version": 3, "id": "abc",
            "timestamp": "2026-11-20T10:00:00.000Z", "cwd": "/work/pi-app",
        });
        fs::write(
            directory.join("2026-11-20T10-00-00-000Z_abc.jsonl"),
            format!("{header}\n"),
        )?;

        let folders = recent_session_folders(
            &HarnessEnvironment::for_home(home.path()),
            SystemTime::now() - DEFAULT_SESSION_WINDOW,
            SessionFolderLimits::default(),
        );

        assert_eq!(
            paths(&folders),
            vec![(PathBuf::from("/work/pi-app"), HarnessId::Pi)]
        );
        Ok(())
    }

    #[test]
    fn a_cwd_is_found_in_a_record_cut_short() {
        let record = br#"{"type":"session_meta","payload":{"id":"s","cwd": "/work/app","base_instructions":"cut"#;
        assert_eq!(session_cwd(record), Some(PathBuf::from("/work/app")));
        let escaped = br#"{"text":"say \"cwd\": \"/nope\"","cwd":"/work/real"}"#;
        assert_eq!(session_cwd(escaped), Some(PathBuf::from("/work/real")));
        assert_eq!(session_cwd(br#"{"cwd":"#), None);
    }
}
