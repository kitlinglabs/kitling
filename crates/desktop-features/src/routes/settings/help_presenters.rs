//! The copy of Help (docs/library-control-plan.md, Phase 7; wireframes L9–L11): About's What's
//! new and Help rows, the Report a problem sheet and the issue it opens, the crash notice, and
//! What's new.

use std::fmt::Write as _;

/// About: the What's new row's title.
#[must_use]
pub(crate) fn whats_new_row_title(version: &str) -> String {
    format!("What’s new in {version}")
}

/// About: the What's new row's description.
#[must_use]
pub(crate) fn released_on(released: &str) -> String {
    format!("Released {released}.")
}

pub(crate) const SHOW: &str = "Show";
pub(crate) const HIDE: &str = "Hide";
pub(crate) const HELP: &str = "Help";
pub(crate) const REPORT_A_PROBLEM: &str = "Report a problem";
pub(crate) const REPORT_A_PROBLEM_DESCRIPTION: &str = "Starts a GitHub issue with your Mac’s version, Kitling’s version and recent log lines. You see it all first.";
pub(crate) const REPORT: &str = "Report";
pub(crate) const LOGS: &str = "Logs";
pub(crate) const LOGS_DESCRIPTION: &str =
    "Saves the last 3 days of logs as one zip. Your home folder shows as ~ and tokens are removed.";
pub(crate) const SAVE_LOGS: &str = "Save logs";
pub(crate) const SAVING: &str = "Saving";
pub(crate) const SAVED_TO_DOWNLOADS: &str = "Saved to Downloads.";
pub(crate) const SHOW_IN_FINDER: &str = "Show in Finder";

/// The Report a problem sheet.
pub(crate) const DESCRIPTION_PLACEHOLDER: &str = "What happened, and what did you expect?";
pub(crate) const DESCRIPTION_LABEL: &str = "What happened";
/// The diagnostics' disclosure row, and its Preview and Hide as announced.
pub(crate) const DIAGNOSTICS_INCLUDED: &str = "Diagnostics included";
pub(crate) const PREVIEW: &str = "Preview";
pub(crate) const PREVIEW_DIAGNOSTICS: &str = "Preview diagnostics";
pub(crate) const HIDE_DIAGNOSTICS: &str = "Hide diagnostics";
pub(crate) const INCLUDE_LOG_LINES: &str = "Include the last 200 log lines";
pub(crate) const LOG_LINES: &str = "Log lines";
pub(crate) const NO_LOG_LINES: &str = "No log lines yet.";
/// The Show and Hide beside "Include the last 200 log lines", as announced.
pub(crate) const SHOW_LOG_LINES: &str = "Show log lines";
pub(crate) const HIDE_LOG_LINES: &str = "Hide log lines";
pub(crate) const READING_LOG_LINES: &str = "Reading the logs";
pub(crate) const PUBLIC_NOTE: &str =
    "GitHub issues are public. Your skills’ names and contents are never included.";
/// The footer's way to send the report privately, and what it says once it has.
pub(crate) const COPY_REPORT: &str = "Copy report";
pub(crate) const COPIED_REPORT: &str = "Copied";
pub(crate) const CANCEL: &str = "Cancel";
pub(crate) const OPEN_GITHUB_ISSUE: &str = "Open GitHub issue";
pub(crate) const ON_CLIPBOARD: &str = "The report is on your clipboard. Paste it into the issue.";
pub(crate) const BROWSER_UNAVAILABLE: &str =
    "Kitling couldn’t open your browser. Copy the report instead.";

/// The problem toast: Kitling quit unexpectedly, or a change didn't reach a harness.
pub(crate) const QUIT_UNEXPECTEDLY: &str = "Kitling quit unexpectedly last time.";
pub(crate) const REPORT_PROBLEM: &str = "Report problem";

/// The pill atop the sheet that says what it was opened from.
pub(crate) const UNEXPECTED_QUIT: &str = "Unexpected quit";
pub(crate) const DELIVERY_ERROR: &str = "Delivery error";

/// What's new.
#[must_use]
pub(crate) fn whats_new_title(version: &str) -> String {
    format!("What’s new in Kitling {version}")
}
pub(crate) const READ_ALL_CHANGES: &str = "Read all changes";
pub(crate) const DONE: &str = "Done";

/// Where a new issue is opened.
pub(crate) const NEW_ISSUE_URL: &str = "https://github.com/kitling/releases/issues/new";

/// A release's notes on `kitling/releases`.
#[must_use]
pub(crate) fn release_notes_url(version: &str) -> String {
    format!("https://github.com/kitling/releases/releases/tag/v{version}")
}

/// The longest new-issue link opened; a longer report goes to the clipboard instead. Browsers
/// and GitHub refuse links much past 8 KB.
pub(crate) const ISSUE_URL_LIMIT: usize = 7_500;

