use super::*;
use crate::library_watch::fixtures::{
    canonical_write, library_root_replaced, plugin_record_change, source_change,
};
use engine::library_runtime::SourceRefreshRequest;

/// A write to a harness plugin record asks only for the plugin observation: no source scan,
/// no indexed refresh, and no watch re-arm.
#[test]
fn a_plugin_record_write_enqueues_a_plugin_observation_and_no_source_scan() {
    let messages = [
        WatchMessage::Event(plugin_record_change()),
        WatchMessage::Event(plugin_record_change()),
    ];
    let invalidation =
        coalesce_watch_messages(&messages).unwrap_or_else(|| panic!("batch was not classified"));
    assert!(invalidation.plugin_observation());
    assert!(!invalidation.source_refresh());
    assert!(!invalidation.library_refresh());
    assert!(!invalidation.needs_source_rearm());
    assert!(!needs_rearm(&invalidation));

    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    enqueue_watch_invalidation_work(&scheduler, Some(&invalidation), true, false);
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.plugins && !request.sources && !request.refresh
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

/// Usage activity alone is held for its debounce: no subscriber is woken for the batch.
#[gpui::test]
fn an_activity_only_batch_wakes_no_subscriber(cx: &gpui::TestAppContext) {
    use crate::library_watch::RootedRequest;

    let (registry, mailbox) = crate::supervisor::tests::subscribed_delivery_registry();
    let state = std::rc::Rc::new(RefCell::new(registry));
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    let (_wake_sender, wake) = async_channel::bounded(1);
    let mut watch = WatchLoop {
        wake,
        state: std::rc::Rc::downgrade(&state),
        library: crate::supervisor::tests::test_library(),
        scheduler,
        activity: ActivityDebounce::default(),
        held_sources: ActivityDebounce::default(),
        presence_poll: PresencePollSchedule::starting_at(Instant::now()),
    };
    let messages = [WatchMessage::Event(WatchInvalidation {
        activity: Some(RootedRequest::activity_rescan(false)),
        ..WatchInvalidation::default()
    })];

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        Instant::now(),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
    assert_eq!(
        watch.activity.take_pending(),
        Some(ActivityScanRequest::full_scan())
    );
}

/// A plugin root that appears or vanishes re-arms the native watches and still asks for the
/// plugin observation, so later changes to it are seen.
#[test]
fn a_plugin_root_presence_change_rearms_and_enqueues_a_plugin_observation() {
    let invalidation = coalesce_watch_messages(&[WatchMessage::Event(WatchInvalidation {
        plugins: true,
        plugin_root_changed: true,
        ..WatchInvalidation::default()
    })])
    .unwrap_or_else(|| panic!("batch was not classified"));
    assert!(needs_rearm(&invalidation));

    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    enqueue_watch_invalidation_work(&scheduler, Some(&invalidation), false, false);
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.plugins && !request.sources && !request.refresh
    ));
}

