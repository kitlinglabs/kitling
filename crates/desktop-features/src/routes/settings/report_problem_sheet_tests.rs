//! The Report a problem sheet reads the logs off the foreground, shows and sends them redacted,
//! and opens the issue through the Host's browser port, with a long report on the clipboard.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use desktop_app::help::{HelpFiles, UncleanExit};
use desktop_app::host::Host;
use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};

use super::{ReportProblemSheet, ReportTrigger, open};
use crate::routes::settings::help_presenters::{
    COPIED_REPORT, COPY_REPORT, DELIVERY_ERROR, PREVIEW_DIAGNOSTICS, issue_link,
};

/// Logs with fixed lines, recording which session each read asked for.
struct FakeHelp {
    lines: Vec<String>,
    sessions: Mutex<Vec<Option<String>>>,
}

impl HelpFiles for FakeHelp {
    fn log_lines(&self, session: Option<&str>, limit: usize) -> Vec<String> {
        self.sessions
            .lock()
            .unwrap_or_else(|error| panic!("{error}"))
            .push(session.map(str::to_owned));
        self.lines[self.lines.len().saturating_sub(limit)..].to_vec()
    }

    fn save_logs(&self, _: chrono::NaiveDate) -> Result<PathBuf, String> {
        Err("not here".to_owned())
    }

    fn system_version(&self) -> Option<String> {
        Some("26.1".to_owned())
    }

    fn home(&self) -> Option<PathBuf> {
        Some(PathBuf::from("/Users/sam"))
    }

    fn show_in_finder(&self, _: &std::path::Path) {}
}

const WARNING: &str = r#"{"timestamp":"2026-11-30T10:00:00Z","level":"WARN","fields":{"message":"failed to read","error":"permission denied at /Users/sam/.codex","token":"t0p-s3cret"},"target":"kitling"}"#;

/// The app's window under a `Root` with `help` and a browser that records what it opens.
fn window(
    help: Arc<FakeHelp>,
    cx: &mut TestAppContext,
) -> (&mut VisualTestContext, Arc<Mutex<Vec<String>>>) {
    cx.update(crate::verify::mount::init);
    let opened = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&opened);
    cx.update(|cx| {
        Host {
            help,
            open_browser: Arc::new(move |url: &str| {
                record
                    .lock()
                    .unwrap_or_else(|error| panic!("{error}"))
                    .push(url.to_owned());
                Ok(())
            }),
            ..Host::inert()
        }
        .install(cx);
    });
    // The shell's window: a bare Root draws the sheet without registering its elements.
    let (_, cx) = crate::test_harness::root_shell_window(cx);
    (cx, opened)
}

fn open_sheet(
    trigger: Option<ReportTrigger>,
    cx: &mut VisualTestContext,
) -> Entity<ReportProblemSheet> {
    let sheet = cx.update(|window, cx| open(None, trigger, window, cx));
    cx.run_until_parked();
    sheet
}

/// What goes with the report is redacted, shown, and sent: the last problem names `~`, the
/// log lines read as text without the token, and they go only while included.
#[gpui::test]
fn the_report_carries_redacted_logs_only_while_included(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: vec![WARNING.to_owned()],
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    let sheet = open_sheet(None, cx);
    let (lines, report) = cx.update(|_, cx| {
        let sheet = sheet.read(cx);
        (sheet.diagnostics_lines(), sheet.report(cx))
    });
    assert!(lines[0].ends_with("· macOS 26.1"), "{lines:?}");
    assert_eq!(
        lines.last().map(String::as_str),
        Some("Last error: failed to read: permission denied at ~/.codex")
    );
    assert!(
        report.contains(
            "2026-11-30T10:00:00Z WARN kitling: failed to read error=permission denied at ~/.codex token=***"
        ),
        "{report}"
    );
    assert!(
        !report.contains("t0p-s3cret") && !report.contains("/Users/sam"),
        "{report}"
    );

    cx.update(|_, cx| sheet.update(cx, |sheet, _| sheet.include_logs = false));
    let report = cx.update(|_, cx| sheet.read(cx).report(cx));
    assert!(!report.contains("log lines"), "{report}");
}

