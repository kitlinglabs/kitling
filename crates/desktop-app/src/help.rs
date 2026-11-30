//! Help (docs/library-control-plan.md, Phase 7): what a problem report reads from the logs,
//! Save logs, the notice after Kitling quit unexpectedly, and when What's new shows.
//!
//! The log files and the Downloads folder are reached only through [`HelpFiles`], which the
//! composition root installs on [`crate::host::Host`]; with none installed (tests) nothing is
//! read or written. Everything a report or a saved zip carries passes through [`redact`] first.

use std::path::{Path, PathBuf};

use gpui::{App, Global};

/// How many log lines a problem report can include.
pub const REPORT_LOG_LINES: usize = 200;

/// How many days of logs Save logs keeps.
pub const SAVED_LOG_DAYS: u32 = 3;

/// The message of the record that starts every session's logs, with its `session_id`
/// (`apps/desktop/src/infrastructure/logging.rs` writes it).
pub const SESSION_START_MESSAGE: &str = "Kitling logging initialized";

/// The logs, the Downloads folder, and this Mac's version.
pub trait HelpFiles: Send + Sync {
    /// The last `limit` log lines, oldest first, as written; with `session`, only the lines
    /// that session wrote.
    fn log_lines(&self, session: Option<&str>, limit: usize) -> Vec<String>;
    /// Saves the logs of the last [`SAVED_LOG_DAYS`] days, each line through [`redact`], as
    /// `Kitling-logs-<today>.zip` in Downloads, and returns where it went.
    ///
    /// # Errors
    ///
    /// Why nothing was saved, as a sentence for the person.
    fn save_logs(&self, today: chrono::NaiveDate) -> Result<PathBuf, String>;
    /// This Mac's macOS version, such as "26.1".
    fn system_version(&self) -> Option<String>;
    /// The person's home folder, which reports and saved logs spell as `~`.
    fn home(&self) -> Option<PathBuf>;
    /// Shows `path` selected in Finder (Save logs' zip).
    fn show_in_finder(&self, path: &Path);
}

/// Reads and writes nothing: there are no logs, and Save logs says it can't save here.
pub struct InertHelpFiles;

/// What [`InertHelpFiles`] answers Save logs with.
pub const SAVE_LOGS_UNAVAILABLE: &str = "Saving logs isn’t available here.";

impl HelpFiles for InertHelpFiles {
    fn log_lines(&self, _: Option<&str>, _: usize) -> Vec<String> {
        Vec::new()
    }

    fn save_logs(&self, _: chrono::NaiveDate) -> Result<PathBuf, String> {
        Err(SAVE_LOGS_UNAVAILABLE.to_owned())
    }

    fn system_version(&self) -> Option<String> {
        None
    }

    fn home(&self) -> Option<PathBuf> {
        None
    }

    fn show_in_finder(&self, _: &Path) {}
}

/// A session that didn't quit cleanly: it started and never reached the end of shutdown.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UncleanExit {
    /// The session's id, as its first log record carries it.
    pub session_id: String,
}

/// "Kitling quit unexpectedly last time": the session that didn't quit cleanly.
///
/// It waits until the notice is dismissed or reported. The composition root installs it once
/// at launch, so a window that opens later (a launch at login that stays in the menu bar) still
/// shows it.
#[derive(Default)]
pub struct CrashNotice(Option<UncleanExit>);

impl Global for CrashNotice {}

impl CrashNotice {
    /// Installs `previous` as the session to tell the person about.
    pub fn install(previous: Option<UncleanExit>, cx: &mut App) {
        cx.set_global(Self(previous));
    }

    /// The session the notice is about, while it shows.
    #[must_use]
    pub fn pending(cx: &App) -> Option<UncleanExit> {
        cx.try_global::<Self>().and_then(|notice| notice.0.clone())
    }

    /// Dismissed, or reported: no window shows it again.
    pub fn dismiss(cx: &mut App) {
        if Self::pending(cx).is_some() {
            cx.global_mut::<Self>().0 = None;
        }
    }
}