#[test]
fn debounced_batch_retains_late_root_replacement_and_source_changes() {
    let source = PathBuf::from("/tmp/home/.codex");
    let mut messages = vec![WatchMessage::Event(canonical_write("one"))];
    assert!(
        !coalesce_watch_messages(&messages).is_some_and(|invalidation| invalidation.root_changed())
    );
    messages.extend([
        WatchMessage::Event(library_root_replaced()),
        WatchMessage::Event(source_change(&source, &[])),
    ]);
    let invalidation =
        coalesce_watch_messages(&messages).unwrap_or_else(|| panic!("batch was not classified"));
    assert!(invalidation.root_changed());
    assert!(invalidation.needs_source_rearm());
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    enqueue_watch_invalidation_work(&scheduler, Some(&invalidation), false, false);
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.refresh && request.sources
                && request.source_request.dirty_roots == vec![source]
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

#[test]
fn watch_error_widens_source_and_usage_scope_for_recovery() {
    let invalidation = coalesce_watch_messages(&[WatchMessage::Error("continuity lost".into())])
        .unwrap_or_else(|| panic!("watch failure must retain recovery work"));
    assert!(invalidation.needs_source_rearm());
    assert!(invalidation.needs_activity_rearm());
    assert!(
        invalidation
            .source_refresh_request()
            .is_some_and(|request| request.full_scan)
    );
    assert_eq!(
        invalidation.activity_scan_request(),
        Some(ActivityScanRequest::full_scan())
    );
}

#[test]
fn source_invalidation_does_not_admit_unrelated_usage_work() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    let root = PathBuf::from("/tmp/home/.codex");
    let invalidation = WatchInvalidation {
        library: None,
        sources: Some(crate::library_watch::RootedRequest {
            root_changed: false,
            request: SourceRefreshRequest::dirty_roots([root.clone()]),
        }),
        activity: None,
        harness_detection_changed: false,
        plugins: false,
        plugin_root_changed: false,
    };

    enqueue_watch_invalidation_work(&scheduler, Some(&invalidation), false, false);

    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if !request.refresh
                && request.sources
                && request.source_request.dirty_roots == vec![root]
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

/// A watch loop over the delivery registry, whose one subscriber is a Library window, after this
/// process committed a mutation of the Resource `own` at the returned instant.
fn watch_after_own_write() -> (
    WatchLoop,
    std::rc::Rc<RefCell<LibraryRegistry>>,
    crate::supervisor::subscriber_mailbox::SubscriberMailboxReceiver,
    Instant,
) {
    let (mut registry, mailbox) = crate::supervisor::tests::subscribed_delivery_registry();
    let library = crate::supervisor::tests::test_library();
    let written = Instant::now();
    registry
        .libraries
        .get_mut(&library)
        .unwrap_or_else(|| panic!("registration"))
        .changes
        .record_own_writes([&crate::test_id("own")], written);
    let state = std::rc::Rc::new(RefCell::new(registry));
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    let (_wake_sender, wake) = async_channel::bounded(1);
    let watch = WatchLoop {
        wake,
        state: std::rc::Rc::downgrade(&state),
        library,
        scheduler,
        activity: ActivityDebounce::default(),
        held_sources: ActivityDebounce::default(),
        presence_poll: PresencePollSchedule::starting_at(written),
    };
    (watch, state, mailbox, written)
}

/// The watcher's report of canonical writes to each of `resource_ids`.
fn canonical_writes(resource_ids: &[&str]) -> Vec<WatchMessage> {
    resource_ids
        .iter()
        .map(|id| WatchMessage::Event(canonical_write(id)))
        .collect()
}

fn assert_processed_in_full(
    watch: &WatchLoop,
    mailbox: &crate::supervisor::subscriber_mailbox::SubscriberMailboxReceiver,
) {
    let delivery = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("the subscriber was not woken"));
    assert!(!delivery.watch.is_empty(), "the batch was not delivered");
    assert!(matches!(
        watch.scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.refresh
    ));
}

/// The watcher reporting the app's own just-settled write repeats what the mutation's
/// settlement already published: no subscriber wakes and nothing is reconciled.
#[gpui::test]
fn an_own_write_echo_wakes_no_subscriber_and_enqueues_no_reconcile(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let messages = canonical_writes(&["own"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
}

/// The rest of a batch still counts when its Library part is the app's own write.
#[gpui::test]
fn an_own_write_echo_keeps_the_source_part_of_its_batch(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let source = PathBuf::from("/tmp/home/.codex");
    let mut messages = canonical_writes(&["own"]);
    messages.push(WatchMessage::Event(source_change(&source, &[])));

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));

    let delivery = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("the subscriber was not woken"));
    assert!(delivery.watch.iter().all(
        |message| matches!(message, WatchMessage::Event(trigger) if !trigger.library_refresh())
    ));
    assert!(delivery.queries.is_empty(), "a query was invalidated");
    assert!(matches!(
        watch.scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if !request.refresh
                && request.sources
                && request.source_request.dirty_roots == vec![source]
    ));
}

#[gpui::test]
fn an_echo_naming_a_foreign_resource_too_is_processed_in_full(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let messages = canonical_writes(&["own", "foreign"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));

    assert_processed_in_full(&watch, &mailbox);
}

#[gpui::test]
fn an_own_write_reported_after_the_echo_window_is_processed_in_full(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let messages = canonical_writes(&["own"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_secs(2),
    ));

    assert_processed_in_full(&watch, &mailbox);
}

/// A root replacement cannot be bounded to Resources, so it is never taken for an echo.
#[gpui::test]
fn a_root_change_alongside_an_own_write_is_processed_in_full(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let mut messages = canonical_writes(&["own"]);
    messages.push(WatchMessage::Event(library_root_replaced()));

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));

    assert_processed_in_full(&watch, &mailbox);
}