/// The issue body when the report is too long for a link.
pub(crate) const PASTE_HERE: &str =
    "The report was too long for a link, so Kitling put it on your clipboard. Paste it here.";

/// What a report says about this Mac and its Library: never a Resource's name or contents.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Diagnostics {
    /// Kitling's version.
    pub(crate) version: String,
    /// The processor, as macOS names it (`arm64`).
    pub(crate) arch: String,
    pub(crate) macos: Option<String>,
    pub(crate) schema: u32,
    /// How many Resources and Projects, once the Library's status is read.
    pub(crate) counts: Option<(usize, usize)>,
    /// The AI harnesses that get the Library, by name, each with its version when known.
    pub(crate) harnesses: Vec<(String, Option<String>)>,
    /// The newest error or warning in the logs, redacted.
    pub(crate) last_error: Option<String>,
}

/// The processor as macOS names it: Rust's `aarch64` is `arm64`.
#[must_use]
pub(crate) fn arch_label(arch: &str) -> String {
    match arch {
        "aarch64" => "arm64".to_owned(),
        other => other.to_owned(),
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The "Sent with it" block, one line each.
#[must_use]
pub(crate) fn diagnostics_lines(diagnostics: &Diagnostics) -> Vec<String> {
    let mut kitling = format!("Kitling {} ({})", diagnostics.version, diagnostics.arch);
    if let Some(macos) = &diagnostics.macos {
        let _ = write!(kitling, " · macOS {macos}");
    }
    let mut library = format!("Library schema {}", diagnostics.schema);
    if let Some((resources, projects)) = diagnostics.counts {
        let _ = write!(
            library,
            " · {} · {}",
            counted(resources, "resource", "resources"),
            counted(projects, "project", "projects")
        );
    }
    let harnesses = if diagnostics.harnesses.is_empty() {
        "none".to_owned()
    } else {
        diagnostics
            .harnesses
            .iter()
            .map(|(name, version)| {
                version
                    .as_ref()
                    .map_or_else(|| name.clone(), |version| format!("{name} {version}"))
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut lines = vec![kitling, library, format!("AI harnesses: {harnesses}")];
    if let Some(error) = &diagnostics.last_error {
        lines.push(format!("Last error: {error}"));
    }
    lines
}

/// The diagnostics' disclosure row, collapsed: "Kitling 0.2.0, macOS 26.1, last error, 200 log
/// lines". `log_lines` is how many go with it, `None` when they don't.
#[must_use]
pub(crate) fn diagnostics_summary(diagnostics: &Diagnostics, log_lines: Option<usize>) -> String {
    let mut parts = vec![format!("Kitling {}", diagnostics.version)];
    if let Some(macos) = &diagnostics.macos {
        parts.push(format!("macOS {macos}"));
    }
    if diagnostics.last_error.is_some() {
        parts.push("last error".to_owned());
    }
    if let Some(count) = log_lines.filter(|count| *count > 0) {
        parts.push(counted(count, "log line", "log lines"));
    }
    parts.join(", ")
}

/// The issue's text: what the person wrote, the diagnostics, and (when included) the log
/// lines, each block fenced so GitHub shows it as written.
#[must_use]
pub(crate) fn report_text(
    description: &str,
    diagnostics: &[String],
    log_lines: Option<&[String]>,
) -> String {
    let mut text = String::new();
    let description = description.trim();
    if !description.is_empty() {
        text.push_str(description);
        text.push_str("\n\n");
    }
    text.push_str("### Sent with it\n\n```\n");
    for line in diagnostics {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str("```\n");
    if let Some(lines) = log_lines {
        let _ = write!(
            text,
            "\n<details><summary>Last {} log lines</summary>\n\n```\n",
            lines.len()
        );
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        text.push_str("```\n\n</details>\n");
    }
    text
}

/// The issue's title: the description's first line, cut to 80 characters; empty without one.
#[must_use]
pub(crate) fn issue_title(description: &str) -> String {
    const MOST: usize = 80;
    let first = description.trim().lines().next().unwrap_or_default().trim();
    if first.chars().count() <= MOST {
        return first.to_owned();
    }
    let mut cut = first.chars().take(MOST - 1).collect::<String>();
    cut.push('…');
    cut
}

/// The new-issue link Open GitHub issue opens, and what goes on the clipboard first when the
/// report is too long for it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IssueLink {
    pub(crate) url: String,
    pub(crate) clipboard: Option<String>,
}

/// A new issue on `kitling/releases` titled `title`, with `body` in the link; past
/// [`ISSUE_URL_LIMIT`] bytes the body goes to the clipboard and the issue says to paste it.
#[must_use]
pub(crate) fn issue_link(title: &str, body: &str) -> IssueLink {
    let url = |body: &str| {
        format!(
            "{NEW_ISSUE_URL}?title={}&body={}",
            percent_encoded(title),
            percent_encoded(body)
        )
    };
    let full = url(body);
    if full.len() <= ISSUE_URL_LIMIT {
        return IssueLink {
            url: full,
            clipboard: None,
        };
    }
    IssueLink {
        url: url(PASTE_HERE),
        clipboard: Some(body.to_owned()),
    }
}

/// `text` as a URL query value: every byte but the unreserved ones (`A–Z a–z 0–9 - . _ ~`) as
/// `%XX`.
fn percent_encoded(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostics() -> Diagnostics {
        Diagnostics {
            version: "0.2.0".to_owned(),
            arch: arch_label("aarch64"),
            macos: Some("26.1".to_owned()),
            schema: 31,
            counts: Some((11, 2)),
            harnesses: vec![
                ("Claude Code".to_owned(), Some("2.1.330".to_owned())),
                ("Codex".to_owned(), None),
            ],
            last_error: Some("Couldn't read Codex's folder (~/.codex)".to_owned()),
        }
    }

    /// The block names versions, schema, counts and harnesses, never a Resource; what isn't
    /// known is left out.
    #[test]
    fn the_diagnostics_block_says_what_is_known() {
        assert_eq!(
            diagnostics_lines(&diagnostics()),
            [
                "Kitling 0.2.0 (arm64) · macOS 26.1",
                "Library schema 31 · 11 resources · 2 projects",
                "AI harnesses: Claude Code 2.1.330, Codex",
                "Last error: Couldn't read Codex's folder (~/.codex)",
            ]
        );
        let unknown = Diagnostics {
            macos: None,
            counts: Some((1, 1)),
            harnesses: Vec::new(),
            last_error: None,
            ..diagnostics()
        };
        assert_eq!(
            diagnostics_lines(&unknown),
            [
                "Kitling 0.2.0 (arm64)",
                "Library schema 31 · 1 resource · 1 project",
                "AI harnesses: none",
            ]
        );
    }

    /// The collapsed row names versions, whether the last error goes, and how many log lines.
    #[test]
    fn the_diagnostics_summary_says_what_goes() {
        assert_eq!(
            diagnostics_summary(&diagnostics(), Some(200)),
            "Kitling 0.2.0, macOS 26.1, last error, 200 log lines"
        );
        let unknown = Diagnostics {
            macos: None,
            last_error: None,
            ..diagnostics()
        };
        assert_eq!(
            diagnostics_summary(&unknown, Some(1)),
            "Kitling 0.2.0, 1 log line"
        );
        assert_eq!(diagnostics_summary(&unknown, Some(0)), "Kitling 0.2.0");
        assert_eq!(diagnostics_summary(&unknown, None), "Kitling 0.2.0");
    }

    /// The description leads, then the fenced diagnostics, then the log lines when included.
    #[test]
    fn the_report_text_fences_what_goes_with_it() {
        let lines = ["Kitling 0.2.0 (arm64)".to_owned()];
        assert_eq!(
            report_text("  It froze.\n", &lines, None),
            "It froze.\n\n### Sent with it\n\n```\nKitling 0.2.0 (arm64)\n```\n"
        );
        assert_eq!(
            report_text("", &lines, Some(&["a".to_owned(), "b".to_owned()])),
            "### Sent with it\n\n```\nKitling 0.2.0 (arm64)\n```\n\n<details><summary>Last 2 log lines</summary>\n\n```\na\nb\n```\n\n</details>\n"
        );
    }

    #[test]
    fn the_title_is_the_descriptions_first_line() {
        assert_eq!(issue_title("Sync stopped\nmore detail"), "Sync stopped");
        assert_eq!(issue_title("   "), "");
        let long = "x".repeat(100);
        assert_eq!(issue_title(&long).chars().count(), 80);
        assert!(issue_title(&long).ends_with('…'));
    }

    /// A short report travels in the link, encoded; a long one goes to the clipboard and the
    /// issue says to paste it.
    #[test]
    fn a_report_too_long_for_a_link_goes_to_the_clipboard() {
        let short = issue_link("It froze", "a b&c=d\n~é");
        assert_eq!(
            short,
            IssueLink {
                url: "https://github.com/kitling/releases/issues/new?title=It%20froze&body=a%20b%26c%3Dd%0A~%C3%A9".to_owned(),
                clipboard: None,
            }
        );
        let body = "line\n".repeat(2_000);
        let long = issue_link("", &body);
        assert_eq!(long.clipboard.as_deref(), Some(body.as_str()));
        assert_eq!(
            long.url,
            format!(
                "{NEW_ISSUE_URL}?title=&body={}",
                percent_encoded(PASTE_HERE)
            )
        );
        assert!(long.url.len() <= ISSUE_URL_LIMIT);
    }
}
