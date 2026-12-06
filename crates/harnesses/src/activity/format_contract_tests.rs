//! What every transcript format promises, run once per format. A format's own test file declares
//! its [`FormatContract`]; what only that format does is tested there. `OpenCode` keeps its sessions in a
//! database, not transcripts, so it is tested apart.

use super::test_support::{io, lines, millis, observe, temporary, write_jsonl};
use super::*;
use crate::error::Result;
use proptest::{prop_assert, prop_assert_eq};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How one format is written. Records are dated on [`DAY`].
pub(super) struct FormatContract {
    pub(super) format: TranscriptFormat,
    /// A session transcript's path under the root.
    pub(super) session: &'static str,
    /// The record a session opens with.
    pub(super) opening: fn() -> Value,
    /// A load of the Skill file at `DAY` 10:`minute`, distinct for each minute.
    pub(super) load: fn(minute: u32, skill_file: &Path) -> Value,
    /// Files under the root that a scan leaves alone.
    pub(super) strays: &'static [&'static str],
    /// The strays a change notice names that are still left alone.
    pub(super) ignored_changes: &'static [&'static str],
    /// Records carry no time: every load is dated by its file.
    pub(super) dated_by_file: bool,
}

pub(super) const DAY: &str = "2026-01-20";

pub(super) fn at(minute: u32) -> String {
    format!("{DAY}T10:{minute:02}:00Z")
}

/// What `report` says of each load. One dated by its file moves with the file's time.
fn by_key(
    report: &ActivityReport,
    dated_by_file: bool,
) -> BTreeMap<String, (ActivityConfidence, Option<i64>)> {
    report
        .events
        .iter()
        .map(|event| {
            let at_ms = (!dated_by_file).then_some(event.observed_at_ms);
            (event.event_key.clone(), (event.confidence, at_ms))
        })
        .collect()
}

struct Transcripts {
    directory: tempfile::TempDir,
    skill: PathBuf,
    resources: [ActivityResource; 1],
}

impl FormatContract {
    /// A root holding one session that loads the Skill at each of the `loads` minutes.
    fn written(&self, loads: &[u32]) -> Result<Transcripts> {
        let directory = temporary()?;
        let skill = directory.path().join("home/skills/review");
        let transcripts = Transcripts {
            resources: [ActivityResource::skill_dir("review", &skill)],
            skill: skill.join("SKILL.md"),
            directory,
        };
        write_jsonl(
            &transcripts.root(),
            self.session,
            &self.records(&transcripts, loads),
        )?;
        Ok(transcripts)
    }

    fn records(&self, transcripts: &Transcripts, loads: &[u32]) -> Vec<Value> {
        std::iter::once((self.opening)())
            .chain(
                loads
                    .iter()
                    .map(|minute| (self.load)(*minute, &transcripts.skill)),
            )
            .collect()
    }

    fn scan(&self, transcripts: &Transcripts, since_ms: Option<i64>) -> Result<ActivityReport> {
        observe(
            self.format,
            &transcripts.root(),
            &transcripts.resources,
            since_ms,
        )
    }

    fn changes(
        &self,
        transcripts: &Transcripts,
        changed: &[&str],
        cursors: &[ActivityFileCursor],
    ) -> Result<ActivityReport> {
        observe_activity_changes(
            self.format,
            &transcripts.root(),
            &transcripts.resources,
            None,
            &changed.iter().map(PathBuf::from).collect::<Vec<_>>(),
            cursors,
            ActivityLimits::default(),
        )
    }

    pub(super) fn an_appended_load_is_reported_once(&self) -> Result<()> {
        let transcripts = self.written(&[1])?;
        let first = self.scan(&transcripts, None)?;
        assert_eq!((first.sessions.len(), first.events.len()), (1, 1));
        let again = self.scan(&transcripts, None)?;
        assert_eq!(again.events, first.events, "a rescan keeps each load's key");
        assert_eq!(again.sessions, first.sessions);

        let path = transcripts.root().join(self.session);
        let content = lines(&self.records(&transcripts, &[1, 2]));
        fs::write(&path, &content).map_err(io(&path))?;
        let appended = self.changes(&transcripts, &[self.session], &first.file_cursors)?;

        assert_eq!(appended.events.len(), 1);
        assert_ne!(appended.events[0].event_key, first.events[0].event_key);
        assert!(
            appended.sessions.is_empty(),
            "the session was counted already"
        );
        assert!(
            appended.bytes_scanned < content.len() as u64,
            "only the appended tail is read"
        );
        assert_eq!(appended.file_cursors[0].offset, content.len() as u64);
        Ok(())
    }

    /// However a transcript's bytes arrive, reading each change reports what one full scan does.
    #[allow(clippy::unnecessary_wraps)] // The macro calls every promise the same way.
    pub(super) fn changes_add_up_to_a_full_scan(&self) -> Result<()> {
        let arrivals = (
            proptest::collection::vec(1..30_u32, 0..5),
            proptest::collection::vec(proptest::arbitrary::any::<proptest::sample::Index>(), 0..5),
        );
        proptest::test_runner::TestRunner::default()
            .run(&arrivals, |(minutes, cuts)| {
                let transcripts = self.written(&[])?;
                let path = transcripts.root().join(self.session);
                let content = lines(&self.records(&transcripts, &minutes));
                let mut cuts = cuts
                    .iter()
                    .map(|cut| cut.index(content.len()))
                    .chain([content.len()])
                    .collect::<Vec<_>>();
                cuts.sort_unstable();

                let mut cursors = Vec::new();
                let mut events = BTreeMap::new();
                let mut sessions = Vec::new();
                let mut file = fs::File::create(&path).map_err(io(&path))?;
                let mut written = 0;
                for cut in cuts {
                    file.write_all(&content.as_bytes()[written..cut])
                        .map_err(io(&path))?;
                    written = cut;
                    let changed = self.changes(&transcripts, &[self.session], &cursors)?;
                    prop_assert!(!changed.truncated);
                    events.extend(by_key(&changed, self.dated_by_file));
                    for session in &changed.sessions {
                        if !sessions.contains(session) {
                            sessions.push(session.clone());
                        }
                    }
                    cursors = changed.file_cursors;
                }
                let full = self.scan(&transcripts, None)?;
                prop_assert_eq!(events, by_key(&full, self.dated_by_file));
                if self.dated_by_file {
                    prop_assert_eq!(sessions.is_empty(), full.sessions.is_empty());
                } else {
                    prop_assert_eq!(sessions, full.sessions);
                }
                Ok(())
            })
            .unwrap_or_else(|error| panic!("{error}"));
        Ok(())
    }

