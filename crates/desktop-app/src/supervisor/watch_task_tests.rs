use super::*;
use crate::library_watch::fixtures::{
    canonical_write, library_root_replaced, plugin_record_change, source_change,
};
use crate::pending_changes::OWN_WRITE_ECHO_WINDOW;
use engine::library_runtime::SourceRefreshRequest;

const INSIDE_ECHO_WINDOW: Duration = OWN_WRITE_ECHO_WINDOW.saturating_sub(Duration::from_millis(1));
const PAST_ECHO_WINDOW: Duration = OWN_WRITE_ECHO_WINDOW.saturating_add(Duration::from_millis(1));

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
            if request.plugins && request.sources.is_none() && !request.refresh
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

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
        false,
        Instant::now(),
        Instant::now(),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
    assert_eq!(
        watch.activity.take_pending(),
        Some(ActivityScanRequest::full_scan())
    );
}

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
            if request.plugins && request.sources.is_none() && !request.refresh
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
            if request.refresh
                && request
                    .sources
                    .as_ref()
                    .is_some_and(|sources| sources.dirty_roots == vec![source])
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
                && request
                    .sources
                    .as_ref()
                    .is_some_and(|sources| sources.dirty_roots == vec![root])
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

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

fn canonical_writes(resource_ids: &[&str]) -> Vec<WatchMessage> {
    resource_ids
        .iter()
        .map(|id| WatchMessage::Event(canonical_write(id)))
        .collect()
}

#[gpui::test]
fn an_own_write_echo_wakes_no_subscriber_and_enqueues_no_reconcile(cx: &gpui::TestAppContext) {
    let (mut watch, _state, mailbox, written) = watch_after_own_write();
    let messages = canonical_writes(&["own"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        false,
        written + INSIDE_ECHO_WINDOW,
        written + INSIDE_ECHO_WINDOW,
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
}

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
        false,
        written + INSIDE_ECHO_WINDOW,
        written + INSIDE_ECHO_WINDOW,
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
                && request
                    .sources
                    .as_ref()
                    .is_some_and(|sources| sources.dirty_roots == vec![source])
    ));
}

#[gpui::test]
fn a_batch_that_is_more_than_an_echo_is_processed_in_full(cx: &gpui::TestAppContext) {
    let mut with_root_change = canonical_writes(&["own"]);
    with_root_change.push(WatchMessage::Event(library_root_replaced()));
    for (case, messages, reported_after) in [
        (
            "another Resource in the batch",
            canonical_writes(&["own", "foreign"]),
            INSIDE_ECHO_WINDOW,
        ),
        (
            "reported after the echo window",
            canonical_writes(&["own"]),
            PAST_ECHO_WINDOW,
        ),
        (
            "a root change in the batch",
            with_root_change,
            INSIDE_ECHO_WINDOW,
        ),
    ] {
        let (mut watch, _state, mailbox, written) = watch_after_own_write();
        assert!(
            watch.admit_batch(
                &cx.to_async(),
                &messages,
                coalesce_watch_messages(&messages),
                false,
                written + reported_after,
                written + reported_after,
            ),
            "{case}"
        );
        let delivery = mailbox
            .try_recv()
            .unwrap_or_else(|| panic!("{case}: the subscriber was not woken"));
        assert!(
            !delivery.watch.is_empty(),
            "{case}: the batch was not delivered"
        );
        assert!(
            matches!(
                watch.scheduler.take_next_maintenance(),
                Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
                    if request.refresh
            ),
            "{case}: no refresh was queued"
        );
    }
}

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
    let _settlement_delivery = mailbox.try_recv();
    let messages = canonical_writes(&["saved"]);

    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        false,
        Instant::now(),
        Instant::now(),
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());
}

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
    let reported = written + Duration::from_millis(300);
    let messages = [WatchMessage::Event(source_change(
        &skills,
        &[skill.clone(), skill.join("SKILL.md")],
    ))];

    let invalidation = coalesce_watch_messages(&messages);
    let echoed = cx.foreground_executor().block_test(is_own_source_echo(
        &cx.executor(),
        &watch.scheduler,
        invalidation.as_ref(),
        reported,
    ));
    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        invalidation,
        echoed,
        reported,
        reported
    ));

    assert!(mailbox.try_recv().is_none(), "the subscriber was woken");
    assert!(watch.scheduler.take_next_maintenance().is_none());

    let someone_elses = skills.join("theirs");
    let messages = [WatchMessage::Event(source_change(
        &skills,
        &[skill, someone_elses],
    ))];
    let invalidation = coalesce_watch_messages(&messages);
    let echoed = cx.foreground_executor().block_test(is_own_source_echo(
        &cx.executor(),
        &watch.scheduler,
        invalidation.as_ref(),
        reported,
    ));
    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        invalidation,
        echoed,
        reported,
        reported
    ));
    assert!(matches!(
        watch.scheduler.take_next_maintenance(),
        Some(engine::library_runtime::BackgroundLibraryMaintenance::Reconcile(request))
            if request.sources.is_some()
    ));
}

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
            false,
            written + Duration::from_millis(offset),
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
                engine::library_runtime::ReconcileRequest { sources: None, .. }
            )
        )
    ));
}

