//! The problem toast floats over the window instead of taking a row, stays until it is
//! dismissed, and Report problem opens the sheet with a pill naming what happened.

use desktop_app::help::{CrashNotice, UncleanExit};
use gpui::{TestAppContext, VisualTestContext};
use gpui_base::test_support::{ElementSnapshot, snapshots};

use crate::routes::settings::help_presenters::{
    QUIT_UNEXPECTEDLY, REPORT_PROBLEM, UNEXPECTED_QUIT,
};
use crate::test_harness::{root_shell_window, settle};

const REPORT: &str = "Report problem: Kitling quit unexpectedly last time.";
const DISMISS: &str = "Dismiss notification";

fn crashed(cx: &TestAppContext) {
    cx.update(|cx| {
        CrashNotice::install(
            Some(UncleanExit {
                session_id: "s-1".to_owned(),
            }),
            cx,
        );
    });
}

fn shown(cx: &mut VisualTestContext) -> Vec<ElementSnapshot> {
    settle(cx);
    cx.update(|window, cx| {
        _ = window.draw(cx);
        snapshots(window)
    })
}

fn named<'a>(nodes: &'a [ElementSnapshot], label: &str) -> &'a ElementSnapshot {
    nodes
        .iter()
        .find(|node| node.label() == Some(label))
        .unwrap_or_else(|| panic!("no {label}"))
}

fn has(nodes: &[ElementSnapshot], label: &str) -> bool {
    nodes.iter().any(|node| node.label() == Some(label))
}

fn click(label: &str, cx: &mut VisualTestContext) {
    let nodes = shown(cx);
    let node = named(&nodes, label);
    cx.simulate_click(node.bounds().center(), gpui::Modifiers::default());
    settle(cx);
}

/// After an unclean exit the window shows a toast in its bottom-right corner, with Report
/// problem and the dismiss button side by side and no row in the Library.
#[gpui::test]
fn an_unexpected_quit_floats_bottom_right_with_its_actions_together(cx: &mut TestAppContext) {
    crashed(cx);
    let (_, cx) = root_shell_window(cx);
    let nodes = shown(cx);
    let toast = named(&nodes, QUIT_UNEXPECTEDLY);
    let report = named(&nodes, REPORT);
    let dismiss = named(&nodes, DISMISS);
    let viewport = cx.update(|window, _| window.viewport_size());
    assert!(toast.bounds().right() > viewport.width / 2.);
    assert!(toast.bounds().bottom() > viewport.height / 2.);
    assert!(report.bounds().right() <= dismiss.bounds().left());
    assert!(
        nodes
            .iter()
            .all(|node| !format!("{:?}", node.path()).contains("library-crash-line")),
        "no row in the Library"
    );
}

/// Report problem opens the sheet with the Unexpected quit pill and ends the notice.
#[gpui::test]
fn reporting_opens_the_sheet_with_what_happened(cx: &mut TestAppContext) {
    crashed(cx);
    let (_, cx) = root_shell_window(cx);
    click(REPORT, cx);
    // The toast slides out, then ends the notice.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    assert!(cx.update(gpui_component::WindowExt::has_active_dialog));
    let nodes = shown(cx);
    assert!(has(&nodes, UNEXPECTED_QUIT), "the pill");
    assert_eq!(cx.update(|_, cx| CrashNotice::pending(cx)), None);
    assert!(
        nodes.iter().all(|node| node.label() != Some(REPORT)),
        "the toast closed"
    );
}

/// Dismissing the toast ends the notice for every window; it never closes on its own.
#[gpui::test]
fn the_toast_stays_until_dismissed(cx: &mut TestAppContext) {
    crashed(cx);
    let (_, cx) = root_shell_window(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(60));
    assert!(has(&shown(cx), REPORT), "it is still there");
    click(DISMISS, cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let nodes = shown(cx);
    assert_eq!(cx.update(|_, cx| CrashNotice::pending(cx)), None);
    assert!(!has(&nodes, REPORT));
    assert!(
        !nodes
            .iter()
            .any(|node| node.label() == Some(REPORT_PROBLEM))
    );
}