    pub(super) fn other_files_are_not_read(&self) -> Result<()> {
        let transcripts = self.written(&[1])?;
        for stray in self.strays {
            write_jsonl(
                &transcripts.root(),
                stray,
                &self.records(&transcripts, &[2]),
            )?;
        }

        let scanned = self.scan(&transcripts, None)?;
        assert_eq!((scanned.files_scanned, scanned.events.len()), (1, 1));
        assert_eq!(scanned.sessions.len(), 1);
        assert_eq!(scanned.sessions[0].relative_path, self.session);

        let changed = self.changes(&transcripts, self.ignored_changes, &[])?;
        assert_eq!((changed.files_scanned, changed.events.len()), (0, 0));
        Ok(())
    }

    pub(super) fn malformed_lines_are_skipped(&self) -> Result<()> {
        let transcripts = self.written(&[])?;
        let path = transcripts.root().join(self.session);
        let content = format!(
            "{{not json\n{}plain text\n{{}}\n{}",
            lines(&[(self.opening)()]),
            lines(&[(self.load)(1, &transcripts.skill)])
        );
        fs::write(&path, content).map_err(io(&path))?;

        let report = self.scan(&transcripts, None)?;
        assert_eq!((report.sessions.len(), report.events.len()), (1, 1));
        assert!(report.cycle_complete());
        Ok(())
    }

    pub(super) fn only_undated_loads_are_reported_from_before_the_window(&self) -> Result<()> {
        let transcripts = self.written(&[1, 30])?;
        let all = self.scan(&transcripts, None)?;
        assert_eq!(all.events.len(), 2);

        let (since_ms, expected) = if self.dated_by_file {
            // Written to since, so it is read. No record says which loads are older, so all are
            // reported at the file's date, and the activity ledger drops those before its start.
            let hour_ms = 60 * 60 * 1_000;
            let dated_ms = all.events[0].observed_at_ms;
            transcripts.set_modified(self.session, dated_ms + 2 * hour_ms)?;
            (dated_ms + hour_ms, vec![dated_ms; 2])
        } else {
            (millis(&at(10)), vec![millis(&at(30))])
        };
        let report = self.scan(&transcripts, Some(since_ms))?;
        assert_eq!(report.files_scanned, 1);
        assert_eq!(
            report
                .events
                .iter()
                .map(|event| event.observed_at_ms)
                .collect::<Vec<_>>(),
            expected
        );
        Ok(())
    }

    pub(super) fn a_transcript_from_before_the_window_is_not_opened(&self) -> Result<()> {
        let transcripts = self.written(&[1])?;
        transcripts.set_modified(self.session, millis(&format!("{DAY}T23:00:00Z")))?;
        for (since, opened) in [
            (format!("{DAY}T22:00:00Z"), 1),
            ("2026-01-21T00:00:00Z".to_owned(), 0),
        ] {
            let report = self.scan(&transcripts, Some(millis(&since)))?;
            assert_eq!(report.files_scanned, opened, "since {since}");
        }
        Ok(())
    }
}

impl Transcripts {
    fn root(&self) -> PathBuf {
        self.directory.path().join("transcripts")
    }

    fn set_modified(&self, relative: &str, at_ms: i64) -> Result<()> {
        let path = self.root().join(relative);
        let modified: SystemTime = UNIX_EPOCH + Duration::from_millis(at_ms.unsigned_abs());
        fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|file| file.set_modified(modified))
            .map_err(io(&path))
    }
}

/// One module per format, one test per promise. The `match` has no wildcard, so a new format does
/// not compile until it is listed.
macro_rules! format_contract_tests {
    ($($module:ident: $variant:ident => $contract:path,)+) => {
        #[test]
        fn each_format_declares_its_own_contract() {
            for contract in [$(&$contract),+] {
                let declared = match contract.format {
                    $(TranscriptFormat::$variant => $contract.session,)+
                };
                assert_eq!(contract.session, declared);
            }
        }

        $(mod $module {
            use super::*;

            format_contract_tests!(@promises $contract:
                an_appended_load_is_reported_once,
                changes_add_up_to_a_full_scan,
                other_files_are_not_read,
                malformed_lines_are_skipped,
                only_undated_loads_are_reported_from_before_the_window,
                a_transcript_from_before_the_window_is_not_opened,
            );
        })+
    };
    (@promises $contract:path: $($promise:ident,)+) => {
        $(#[test]
        fn $promise() -> Result<()> {
            $contract.$promise()
        })+
    };
}

format_contract_tests! {
    codex: CodexRollout => crate::activity::tests::CONTRACT,
    claude: ClaudeCodeProjects => crate::activity::claude_tests::CONTRACT,
    cursor: CursorAgentTranscripts => crate::activity::cursor_tests::CONTRACT,
    pi: PiSessions => crate::activity::pi_tests::CONTRACT,
}