/// Whether What's new shows as a window opens.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WhatsNewAtLaunch {
    /// The first window since an update to a version with notes: show them, and remember the
    /// version as seen.
    Show,
    /// Remember the version as seen without showing anything: a first install, or an update to
    /// a version with no notes.
    Record,
    /// This version was seen already.
    Nothing,
}

/// What a window opening does about What's new, given the version whose notes were last seen
/// (`None`: none ever was, so this is a first install), this build's version, and whether this
/// version has notes.
#[must_use]
pub fn whats_new_at_launch(seen: Option<&str>, current: &str, has_notes: bool) -> WhatsNewAtLaunch {
    match seen {
        Some(seen) if seen == current => WhatsNewAtLaunch::Nothing,
        Some(_) if has_notes => WhatsNewAtLaunch::Show,
        _ => WhatsNewAtLaunch::Record,
    }
}

/// The lines `session` wrote: from the record that started it to the next session's start.
/// Empty when its start isn't among `lines`.
#[must_use]
pub fn session_lines<'a>(lines: &'a [String], session: &str) -> &'a [String] {
    let starts = |line: &String| line.contains(SESSION_START_MESSAGE);
    let field = format!(r#""session_id":"{session}""#);
    let Some(start) = lines
        .iter()
        .position(|line| starts(line) && line.contains(&field))
    else {
        return &[];
    };
    let end = lines[start + 1..]
        .iter()
        .position(starts)
        .map_or(lines.len(), |next| start + 1 + next);
    &lines[start..end]
}

/// `text` safe to hand to someone else.
///
/// The home folder is spelled `~`; URL userinfo, bearer tokens, GitHub tokens, and the values of
/// `authorization`, `token`, `secret`, `password` and `api_key` fields become `***`.
#[must_use]
pub fn redact(text: &str, home: Option<&Path>) -> String {
    let text = domain::trust::redact_userinfo(text);
    let text = home
        .and_then(Path::to_str)
        .filter(|home| home.len() > 1)
        .map_or_else(|| text.clone(), |home| shorten_home(&text, home));
    redact_secrets(&text)
}