fn git(repository: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .args(["-c", "user.name=Kitling Test"])
        .args(["-c", "user.email=test@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .current_dir(repository)
        .status()
        .unwrap_or_else(|error| panic!("git {args:?}: {error}"));
    assert!(status.success(), "git {args:?}");
}

/// A status asks no git process itself, so each way a Project can have changed must.
#[gpui::test]
fn changes_to_commit_follow_writes_watched_changes_and_window_activation(
    cx: &gpui::TestAppContext,
) {
    use crate::supervisor::tests::{register_with, settle, temp_root};

    let project = temp_root();
    let path = std::fs::canonicalize(project.path())
        .unwrap_or_else(|error| panic!("Project folder: {error}"));
    let skills = path.join(".claude/skills");
    let skill = skills.join("deploy/SKILL.md");
    let write = |content: &str| {
        std::fs::write(&skill, content).unwrap_or_else(|error| panic!("skill: {error}"));
    };
    std::fs::create_dir_all(skills.join("deploy")).unwrap_or_else(|error| panic!("{error}"));
    write("# Deploy");
    git(&path, &["init", "-q"]);
    git(&path, &["add", "."]);
    git(&path, &["commit", "-q", "-m", "skill"]);
    write("# Edited before Kitling opened");
    let root = temp_root();
    storage::library_store::LibraryStore::open(root.path())
        .and_then(|mut store| {
            let mut snapshot = store.authoritative_snapshot()?;
            snapshot.projects.push(domain::library::Project {
                id: "project".into(),
                name: "comfy-app".into(),
                path: path.to_string_lossy().into_owned(),
                resource_ids: Vec::new(),
            });
            store.publish_authoritative_snapshot(&snapshot, "project")
        })
        .unwrap_or_else(|error| panic!("Library with a Project: {error}"));

    let (handle, subscription) = register_with(cx, root.path(), |_| {});
    let library = subscription.library_id().clone();
    let changes = |cx: &gpui::TestAppContext| {
        settle(cx);
        cx.update(|_| {
            handle.state.borrow().libraries[&library]
                .queries
                .snapshot::<engine::read_models::LibraryStatusReadModel>(
                    &crate::library_queries::LibraryQueryKey::Status,
                )
                .into_data()
                .and_then(|status| status.projects.first()?.changes_to_commit.clone())
                .map(|changes| changes.len())
        })
    };
    assert_eq!(changes(cx), Some(1), "read once the Library opened");

    git(&path, &["commit", "-q", "-a", "-m", "edit"]);
    cx.update(|cx| subscription.window_activated(cx));
    assert_eq!(changes(cx), Some(0), "committed while another app was used");

    write("# Written by Kitling");
    let scheduler = cx.update(|_| handle.state.borrow().libraries[&library].scheduler.clone());
    scheduler
        .own_harness_writes()
        .record([skills.join("deploy")], Instant::now());
    assert!(scheduler.enqueue_refresh());
    assert_eq!(changes(cx), Some(1), "after a write into the Project");

    git(&path, &["checkout", "-q", "."]);
    let (_wake_sender, wake) = async_channel::bounded(1);
    let mut watch = WatchLoop {
        wake,
        state: std::rc::Rc::downgrade(&handle.state),
        library: library.clone(),
        scheduler,
        activity: ActivityDebounce::default(),
        held_sources: ActivityDebounce::default(),
        presence_poll: PresencePollSchedule::starting_at(Instant::now()),
    };
    let messages = [WatchMessage::Event(source_change(
        &skills,
        std::slice::from_ref(&skill),
    ))];
    assert!(watch.admit_batch(
        &cx.to_async(),
        &messages,
        coalesce_watch_messages(&messages),
        false,
        Instant::now(),
        Instant::now(),
    ));
    assert_eq!(changes(cx), Some(0), "after a watched change");
    subscription.unregister();
}
