use domain::identifiers::DraftId;

use super::{InlineEditStatus, InspectorWorkflow, ResourceEditSnapshot};
use desktop_app::navigation::Route;
use desktop_app::resource_test_support::test_resource_detail;

fn detail(revision: &str, content: &str) -> engine::read_models::ResourceDetail {
    test_resource_detail("resource:one", revision, content)
}

#[test]
fn changing_selection_invalidates_the_active_inspector_edit() {
    let mut route = InspectorWorkflow::new(Route::Resources);
    assert_eq!(
        route.admit_detail(&detail("revision:one", "# Base")),
        (true, true)
    );
    route.edit.draft_id = DraftId::try_new("draft:first").ok();

    route.clear_selection();
    assert!(route.edit.session.is_none());
    assert!(route.edit.draft_id.is_none());
}

/// A newer edit that is not valid yet, made while a save is in flight, does not hide that
/// save: closing and quitting read this status and wait for it.
#[test]
fn an_invalid_edit_during_a_save_still_reports_saving() {
    let mut route = InspectorWorkflow::new(Route::Resources);
    route.admit_detail(&detail("revision:one", "# Base"));
    let session = route
        .edit
        .session
        .as_mut()
        .unwrap_or_else(|| panic!("detail admission should create an edit session"));
    session.edit_content_str("# Edited");
    assert!(session.begin_save().is_some());
    session.edit_name_str("");
    assert_eq!(
        route.edit.status(),
        Some(InlineEditStatus::Saving),
        "the invalid edit hid the save in flight"
    );
}

#[test]
fn the_waits_around_a_save_are_explicit_and_end_with_the_session() {
    let mut route = InspectorWorkflow::new(Route::Resources);
    assert_eq!(route.edit.status(), None);
    route.admit_detail(&detail("revision:one", "# Base"));
    let session = route
        .edit
        .session
        .as_mut()
        .unwrap_or_else(|| panic!("detail admission should create an edit session"));
    session.edit_name_str("Renamed");
    let session_id = session.session_id();
    assert_eq!(route.edit.status(), Some(InlineEditStatus::Dirty));

    route.edit.await_rename();
    assert_eq!(route.edit.status(), Some(InlineEditStatus::AwaitingRename));
    assert!(route.edit.finish_rename(session_id));
    assert!(
        !route.edit.finish_rename(session_id),
        "one answer per prompt"
    );

    let request = route
        .edit
        .session
        .as_mut()
        .and_then(desktop_app::resource_edit_session::ResourceEditSession::begin_save);
    assert!(request.is_some());
    assert_eq!(route.edit.status(), Some(InlineEditStatus::Saving));
    route.edit.queue_commit();
    assert_eq!(
        route.edit.status(),
        Some(InlineEditStatus::SavingWithQueuedCommit)
    );

    route.edit.confirm_discard();
    assert_eq!(
        route.edit.leaving_keeps(),
        (true, false),
        "asking keeps the draft"
    );
    assert!(route.edit.answer_discard(session_id, true));
    assert_eq!(route.edit.status(), Some(InlineEditStatus::Discarding));
    assert_eq!(
        route.edit.leaving_keeps(),
        (false, false),
        "a chosen discard is neither written nor committed"
    );
    assert!(route.edit.end_discard(session_id));
    route.edit.queue_commit();

    route.edit.await_rename();
    route.clear_selection();
    assert_eq!(route.edit.status(), None);
    assert!(
        !route.edit.finish_rename(session_id),
        "an answer after moving on changes nothing"
    );
    assert!(!route.edit.take_queued());
}

#[test]
fn ignored_and_conflicting_updates_preserve_local_edit_snapshot() {
    let mut route = InspectorWorkflow::new(Route::Resources);
    let base = detail("revision:one", "# Base");
    assert_eq!(route.admit_detail(&base), (true, true));
    let local = ResourceEditSnapshot::new("Resource", "Description", Vec::new(), "# Local");
    route
        .edit
        .session
        .as_mut()
        .unwrap_or_else(|| panic!("detail admission should create an edit session"))
        .edit(local.clone());

    let ignored = detail("revision:one", "# Remote same revision");
    assert_eq!(route.admit_detail(&ignored), (false, false));
    assert_eq!(
        route
            .edit
            .session
            .as_ref()
            .unwrap_or_else(|| panic!("edit session should remain active"))
            .current_snapshot()
            .content(),
        "# Local"
    );

    let conflicting = detail("revision:two", "# Remote changed");
    assert_eq!(route.admit_detail(&conflicting), (false, false));
    assert_eq!(
        route
            .edit
            .session
            .as_ref()
            .unwrap_or_else(|| panic!("edit session should remain active"))
            .current_snapshot(),
        &local
    );
}