/// Report problem on the unexpected-quit toast reads that session's lines; Report from About
/// reads the latest.
#[gpui::test]
fn a_crash_report_reads_that_sessions_lines(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: Vec::new(),
        sessions: Mutex::default(),
    });
    let (cx, _) = window(Arc::clone(&help), cx);
    open_sheet(
        Some(ReportTrigger::UnexpectedQuit(UncleanExit {
            session_id: "s-1".to_owned(),
        })),
        cx,
    );
    open_sheet(None, cx);
    assert_eq!(
        *help
            .sessions
            .lock()
            .unwrap_or_else(|error| panic!("{error}")),
        vec![Some("s-1".to_owned()), None]
    );
}

/// Open GitHub issue opens the prefilled link in the browser and closes the sheet; a report too
/// long for a link is on the clipboard and the issue says to paste it.
#[gpui::test]
fn a_long_report_opens_an_issue_that_says_to_paste_it(cx: &mut TestAppContext) {
    let long_line = format!(
        r#"{{"level":"INFO","fields":{{"message":"{}"}}}}"#,
        "x".repeat(80)
    );
    let help = Arc::new(FakeHelp {
        lines: vec![long_line; 200],
        sessions: Mutex::default(),
    });
    let (cx, opened) = window(help, cx);
    let sheet = open_sheet(None, cx);
    let report = cx.update(|_, cx| sheet.read(cx).report(cx));
    cx.update(|window, cx| sheet.update(cx, |sheet, cx| sheet.open_issue(window, cx)));
    cx.run_until_parked();

    assert_eq!(
        *opened.lock().unwrap_or_else(|error| panic!("{error}")),
        vec![issue_link("", &report).url]
    );
    assert_eq!(
        issue_link("", &report).clipboard.as_deref(),
        Some(report.as_str()),
        "the report is too long for a link"
    );
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(report)
    );
    assert!(
        !cx.update(gpui_component::WindowExt::has_active_dialog),
        "the sheet closed"
    );
}

/// The labels the sheet and its footer draw, in order.
fn labels(cx: &mut VisualTestContext) -> Vec<String> {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect()
    })
}

fn click(label: &str, cx: &mut VisualTestContext) {
    let center = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .find(|node| node.label() == Some(label))
            .unwrap_or_else(|| panic!("no {label}"))
            .bounds()
            .center()
    });
    cx.simulate_click(center, gpui::Modifiers::default());
    cx.run_until_parked();
}

/// The pill names what the sheet was opened from; from Help there is none.
#[gpui::test]
fn the_pill_names_what_happened_only_when_opened_from_a_toast(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: Vec::new(),
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    open_sheet(None, cx);
    assert!(!labels(cx).iter().any(|label| label == DELIVERY_ERROR));
    cx.update(gpui_component::WindowExt::close_dialog);
    open_sheet(Some(ReportTrigger::DeliveryError), cx);
    assert!(labels(cx).iter().any(|label| label == DELIVERY_ERROR));
}

/// The diagnostics are one row until Preview shows every line.
#[gpui::test]
fn the_diagnostics_are_one_row_until_previewed(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: vec![WARNING.to_owned()],
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    let sheet = open_sheet(None, cx);
    let shown = labels(cx);
    let summary = cx.update(|_, cx| sheet.read(cx).diagnostics_summary());
    assert_eq!(
        summary,
        format!(
            "Kitling {}, macOS 26.1, last error, 1 log line",
            super::VERSION
        )
    );
    assert!(
        shown.contains(&format!("Diagnostics included: {summary}")),
        "{shown:?}"
    );
    let first = cx.update(|_, cx| sheet.read(cx).diagnostics_lines()[0].clone());
    assert!(!shown.contains(&first), "collapsed");
    click(PREVIEW_DIAGNOSTICS, cx);
    assert!(labels(cx).contains(&first), "previewed");
}

/// Copy report puts the report on the clipboard and says Copied until the report changes.
#[gpui::test]
fn copy_report_says_copied_until_the_report_changes(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: Vec::new(),
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    let sheet = open_sheet(None, cx);
    click(COPY_REPORT, cx);
    let report = cx.update(|_, cx| sheet.read(cx).report(cx));
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(report)
    );
    let shown = labels(cx);
    assert!(
        shown.iter().any(|label| label == COPIED_REPORT),
        "{shown:?}"
    );
    assert!(
        cx.update(gpui_component::WindowExt::has_active_dialog),
        "still open"
    );

    cx.update(|window, cx| {
        let field = sheet.read(cx).description.focus_handle(cx);
        field.focus(window, cx);
    });
    cx.simulate_input("It froze");
    assert!(labels(cx).iter().any(|label| label == COPY_REPORT));
}
