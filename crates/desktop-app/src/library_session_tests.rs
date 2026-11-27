use super::*;
use crate::supervisor::ApplicationSupervisor;
use gpui::{AppContext as _, TestAppContext};
use tempfile::tempdir;

#[gpui::test]
fn library_session_is_owned_by_a_gpui_entity(cx: &mut TestAppContext) {
    let session = cx.new(|_| LibrarySession::default());
    let first = session.update(cx, |session, _| session.request_refresh());
    let second = session.update(cx, |session, _| session.request_refresh());

    session.read_with(cx, |session, _| {
        assert!(!session.accept_refresh(first));
        assert!(session.accept_refresh(second));
        assert_eq!(session.status(), &LibraryWatchStatus::Pending);
    });
}

#[test]
fn only_the_latest_refresh_is_ready_and_a_mutation_defers_it() {
    let mut generation = RefreshGeneration::default();
    let first = generation.start();
    let latest = generation.start();

    assert_eq!(refresh_gate(generation, first, false), RefreshGate::Stale);
    assert_eq!(
        refresh_gate(generation, latest, true),
        RefreshGate::WaitForMutation
    );
    assert_eq!(refresh_gate(generation, latest, false), RefreshGate::Ready);
}

#[test]
fn initial_resource_page_state_tracks_the_current_library_open() {
    let mut session = LibrarySession::default();
    assert!(!session.has_received_initial_resource_page());
    // No page arrives before a registration attaches.
    session.finish_initial_resource_page();
    assert!(!session.has_received_initial_resource_page());

    session.open_mut().attached();
    session.finish_initial_resource_page();
    assert!(session.has_received_initial_resource_page());

    session.open_mut().begin_registration();
    assert!(!session.has_received_initial_resource_page());
    session.open_mut().attached();
    session.finish_initial_resource_page();
    session.reset_for_library();
    assert!(!session.has_received_initial_resource_page());
}

/// Every registration result moves the open: a failure the error page does not show still
/// leaves Refresh registering again, and an unusable Library refreshes nothing.
#[test]
fn every_registration_result_has_a_transition() {
    let mut open = LibraryOpen::default();
    assert!(open.is_opening());
    assert_eq!(open.reload_action(), ReloadAction::Register);
    // Only a registration in flight can fail.
    open.registration_failed(SupervisorError::ShuttingDown);
    assert!(!open.registration_has_failed());
    open.begin_registration();
    open.registration_failed(SupervisorError::ShuttingDown);
    assert_eq!(open.error_page(), None);
    assert!(open.registration_has_failed());
    assert!(!open.is_opening());
    assert_eq!(open.reload_action(), ReloadAction::Register);

    open.begin_registration();
    let in_use = SupervisorError::LibraryInUse("owner".to_owned());
    open.registration_failed(in_use.clone());
    assert_eq!(
        open.error_page(),
        Some(LibraryErrorCause::Registration(&in_use))
    );
    assert_eq!(open.reload_action(), ReloadAction::Register);

    open.begin_registration();
    open.attached();
    assert!(open.is_opening());
    assert_eq!(open.reload_action(), ReloadAction::Refresh);
    open.first_page_received();
    assert!(!open.is_opening());
    // A late failure of a registration that already attached changes nothing.
    open.registration_failed(SupervisorError::RegistrationLost);
    assert!(!open.registration_has_failed());

    open.unusable();
    assert_eq!(open.reload_action(), ReloadAction::Nothing);
    assert_eq!(
        LibraryOpen::no_library().reload_action(),
        ReloadAction::Nothing
    );
    assert_eq!(
        LibraryOpen::no_library().error_page(),
        Some(LibraryErrorCause::NoLibrary)
    );
}

#[test]
fn reset_invalidates_the_window_epoch_and_refresh() {
    let mut session = LibrarySession::default();
    let first_epoch = session.epoch;
    let refresh = session.request_refresh();

    session.reset_for_library();

    assert!(!session.is_current_epoch(first_epoch));
    assert!(!session.accept_refresh(refresh));
    assert_eq!(session.status(), &LibraryWatchStatus::Starting);
}

#[test]
fn library_switch_rejects_operations_admitted_by_the_previous_library() {
    let mut session = LibrarySession::default();
    let previous_library_operation = session.begin_operation();

    session.switch_library();

    assert!(!session.same_library(previous_library_operation));
    assert!(session.same_library(session.begin_operation()));
}

#[gpui::test]
fn subscription_lifecycle_preserves_epoch_and_process_registration_across_detach_and_switch(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap_or_else(|error| panic!("temporary Library: {error}"));
    crate::library_test_support::write_current_schema_library(root.path());
    let root_path = root.path().to_path_buf();

    let (handle, subscription) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        let subscription = handle
            .register_library_blocking(app, &root_path)
            .unwrap_or_else(|error| panic!("register Library: {error}"));
        assert!(
            subscription
                .request_handle()
                .snapshot::<engine::read_models::LibraryStatusReadModel>(&LibraryQueryKey::Status)
                .is_some()
        );
        (handle, subscription)
    });
    let library_id = subscription.library_id().clone();
    let session = cx.new(|_| LibrarySession::default());
    let epoch = session.update(cx, |session, _| {
        let lease = session.attach_subscription(subscription);
        let epoch = lease.epoch();
        let _mailbox = lease.mailbox();
        assert!(session.subscription().is_some());
        epoch
    });

    let replacement_subscription = cx
        .update(|app| {
            app.global::<ApplicationSupervisor>()
                .handle()
                .register_library_blocking(app, &root_path)
        })
        .unwrap_or_else(|error| panic!("register replacement Library: {error}"));
    let replacement_epoch = session.update(cx, |session, _| {
        let lease = session.attach_subscription(replacement_subscription);
        let replacement_epoch = lease.epoch();
        assert!(!session.is_current_epoch(epoch));
        assert!(session.subscription().is_some());
        replacement_epoch
    });

    session.update(cx, |session, _| {
        session.detach_window();
        assert!(!session.is_current_epoch(replacement_epoch));
        assert!(session.subscription().is_none());
    });
    assert!(cx.update(|_| handle.request_refresh(&library_id)));
    session.update(cx, |session, _| session.switch_library());
    assert!(!cx.update(|_| handle.request_refresh(&library_id)));
    // The retired runtime holds the owner lock until its lane tasks observe the close.
    cx.run_until_parked();

    let switched_session = cx.new(|_| LibrarySession::default());
    let switched_subscription = cx
        .update(|app| {
            app.global::<ApplicationSupervisor>()
                .handle()
                .register_library_blocking(app, &root_path)
        })
        .unwrap_or_else(|error| panic!("register Library for switch: {error}"));
    switched_session.update(cx, |session, _| {
        let lease = session.attach_subscription(switched_subscription);
        assert!(session.is_current_epoch(lease.epoch()));
        session.switch_library();
    });
    assert!(!cx.update(|_| handle.request_refresh(&library_id)));
}
