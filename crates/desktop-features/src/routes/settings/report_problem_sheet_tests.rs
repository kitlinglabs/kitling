//! The Report a problem sheet reads the logs off the foreground, shows and sends them redacted,
//! and opens the issue through the Host's browser port, with a long report on the clipboard.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use desktop_app::help::{HelpFiles, UncleanExit};
use desktop_app::host::Host;
use gpui::{AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use gpui_component::input::InputEvent;

use super::{ReportProblemSheet, ReportTrigger, open};
use crate::routes::settings::help_presenters::{
    BROWSER_UNAVAILABLE, COPIED_REPORT, COPY_REPORT, DELIVERY_ERROR, OPEN_GITHUB_ISSUE,
    PREVIEW_DIAGNOSTICS, issue_link,
};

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
    let sheet = cx
        .update(|window, cx| open(None, trigger, window, cx))
        .unwrap_or_else(|| panic!("the sheet opens"));
    cx.run_until_parked();
    sheet
}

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
    assert!(lines[0].ends_with(", macOS 26.1"), "{lines:?}");
    assert_eq!(
        lines.last().map(String::as_str),
        Some("Last warning: failed to read: permission denied at ~/.codex")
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
            panic: None,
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

#[gpui::test]
fn a_recorded_panic_appears_as_last_error_even_when_logs_missed_it(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: vec![WARNING.to_owned()],
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    let sheet = open_sheet(
        Some(ReportTrigger::UnexpectedQuit(UncleanExit {
            session_id: "s-panic".to_owned(),
            panic: Some(
                "Rust panic observed at /Users/sam/src/kitling.rs:42:9 (thread main)".to_owned(),
            ),
        })),
        cx,
    );
    let lines = cx.update(|_, cx| sheet.read(cx).diagnostics_lines());
    assert_eq!(
        lines.last().map(String::as_str),
        Some("Last error: Rust panic observed at ~/src/kitling.rs:42:9 (thread main)")
    );
}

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
    assert_eq!(
        crate::test_harness::dialog_layers(cx),
        0,
        "the sheet closed"
    );
}

fn labels(cx: &mut VisualTestContext) -> Vec<String> {
    crate::test_harness::settle(cx);
    let mut out = Vec::new();
    for handle in crate::test_harness::sheet_chain(cx) {
        if let Ok(nodes) = cx.cx.update_window(handle, |_, window, cx| {
            window.draw(cx).clear(cx);
            gpui_base::test_support::snapshots(window)
                .iter()
                .filter_map(|node| node.label().map(str::to_owned))
                .collect::<Vec<_>>()
        }) {
            out.extend(nodes);
        }
    }
    out
}

fn click(label: &str, cx: &mut VisualTestContext) {
    crate::test_harness::redraw(cx);
    for handle in crate::test_harness::sheet_chain(cx).into_iter().rev() {
        if let Ok(Some(center)) = cx.cx.update_window(handle, |_, window, _| {
            gpui_base::test_support::snapshots(window)
                .iter()
                .find(|node| node.label() == Some(label))
                .map(|node| node.bounds().center())
        }) {
            let _ = cx.cx.update_window(handle, |_, window, cx| {
                window.dispatch_event(
                    gpui::PlatformInput::MouseDown(gpui::MouseDownEvent {
                        position: center,
                        button: gpui::MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
                window.dispatch_event(
                    gpui::PlatformInput::MouseUp(gpui::MouseUpEvent {
                        position: center,
                        button: gpui::MouseButton::Left,
                        click_count: 1,
                        ..Default::default()
                    }),
                    cx,
                );
            });
            crate::test_harness::settle(cx);
            return;
        }
    }
    panic!("no {label}");
}

#[gpui::test]
fn a_browser_that_cannot_open_keeps_the_report(cx: &mut TestAppContext) {
    let (cx, _) = window(
        Arc::new(FakeHelp {
            lines: Vec::new(),
            sessions: Mutex::default(),
        }),
        cx,
    );
    cx.update(|_, cx| {
        Host {
            open_browser: Arc::new(|_: &str| {
                Err(desktop_app::account::AccountClientError::BrowserUnavailable)
            }),
            ..Host::get(cx)
        }
        .install(cx);
    });
    let sheet = open_sheet(None, cx);
    let description = sheet.read_with(cx, |sheet, _| sheet.description.clone());
    description.update_in(cx, |description, window, cx| {
        description.set_value("It broke", window, cx);
    });

    click(OPEN_GITHUB_ISSUE, cx);

    assert_eq!(crate::test_harness::dialog_layers(cx), 1, "the sheet stays");
    assert!(
        labels(cx).iter().any(|label| label == BROWSER_UNAVAILABLE),
        "it says why"
    );
    click(COPY_REPORT, cx);
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert!(
        copied
            .as_deref()
            .is_some_and(|report| report.contains("It broke")),
        "{copied:?}"
    );
}

#[gpui::test]
fn the_pill_names_what_happened_only_when_opened_from_a_toast(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: Vec::new(),
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    open_sheet(None, cx);
    assert!(!labels(cx).iter().any(|label| label == DELIVERY_ERROR));
    if let Some(sheet) = crate::test_harness::topmost_sheet(cx) {
        let _ = cx.cx.update(|app| app.remove_sheet(sheet));
    }
    crate::test_harness::settle(cx);
    open_sheet(Some(ReportTrigger::DeliveryError), cx);
    assert!(labels(cx).iter().any(|label| label == DELIVERY_ERROR));
}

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
            "Kitling {}, macOS 26.1, last warning, 1 log line",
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
    assert_eq!(crate::test_harness::dialog_layers(cx), 1, "still open");

    if let Some(sheet_window) = crate::test_harness::topmost_sheet(cx) {
        let field = cx
            .cx
            .update(|app| sheet.read(app).description.focus_handle(app));
        let _ = cx.cx.update_window(sheet_window, |_, window, cx| {
            field.focus(window, cx);
        });
    }
    cx.simulate_input("It froze");
    assert!(labels(cx).iter().any(|label| label == COPY_REPORT));
}

#[gpui::test]
fn the_description_has_the_caret_as_the_sheet_opens(cx: &mut TestAppContext) {
    let help = Arc::new(FakeHelp {
        lines: Vec::new(),
        sessions: Mutex::default(),
    });
    let (cx, _) = window(help, cx);
    let focused = Rc::new(Cell::new(false));
    let seen = Rc::clone(&focused);
    cx.update(|window, cx| {
        let sheet = open(None, None, window, cx).unwrap_or_else(|| panic!("the sheet opens"));
        let description = sheet.read(cx).description.clone();
        cx.subscribe(&description, move |_, event, _| {
            if matches!(event, InputEvent::Focus) {
                seen.set(true);
            }
        })
        .detach();
    });
    cx.run_until_parked();
    assert!(
        focused.get(),
        "the description never took focus in the sheet"
    );
}