/// `text` with every `home` path spelled from `~`. A longer name that only starts like it
/// (`/Users/sam` in `/Users/samuel`) is left alone.
fn shorten_home(text: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find(home) {
        let after = &rest[index + home.len()..];
        let ends = after
            .chars()
            .next()
            .is_none_or(|next| !(next.is_alphanumeric() || matches!(next, '-' | '_' | '.')));
        out.push_str(&rest[..index]);
        out.push_str(if ends { "~" } else { home });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Field names whose values are secrets; a name that ends in one (`access_token`) counts.
const SECRET_KEYS: [&str; 6] = [
    "authorization",
    "password",
    "api_key",
    "apikey",
    "secret",
    "token",
];

/// Prefixes of GitHub's tokens.
const GITHUB_TOKEN_PREFIXES: [&str; 6] = ["github_pat_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_"];

fn redact_secrets(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut index = 0;
    while index < text.len() {
        if let Some((start, end)) = secret_at(&lower, index) {
            out.push_str(&text[copied..start]);
            out.push_str("***");
            copied = end;
            index = end;
            continue;
        }
        index += text[index..].chars().next().map_or(1, char::len_utf8);
    }
    out.push_str(&text[copied..]);
    out
}

/// The end of the value starting at `start`: a quote, an escape, a separator, a space, or a
/// line break.
fn value_end(lower: &str, start: usize) -> usize {
    lower[start..]
        .find(|character: char| {
            character.is_whitespace()
                || matches!(
                    character,
                    '"' | '\'' | '\\' | ',' | ';' | '&' | '}' | ')' | ']'
                )
        })
        .map_or(lower.len(), |end| start + end)
}

/// The byte range of a secret starting at `index` of `lower` (the text in ASCII lowercase,
/// so its byte offsets are the text's), if one does.
fn secret_at(lower: &str, index: usize) -> Option<(usize, usize)> {
    let here = &lower[index..];
    let after_word = index == 0
        || !lower[..index]
            .chars()
            .next_back()
            .is_some_and(|before| before.is_ascii_alphanumeric() || before == '_');
    if after_word && here.starts_with("bearer ") {
        let start = index + "bearer ".len();
        let end = value_end(lower, start);
        return (end > start && &lower[start..end] != "***").then_some((start, end));
    }
    if after_word
        && let Some(prefix) = GITHUB_TOKEN_PREFIXES
            .iter()
            .find(|prefix| here.starts_with(*prefix))
    {
        let length = here
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
            .unwrap_or(here.len());
        return (length >= prefix.len() + 16).then_some((index, index + length));
    }
    let key = SECRET_KEYS.iter().find(|key| here.starts_with(*key))?;
    let mut position = index + key.len();
    let rest = |position: usize| lower[position..].chars().next();
    if matches!(rest(position), Some('"' | '\'')) {
        position += 1;
    }
    while rest(position) == Some(' ') {
        position += 1;
    }
    if !matches!(rest(position), Some('=' | ':')) {
        return None;
    }
    position += 1;
    while rest(position) == Some(' ') {
        position += 1;
    }
    if matches!(rest(position), Some('"' | '\'')) {
        position += 1;
    }
    // An Authorization value is a scheme and its credentials ("Bearer abc"): both go.
    let scheme = if *key == "authorization" {
        ["bearer ", "basic ", "token ", "digest "]
            .iter()
            .find(|scheme| lower[position..].starts_with(*scheme))
            .map_or(0, |scheme| scheme.len())
    } else {
        0
    };
    let end = value_end(lower, position + scheme);
    (end > position + scheme && &lower[position..end] != "***").then_some((position, end))
}

/// One log line as a report shows it: a JSON record reads `time LEVEL target: message
/// key=value …`; anything else as written.
#[must_use]
pub fn readable_log_line(raw: &str) -> String {
    let Ok(serde_json::Value::Object(record)) = serde_json::from_str::<serde_json::Value>(raw)
    else {
        return raw.trim_end().to_owned();
    };
    let text = |key: &str| record.get(key).and_then(serde_json::Value::as_str);
    let mut line = String::new();
    for part in [text("timestamp"), text("level"), text("target")]
        .into_iter()
        .flatten()
    {
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(part);
    }
    line.push(':');
    if let Some(serde_json::Value::Object(fields)) = record.get("fields") {
        if let Some(message) = fields.get("message").and_then(serde_json::Value::as_str) {
            line.push(' ');
            line.push_str(message);
        }
        for (key, value) in fields.iter().filter(|(key, _)| *key != "message") {
            line.push(' ');
            line.push_str(key);
            line.push('=');
            match value {
                serde_json::Value::String(value) => line.push_str(value),
                other => line.push_str(&other.to_string()),
            }
        }
    }
    line
}

/// The newest error or warning among `lines` (JSON records): its message, then its `error`
/// field when it has one.
#[must_use]
pub fn last_problem(lines: &[String]) -> Option<String> {
    lines.iter().rev().find_map(|raw| {
        let record = serde_json::from_str::<serde_json::Value>(raw).ok()?;
        let level = record.get("level")?.as_str()?;
        if !matches!(level, "ERROR" | "WARN") {
            return None;
        }
        let fields = record.get("fields")?;
        let message = fields.get("message")?.as_str()?;
        Some(
            fields
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map_or_else(|| message.to_owned(), |error| format!("{message}: {error}")),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Home is spelled `~` only where the path is home itself; every kind of secret is
    /// replaced, and the text around it is kept.
    #[test]
    fn redaction_shortens_home_and_removes_secrets() {
        let home = Some(Path::new("/Users/sam"));
        let cases = [
            (
                r#"{"path":"/Users/sam/.codex/skills","other":"/Users/samuel/x"}"#,
                r#"{"path":"~/.codex/skills","other":"/Users/samuel/x"}"#,
            ),
            ("home is /Users/sam", "home is ~"),
            (
                "Authorization: Bearer abc.def-123 sent",
                "Authorization: *** sent",
            ),
            (
                r#"{"authorization":"Basic dXNlcjpwYXNz"}"#,
                r#"{"authorization":"***"}"#,
            ),
            ("header bearer abc123 ok", "header bearer *** ok"),
            (
                "https://api.example/cb?code=1&access_token=s3cr3t&x=2",
                "https://api.example/cb?code=1&access_token=***&x=2",
            ),
            (r#""refresh_token": "r-1""#, r#""refresh_token": "***""#),
            ("password=hunter2 next", "password=*** next"),
            ("used ghp_0123456789abcdefABCDEF0123 here", "used *** here"),
            (
                "fetch https://sam:pat@github.com/acme/skills",
                "fetch https://***@github.com/acme/skills",
            ),
            // Not secrets: counts and names that only contain a key.
            (
                r#""tokens":44,"token_count":3"#,
                r#""tokens":44,"token_count":3"#,
            ),
            ("ghp_short", "ghp_short"),
        ];
        for (text, redacted) in cases {
            assert_eq!(redact(text, home), redacted, "{text}");
        }
    }

    /// A session's lines run from its start record to the next session's start; an unknown
    /// session has none.
    #[test]
    fn a_sessions_lines_end_where_the_next_session_starts() {
        let start = |id: &str| {
            format!(r#"{{"fields":{{"message":"{SESSION_START_MESSAGE}","session_id":"{id}"}}}}"#)
        };
        let lines = vec![
            start("a"),
            "a1".to_owned(),
            start("b"),
            "b1".to_owned(),
            "b2".to_owned(),
            start("c"),
            "c1".to_owned(),
        ];
        assert_eq!(session_lines(&lines, "b"), &lines[2..5]);
        assert_eq!(session_lines(&lines, "c"), &lines[5..]);
        assert!(session_lines(&lines, "z").is_empty());
    }

    /// Shown once after an update to a version with notes; a first install, or a version with
    /// none, is only recorded; the same version again does nothing.
    #[test]
    fn whats_new_shows_once_after_an_update_and_never_on_a_first_install() {
        let cases = [
            (None, true, WhatsNewAtLaunch::Record),
            (Some("0.1.0"), true, WhatsNewAtLaunch::Show),
            (Some("0.1.0"), false, WhatsNewAtLaunch::Record),
            (Some("0.2.0"), true, WhatsNewAtLaunch::Nothing),
        ];
        for (seen, has_notes, expected) in cases {
            assert_eq!(
                whats_new_at_launch(seen, "0.2.0", has_notes),
                expected,
                "{seen:?} {has_notes}"
            );
        }
    }

    /// A JSON record reads as one line of text; the newest error or warning is the last
    /// problem, with its error.
    #[test]
    fn log_records_read_as_text_and_the_last_problem_is_found() {
        let warn = r#"{"timestamp":"2026-11-30T10:00:00Z","level":"WARN","fields":{"message":"failed to read a harness folder","error":"permission denied","harness":"codex"},"target":"kitling::harnesses"}"#;
        let info = r#"{"timestamp":"2026-11-30T10:00:01Z","level":"INFO","fields":{"message":"ready","count":2},"target":"kitling"}"#;
        assert_eq!(
            readable_log_line(info),
            "2026-11-30T10:00:01Z INFO kitling: ready count=2"
        );
        assert_eq!(readable_log_line("not json\n"), "not json");
        let lines = vec![warn.to_owned(), info.to_owned()];
        assert_eq!(
            last_problem(&lines).as_deref(),
            Some("failed to read a harness folder: permission denied")
        );
        assert_eq!(last_problem(&lines[1..]), None);
    }

    #[gpui::test]
    fn the_crash_notice_shows_until_it_is_dismissed(cx: &gpui::TestAppContext) {
        let exit = UncleanExit {
            session_id: "s-1".to_owned(),
        };
        cx.update(|cx| {
            assert_eq!(CrashNotice::pending(cx), None, "none installed");
            CrashNotice::install(Some(exit.clone()), cx);
            assert_eq!(CrashNotice::pending(cx), Some(exit));
            CrashNotice::dismiss(cx);
            assert_eq!(CrashNotice::pending(cx), None);
        });
    }
}