/// Settling a committed mutation is what marks its Resource as the app's own write.
#[gpui::test]
fn a_committed_mutation_marks_its_resource_as_an_own_write(cx: &gpui::TestAppContext) {
    use crate::supervisor::subscriber_delivery::settle_resource_change;
    use runtime::outcomes::LibraryMutationUpdate;

    let (mut watch, state, mailbox, _written) = watch_after_own_write();
    let saved = crate::test_id::<domain::identifiers::ResourceId>("saved");
    let journal_id = {
        let mut state = state.borrow_mut();
        let changes = &mut state
            .libraries
            .get_mut(&watch.library)
            .unwrap_or_else(|| panic!("registration"))
            .changes;
        let change = changes
            .request(
                [saved.clone()],
                crate::pending_changes::Expected::Written,
                0,
            )
            .unwrap_or_else(|error| panic!("change admission: {error:?}"));
        changes
            .submitted(change)
            .unwrap_or_else(|error| panic!("submission: {error:?}"));
        change
    };
    settle_resource_change(
        &mut state.borrow_mut(),
        &watch.library,
        journal_id,
        &LibraryMutationUpdate::Completed {
            read_model: std::sync::Arc::new(engine::read_models::LibraryStatusReadModel::empty(
                watch.library.clone(),
            )),
            outcome: engine::mutations::MutationOutcome::Resource { resource_id: saved },
            delivery: None,
        },
    );
    // Drain what the settlement itself delivered.
    let _ = mailbox.try_recv();
    let messages = canonical_writes(&["saved"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        Instant::now(),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
}

/// The watcher reporting files inside a harness folder this process just delivered to repeats
/// what the delivery already published: no source scan follows and no subscriber wakes.
#[gpui::test]
fn an_own_harness_write_echo_drops_the_source_part(cx: &gpui::TestAppContext) {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("temporary home: {error}"));
    let skills = home.path().join(".claude/skills");
    let skill = skills.join("pdf");
    std::fs::create_dir_all(&skill).unwrap_or_else(|error| panic!("skill folder: {error}"));
    std::fs::write(skill.join("SKILL.md"), "delivered")
        .unwrap_or_else(|error| panic!("skill file: {error}"));
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    watch
        .scheduler
        .own_harness_writes()
        .record([skill.clone()], written);
    let messages = [WatchMessage::Event(source_change(
        &skills,
        &[skill.clone(), skill.join("SKILL.md")],
    ))];

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());

    // A change beside the delivered copy is someone else's and is scanned.
    let other = skills.join("theirs");
    let messages = [WatchMessage::Event(source_change(&skills, &[skill, other]))];
    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        written + Duration::from_millis(300),
    ));
    assert!(matches!(
        watch.scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.sources
    ));
}

/// While a Harness reconciliation is queued, source changes are held, and one trailing
/// observation of all of them follows once they go quiet.
#[gpui::test]
fn source_changes_during_a_reconciliation_release_one_trailing_observation(
    cx: &gpui::TestAppContext,
) {
    let (mut watch, _state, _mailbox, written) = watch_after_own_write();
    // The helper's lane wakes are gone, so admission reports false; the request is still queued.
    let _ = watch.scheduler.enqueue_all_harness_reconciliation();
    assert!(watch.scheduler.harness_reconciliation_busy());
    let first = PathBuf::from("/tmp/home/.codex/skills");
    let second = PathBuf::from("/tmp/home/.claude/skills");
    for (offset, root) in [(0, &first), (500, &second)] {
        let messages = [WatchMessage::Event(source_change(root, &[]))];
        assert!(watch.admit_batch(
            &cx.to_async(),
            &messages,
            coalesce_watch_messages(&messages),
            written + Duration::from_millis(offset),
        ));
    }
    let quiet = written + Duration::from_millis(500) + runtime::scheduling::HELD_SOURCE_QUIET_DELAY;
    assert_eq!(watch.held_sources.deadline(), Some(quiet));
    let just_before =
        written + Duration::from_millis(499) + runtime::scheduling::HELD_SOURCE_QUIET_DELAY;
    assert!(
        watch.held_sources.take_due(just_before).is_none(),
        "released before the quiet period"
    );
    let released = watch
        .held_sources
        .take_due(quiet)
        .unwrap_or_else(|| panic!("the held sources were not released"));
    assert_eq!(released.dirty_roots, vec![second, first]);
    // Only the queued reconciliation is scheduled: no source scan ran meanwhile.
    assert!(matches!(
        watch.scheduler.take_next_maintenance(),
        None | Some(
            engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(
                engine::library_runtime::ReconcileRequest { sources: false, .. }
            )
        )
    ));
}
