//! The interrupted changes list: its words and endings, and one ended on a real Library.

use super::*;
use crate::shell::navigation::SettingsPage;
use crate::test_harness::{TempLibrary, click, drawn, label_of, open_library, settle_library};
use engine::recovery::{RecoveryReceiptObservation, RecoveryTargetObservation};
use storage::library_store::{LibraryStore, OperationLedgerState};

fn inspection(
    journal: RecoveryJournalPlan,
    recommendation: RecoveryRecommendation,
) -> RecoveryInspection {
    RecoveryInspection {
        operation_id: "operation".into(),
        kind: "install".into(),
        resource_name: None,
        ledger_state: "recovery-required".into(),
        target: RecoveryTargetObservation::Modified,
        receipt: RecoveryReceiptObservation::Missing,
        journal,
        recommendation,
        explanation: String::new(),
    }
}

#[test]
fn a_change_offers_what_its_evidence_allows() {
    use RecoveryRecommendation::{Complete, Review};
    let endings = |journal, recommendation| {
        findings(Some(&inspection(journal, recommendation)))
            .1
            .into_iter()
            .map(|ending| (ending.label, ending.resolution))
            .collect::<Vec<_>>()
    };
    let dismiss = ("Dismiss", RecoveryResolution::Failed);
    assert_eq!(
        endings(RecoveryJournalPlan::None, Complete),
        [("Mark as done", RecoveryResolution::Complete)],
        "a change in place is never dismissed"
    );
    assert_eq!(
        endings(RecoveryJournalPlan::FinalizeCommitted, Review),
        [("Finish", RecoveryResolution::FinalizeCommitted), dismiss]
    );
    assert_eq!(
        endings(RecoveryJournalPlan::RestorePrevious, Review),
        [
            ("Restore copy", RecoveryResolution::RestorePrevious),
            dismiss
        ]
    );
    assert_eq!(
        endings(RecoveryJournalPlan::CleanupStaged, Review),
        [("Clean up", RecoveryResolution::CleanupStaged), dismiss]
    );
    assert_eq!(endings(RecoveryJournalPlan::Review, Review), [dismiss]);
    assert_eq!(findings(None).1, [DISMISSED]);
}

#[test]
fn a_change_is_named_by_what_it_did_and_to_what() {
    for (kind, name, title) in [
        (
            "install",
            Some("release-notes"),
            "Adding release-notes to an AI harness",
        ),
        (
            "remove-availability",
            None,
            "Removing a copy from an AI harness",
        ),
        ("remove-project", None, "Removing a Project"),
        ("made-by-a-newer-kitling", None, "A change to your Library"),
    ] {
        assert_eq!(change_title(kind, name), title);
    }
}

#[gpui::test]
fn an_interrupted_change_is_listed_and_dismissed(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let store = || LibraryStore::open(library.path()).unwrap_or_else(|error| panic!("{error}"));
    let details = serde_json::json!({ "mutation": "remove-project" }).to_string();
    let interrupted = store();
    interrupted
        .begin_operation("interrupted", "remove-project", 1, &details)
        .and_then(|_| {
            interrupted.update_operation("interrupted", OperationLedgerState::Applying, None)
        })
        .unwrap_or_else(|error| panic!("{error}"));
    drop(interrupted);
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.open_settings_page(SettingsPage::General, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        label_of("interrupted-change-dismiss-0", cx).as_deref(),
        Some("Dismiss: Removing a Project")
    );

    click("interrupted-change-dismiss-0", cx);
    settle_library(cx);

    assert_eq!(
        store()
            .operation("interrupted")
            .unwrap_or_else(|error| panic!("{error}"))
            .map(|operation| operation.state),
        Some(OperationLedgerState::Failed)
    );
    assert!(!drawn("interrupted-change-dismiss-0", cx));
    assert!(!drawn("settings-section-Interrupted changes", cx));
}
