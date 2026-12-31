#![expect(
    clippy::needless_pass_by_ref_mut,
    reason = "`#[gpui::test]` passes `&mut TestAppContext`"
)]

use super::*;
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use crate::library_watch::WatchMessage;
use crate::library_watch::{LibraryWatchChange, WatchInvalidation};
use crate::query_state::{QuerySnapshot, ReadCompletion};
use engine::read_models::LibraryStatusReadModel;
use engine::{
    ids::LibraryId, library_runtime::BackgroundLibraryMaintenance, queries::ResourcePageRequest,
};
use gpui::TestAppContext;
use harnesses::inventory::HarnessEnvironment;
use registry::{LibraryRegistration, canonical_root};
use runtime::errors::SupervisorError;
use runtime::harness_host::HarnessHost;
use runtime::outcomes::{LibraryResourceUpdate, LibrarySourceUpdate, LibraryStatusUpdate};
use runtime::scheduling::{InitialObservationState, LibraryScheduler, MAX_PENDING_MUTATIONS};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use storage::authoring::{AuthoringError, LibraryWriteSession};
use subscriber_delivery::{deliver_messages, deliver_read_model, deliver_resource};
use subscriber_mailbox::{SubscriberMailbox, SubscriberMailboxReceiver};
use tempfile::{TempDir, tempdir};

#[test]
fn library_roots_collapse_existing_path_aliases() {
    let root = temp_root();
    assert_eq!(
        canonical_root(root.path()),
        canonical_root(&root.path().join("."))
    );
}

fn watch_project(name: &str) -> domain::library::Project {
    domain::library::Project {
        id: format!("project-{name}"),
        name: name.to_owned(),
        path: format!("/nonexistent/kitling-unit-test-home/{name}"),
        resource_ids: Vec::new(),
    }
}

#[test]
fn plugin_roots_are_watched_with_automatic_checks_off() {
    let environment = HarnessHost::at_home("/nonexistent/kitling-unit-test-home", false, []);
    let claude = [domain::harness::HarnessId::ClaudeCode];
    let settings = PathBuf::from("/nonexistent/kitling-unit-test-home/.claude/settings.json");

    let off = registry::derive_watch_roots(&environment, &[], &claude, false);
    assert!(
        off.sources.is_empty(),
        "no source root without automatic checks"
    );
    assert!(off.plugins.contains(&settings), "{:?}", off.plugins);

    let on = registry::derive_watch_roots(&environment, &[], &claude, true);
    assert!(!on.sources.is_empty());
    assert_eq!(on.plugins, off.plugins);
    assert!(
        !on.sources.contains(&settings),
        "a plugin record is never a source root"
    );
}

#[test]
fn a_project_waiting_for_permission_is_watched_once_its_folder_opens()
-> Result<(), Box<dyn std::error::Error>> {
    let environment = HarnessHost::at_home("/nonexistent/kitling-unit-test-home", false, []);
    let folder = tempfile::tempdir()?;
    let mut waiting = watch_project("waiting");
    waiting.path = folder.path().display().to_string();
    let projects = [(waiting, true)];
    let watched = || {
        let roots = registry::derive_watch_roots(
            &environment,
            &projects,
            &[domain::harness::HarnessId::ClaudeCode],
            true,
        );
        let inside = |roots: &[PathBuf]| roots.iter().any(|root| root.starts_with(folder.path()));
        (inside(&roots.sources), inside(&roots.plugins))
    };
    let held = engine::folder_access::hold(folder.path());
    assert_eq!(watched(), (false, false));
    held.answer();
    assert_eq!(watched(), (true, true));
    Ok(())
}

#[test]
fn an_untrusted_projects_settings_file_is_not_watched() {
    let environment = HarnessHost::at_home("/nonexistent/kitling-unit-test-home", false, []);
    let trusted = watch_project("trusted");
    let untrusted = watch_project("untrusted");
    let roots = registry::derive_watch_roots(
        &environment,
        &[(trusted.clone(), true), (untrusted.clone(), false)],
        &[domain::harness::HarnessId::ClaudeCode],
        true,
    );
    let settings = |project: &domain::library::Project| {
        Path::new(&project.path).join(".claude/settings.local.json")
    };
    assert!(
        roots.plugins.contains(&settings(&trusted)),
        "{:?}",
        roots.plugins
    );
    assert!(
        !roots
            .plugins
            .iter()
            .any(|root| root.starts_with(&untrusted.path)),
        "{:?}",
        roots.plugins
    );
    assert!(
        roots
            .sources
            .iter()
            .any(|root| root.starts_with(&untrusted.path)),
        "an untrusted Project's own skills are still discovered"
    );
}

pub(super) fn test_library() -> LibraryId {
    LibraryId::from_u128(1)
}

fn delivery_registry(subscriber: SubscriberMailbox) -> LibraryRegistry {
    let runtime = Arc::new(
        runtime::library::LibraryRuntime::open(
            engine::ids::LibraryLocation {
                id: test_library(),
                root: PathBuf::from("/library"),
            },
            harnesses::configuration::HarnessConfiguration::new(true, std::iter::empty()),
            HarnessEnvironment::for_home("/nonexistent/kitling-unit-test-home"),
        )
        .unwrap_or_else(|error| panic!("unit-test runtime: {error}")),
    );
    let scheduler = runtime.scheduler().clone();
    LibraryRegistry {
        libraries: HashMap::from([(
            test_library(),
            LibraryRegistration {
                root: PathBuf::from("/library"),
                runtime,
                queries: crate::library_queries::LibraryQueryStore::default(),
                changes: crate::pending_changes::PendingChanges::new(MAX_PENDING_MUTATIONS),
                subscribers: HashMap::from([(1, subscriber)]),
                source_checks_enabled: false,
                roots: registry::WatchRoots::default(),
                last_source_update: None,
                usage_history_read: false,
                usage_history_reading: Vec::new(),
                scheduler,
                proposals: None,
                watch_task: watch_task::WatchTask::idle(),
                watch_restart: registry::WatchRestart::default(),
                root_derivation: None,
                lane_tasks: Vec::new(),
                project_change_reads: project_changes::ProjectChangeReads::default(),
                use_state: registry::RegistrationUse::Serving,
            },
        )]),
        ..Default::default()
    }
}

pub(super) fn subscribed_delivery_registry() -> (LibraryRegistry, SubscriberMailboxReceiver) {
    let (mailbox, receiver) = SubscriberMailbox::new(LibrarySubscriptionInterest::WINDOW);
    let registry = LibraryRegistry {
        library_watcher: Arc::new(InjectingWatcher),
        ..delivery_registry(mailbox)
    };
    (registry, receiver)
}

struct InjectingWatcher;

impl crate::library_watch::LibraryWatcher for InjectingWatcher {
    fn start(
        &self,
        roots: &crate::library_watch::WatchRoots<'_>,
    ) -> Result<
        Option<Box<dyn crate::library_watch::LibraryWatch>>,
        crate::library_watch::LibraryWatchError,
    > {
        if roots.root.parent().is_none() {
            return Err(crate::library_watch::LibraryWatchError(
                "no watchable parent".to_owned(),
            ));
        }
        Ok(Some(Box::new(InjectedWatch::default())))
    }
}

#[derive(Clone)]
struct InjectedWatch {
    mailbox: Arc<std::sync::Mutex<crate::library_watch::PendingWatch>>,
    wake: (async_channel::Sender<()>, async_channel::Receiver<()>),
    presence_change: Arc<std::sync::Mutex<Option<WatchInvalidation>>>,
}

impl Default for InjectedWatch {
    fn default() -> Self {
        Self {
            mailbox: Arc::default(),
            wake: async_channel::bounded(1),
            presence_change: Arc::default(),
        }
    }
}

impl InjectedWatch {
    fn injector(&self) -> impl Fn(WatchMessage) + use<> {
        let watch = self.clone();
        move |message| {
            crate::library_watch::lock_unpoisoned(&watch.mailbox).merge(message);
            let _ = watch.wake.0.try_send(());
        }
    }
}

impl crate::library_watch::LibraryWatch for InjectedWatch {
    fn receiver(&self) -> async_channel::Receiver<()> {
        self.wake.1.clone()
    }

    fn drain_messages(&self) -> Vec<WatchMessage> {
        crate::library_watch::lock_unpoisoned(&self.mailbox).take_messages()
    }

    fn rearm(&mut self) -> Result<(), crate::library_watch::LibraryWatchError> {
        Ok(())
    }

    fn catch_up_invalidation(&self) -> WatchInvalidation {
        WatchInvalidation {
            library: Some(crate::library_watch::LibraryWatchChange {
                resource_ids: None,
                root_changed: false,
                rescan: true,
            }),
            ..WatchInvalidation::default()
        }
    }

    fn poll_presence(&mut self) -> Option<WatchInvalidation> {
        crate::library_watch::lock_unpoisoned(&self.presence_change).take()
    }
}

#[test]
fn reading_usage_history_is_delivered_once_and_remembered() {
    let (mut state, receiver) = subscribed_delivery_registry();
    assert!(!registration(&mut state, &test_library()).usage_history_read);
    subscriber_delivery::deliver_usage_history_read(&mut state, &test_library());
    assert!(
        receiver
            .try_recv()
            .is_some_and(|delivery| delivery.usage_history_read)
    );
    assert!(registration(&mut state, &test_library()).usage_history_read);

    subscriber_delivery::deliver_usage_history_read(&mut state, &test_library());
    assert!(
        receiver.try_recv().is_none(),
        "later passes say nothing new"
    );
}

#[test]
fn the_harnesses_still_to_read_reach_windows_until_history_is_read() {
    use domain::harness::HarnessId;
    let (mut state, receiver) = subscribed_delivery_registry();
    subscriber_delivery::deliver_usage_history_reading(
        &mut state,
        &test_library(),
        vec![HarnessId::Cursor, HarnessId::Codex, HarnessId::Codex],
    );
    assert_eq!(
        receiver
            .try_recv()
            .and_then(|delivery| delivery.usage_history_reading),
        Some(vec![HarnessId::Codex, HarnessId::Cursor]),
        "sorted, each once"
    );
    assert_eq!(
        registration(&mut state, &test_library()).usage_history_reading,
        vec![HarnessId::Codex, HarnessId::Cursor]
    );

    subscriber_delivery::deliver_usage_history_read(&mut state, &test_library());
    let _ = receiver.try_recv();
    subscriber_delivery::deliver_usage_history_reading(
        &mut state,
        &test_library(),
        vec![HarnessId::Codex],
    );
    assert!(receiver.try_recv().is_none(), "history is already read");
}

pub(super) fn registration<'a>(
    state: &'a mut LibraryRegistry,
    library: &LibraryId,
) -> &'a mut LibraryRegistration {
    state
        .libraries
        .get_mut(library)
        .unwrap_or_else(|| panic!("registration"))
}

pub(super) fn show_detail(registration: &mut LibraryRegistration, id: Option<&str>) {
    registration
        .subscribers
        .get_mut(&1)
        .unwrap_or_else(|| panic!("subscriber"))
        .shown_resource = id.map(crate::test_id::<domain::identifiers::ResourceId>);
}

pub(super) fn publish_detail(registration: &mut LibraryRegistration, id: &str) {
    let admission = registration
        .queries
        .admit_read(LibraryQueryKey::ResourceDetail(crate::test_id::<
            domain::identifiers::ResourceId,
        >(id)));
    assert_eq!(
        registration.queries.complete_read(
            &admission,
            Ok(crate::library_queries::CachedQueryValue::ResourceDetail(
                Arc::new(crate::resource_test_support::test_resource_detail(
                    id, "revision", "Read me"
                ))
            ))
        ),
        ReadCompletion::Published
    );
}

fn detail_snapshot(
    state: &LibraryRegistry,
    library: &LibraryId,
    id: &str,
) -> QuerySnapshot<Arc<engine::read_models::ResourceDetail>> {
    state.libraries[library]
        .queries
        .snapshot::<engine::read_models::ResourceDetail>(&LibraryQueryKey::ResourceDetail(
            crate::test_id::<domain::identifiers::ResourceId>(id),
        ))
}

pub(super) fn next_detail_read(state: &LibraryRegistry, library: &LibraryId) -> Option<String> {
    match state.libraries[library]
        .scheduler
        .take_next_scheduled(runtime::scheduling::LibraryExecutionClass::InteractiveRead)
    {
        Some(runtime::scheduling::ScheduledLibraryWork::InteractiveRead(
            engine::library_runtime::InteractiveLibraryRead::Resource(id),
        )) => Some(id.as_str().to_owned()),
        Some(_) => panic!("unexpected interactive read"),
        None => None,
    }
}

fn deliver_batch(state: &mut LibraryRegistry, library: &LibraryId, messages: &[WatchMessage]) {
    let invalidation = watch_task::coalesce_watch_messages(messages);
    deliver_messages(state, library, messages, invalidation.as_ref());
}

pub(super) fn settle(cx: &TestAppContext) {
    for _ in 0..5 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
    }
}

pub(super) fn temp_root() -> TempDir {
    tempdir().unwrap_or_else(|error| panic!("temporary folder: {error}"))
}

fn register(cx: &TestAppContext, root: &Path) -> (SupervisorHandle, LibrarySubscription) {
    register_with(cx, root, |_| {})
}

pub(super) fn register_with(
    cx: &TestAppContext,
    root: &Path,
    configure: impl FnOnce(&SupervisorHandle),
) -> (SupervisorHandle, LibrarySubscription) {
    cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        configure(&handle);
        let subscription = handle.register_library_blocking(app, root)?;
        Ok::<_, SupervisorError>((handle, subscription))
    })
    .unwrap_or_else(|error| panic!("library registration: {error}"))
}

fn registered(cx: &TestAppContext) -> (TempDir, SupervisorHandle, LibrarySubscription) {
    let root = temp_root();
    let (handle, subscription) = register(cx, root.path());
    (root, handle, subscription)
}

/// Keeps the watcher's thread from waking the deterministic test scheduler.
fn stop_watching(handle: &SupervisorHandle, library: &LibraryId) {
    if let Some(registration) = handle.state.borrow_mut().libraries.get_mut(library) {
        registration.watch_task = watch_task::WatchTask::idle();
    }
}

/// Plugin records that can't be read are read again after a delay. No time passes here, so the
/// lane serves the next job only when it doesn't wait for that itself.
#[gpui::test]
fn a_failed_plugin_read_does_not_hold_up_other_maintenance(cx: &mut TestAppContext) {
    let (root, handle, subscription) = registered(cx);
    stop_watching(&handle, &subscription.library);
    settle(cx);
    let scheduler = handle.state.borrow().libraries[&subscription.library]
        .scheduler
        .clone();
    rusqlite::Connection::open(root.path().join("workspace.db"))
        .and_then(|database| database.execute_batch("DROP TABLE project_trust"))
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(scheduler.enqueue_plugin_observation());
    settle(cx);
    assert_eq!(scheduler.plugin_changes().failures(), 1);

    assert!(scheduler.enqueue_all_harness_reconciliation());
    settle(cx);
    assert!(!scheduler.harness_reconciliation_busy());
    drop(subscription);
}

fn library_host(handle: &SupervisorHandle, root: &Path) -> Arc<runtime::host::Host> {
    handle
        .state
        .borrow()
        .agent_hosts
        .find(Some(root))
        .unwrap_or_else(|error| panic!("CLI host: {}", error.message))
}

#[test]
fn filesystem_invalidation_preserves_unrelated_resource_details() {
    let (mut state, _mailbox) = subscribed_delivery_registry();
    let library = &test_library();
    {
        let registration = registration(&mut state, library);
        publish_detail(registration, "first");
        show_detail(registration, Some("first"));
    }
    let canonical = crate::library_watch::fixtures::canonical_write("second");
    deliver_batch(&mut state, library, &[WatchMessage::Event(canonical)]);
    assert!(detail_snapshot(&state, library, "first").is_ready());

    let source = Path::new("/native");
    let native = crate::library_watch::fixtures::source_change(source, &[source.join("SKILL.md")]);
    deliver_batch(&mut state, library, &[WatchMessage::Event(native)]);
    assert!(detail_snapshot(&state, library, "first").is_ready());
    assert_eq!(next_detail_read(&state, library), None);

    let keys = subscriber_delivery::invalidate_mutation_queries(
        registration(&mut state, library),
        &engine::mutations::MutationOutcome::Resource {
            resource_id: crate::test_id::<domain::identifiers::ResourceId>("second"),
        },
    );
    assert!(
        !keys.contains(&LibraryQueryKey::ResourceDetail(crate::test_id::<
            domain::identifiers::ResourceId,
        >("first")))
    );
    assert!(detail_snapshot(&state, library, "first").is_ready());

    let mut installed = |replaced| {
        let keys = subscriber_delivery::invalidate_mutation_queries(
            registration(&mut state, library),
            &engine::mutations::MutationOutcome::Installed {
                installation_id: "receipt".into(),
                resource_id: crate::test_id("second"),
                replaced,
            },
        );
        detail_snapshot(&state, library, "first")
            .is_stale()
            .then_some(keys)
    };
    assert_eq!(installed(Vec::new()), None);
    assert!(installed(vec![crate::test_id("first")]).is_some());
    publish_detail(registration(&mut state, library), "first");

    deliver_batch(
        &mut state,
        library,
        &[WatchMessage::Error("continuity lost".into())],
    );
    assert!(detail_snapshot(&state, library, "first").is_stale());
    assert_eq!(next_detail_read(&state, library).as_deref(), Some("first"));

    show_detail(registration(&mut state, library), None);
    let keys = subscriber_delivery::invalidate_resource_mutation_queries(registration(
        &mut state, library,
    ));
    for key in keys {
        subscriber_delivery::deliver_query_update(&mut state, library, &key);
    }
    assert_eq!(
        next_detail_read(&state, library),
        None,
        "a stale detail no window shows waits until it is selected again"
    );
}

#[test]
fn deleting_a_shown_resource_evicts_its_detail_and_never_reads_it_again() {
    let (mut state, _mailbox) = subscribed_delivery_registry();
    let library = &test_library();
    {
        let registration = registration(&mut state, library);
        publish_detail(registration, "first");
        show_detail(registration, Some("first"));
    }
    let delete_keys = subscriber_delivery::invalidate_mutation_queries(
        registration(&mut state, library),
        &engine::mutations::MutationOutcome::ResourceDeleted {
            resource_id: crate::test_id::<domain::identifiers::ResourceId>("first"),
            native_artifact_count: 0,
        },
    );
    assert!(
        !delete_keys.contains(&LibraryQueryKey::ResourceDetail(crate::test_id::<
            domain::identifiers::ResourceId,
        >("first")))
    );
    assert_eq!(
        detail_snapshot(&state, library, "first"),
        QuerySnapshot::Unrequested
    );
    for key in delete_keys {
        subscriber_delivery::deliver_query_update(&mut state, library, &key);
    }
    assert_eq!(next_detail_read(&state, library), None);
}

#[test]
fn explicit_refresh_revalidates_the_shown_detail_while_automatic_work_is_paused() {
    let library = &test_library();
    let (mut state, _mailbox) = subscribed_delivery_registry();
    state.energy_constrained = true;
    {
        let registration = registration(&mut state, library);
        publish_detail(registration, "active");
        show_detail(registration, Some("active"));
    }

    state.invalidate_resource_queries(library, false);
    assert!(next_detail_read(&state, library).is_none());

    state.invalidate_resource_queries(library, true);
    assert_eq!(next_detail_read(&state, library).as_deref(), Some("active"));
    assert!(next_detail_read(&state, library).is_none());

    show_detail(registration(&mut state, library), None);
    state.invalidate_resource_queries(library, true);
    assert!(detail_snapshot(&state, library, "active").is_stale());
    assert!(next_detail_read(&state, library).is_none());
}

#[test]
fn a_shown_detail_invalidated_mid_read_is_read_again_once_that_read_completes() {
    let (mut state, _mailbox) = subscribed_delivery_registry();
    let library = &test_library();
    let key = LibraryQueryKey::ResourceDetail(crate::test_id("shown"));
    let detail = crate::resource_test_support::test_resource_detail("shown", "revision", "Read me");
    let continuity_lost = [WatchMessage::Error("continuity lost".into())];
    {
        let registration = registration(&mut state, library);
        publish_detail(registration, "shown");
        show_detail(registration, Some("shown"));
    }
    deliver_batch(&mut state, library, &continuity_lost);
    assert_eq!(next_detail_read(&state, library).as_deref(), Some("shown"));
    let admission = registration(&mut state, library).queries.admit_read(key);

    deliver_batch(&mut state, library, &continuity_lost);
    assert!(
        detail_snapshot(&state, library, "shown").is_loading(),
        "the read in flight stays the one awaited"
    );
    assert_eq!(next_detail_read(&state, library), None);

    deliver_resource(
        &mut state,
        library,
        &admission,
        LibraryResourceUpdate::Updated(Box::new(detail.clone())),
    );
    assert_eq!(
        detail_snapshot(&state, library, "shown"),
        QuerySnapshot::Stale {
            retained: Some(Arc::new(detail)),
        },
        "the superseded read's result is discarded"
    );
    assert_eq!(next_detail_read(&state, library).as_deref(), Some("shown"));
    assert_eq!(
        next_detail_read(&state, library),
        None,
        "exactly one fresh read follows"
    );
}

#[test]
fn pausing_automatic_work_reads_a_status_that_waited_on_delivery_again() {
    let library = &test_library();
    let (mut state, _mailbox) = subscribed_delivery_registry();
    let scheduler = registration(&mut state, library).scheduler.clone();
    registration(&mut state, library)
        .queries
        .publish_status(Arc::new(LibraryStatusReadModel {
            awaiting_delivery_count: 2,
            ..LibraryStatusReadModel::empty(library.clone())
        }));
    assert!(scheduler.enqueue_harness_reconciliation_request(
        runtime::reconciliation_request::HarnessReconciliationRequest::resource(crate::test_id(
            "resource"
        ))
    ));

    state.set_energy_constrained(true);

    assert!(!scheduler.awaits_delivery());
    assert!(matches!(
        scheduler.take_next_scheduled(runtime::scheduling::LibraryExecutionClass::Maintenance),
        Some(runtime::scheduling::ScheduledLibraryWork::Maintenance(
            BackgroundLibraryMaintenance::Reconcile(request)
        )) if request.refresh
    ));
}

fn missing_source_observation(resource_id: &str) -> engine::read_models::SourceRefreshResult {
    engine::read_models::SourceRefreshResult {
        report: domain::discovery::DiscoveryReport {
            scanned_at: "2026-09-13T00:00:00.000Z".into(),
            items: Vec::new(),
            diagnostics: Vec::new(),
            excluded_surfaces: Vec::new(),
        },
        candidates: Vec::new(),
        watch_roots: Vec::new(),
        settling_edits: None,
        missing_sources: vec![engine::read_models::MissingTrackedSource {
            resource_id: resource_id.into(),
            resource_name: "Second".into(),
            source: domain::resource::NativeSourceRef {
                id: "source".into(),
                harness: domain::harness::HarnessId::ClaudeCode,
                scope: domain::resource::Scope::User,
                project_id: None,
                logical_path: "/native/SKILL.md".into(),
                real_path: "/native/SKILL.md".into(),
                format: domain::resource::RepresentationFormat::AgentSkill,
                adopted_digest: "bundle".into(),
                delivered_bundle_digest: None,
                status: domain::resource::SourceStatus::Missing,
                ownership: domain::resource::SourceOwnership::Uncommitted,
                approved_digest: None,
                observed_digest: None,
            },
        }],
    }
}

#[test]
fn missing_source_observation_invalidates_only_changed_resource_details() {
    use crate::library_queries::CachedQueryValue;
    let (mut state, _mailbox) = subscribed_delivery_registry();
    let library = &test_library();
    let detail =
        crate::resource_test_support::test_resource_detail("second", "revision", "Read me");
    {
        let registration = registration(&mut state, library);
        let admission = registration
            .queries
            .admit_read(LibraryQueryKey::ResourceDetail(crate::test_id::<
                domain::identifiers::ResourceId,
            >("second")));
        assert_eq!(
            registration.queries.complete_read(
                &admission,
                Ok(CachedQueryValue::ResourceDetail(Arc::new(detail.clone())))
            ),
            ReadCompletion::Published
        );
        show_detail(registration, Some("second"));
    }
    subscriber_delivery::deliver_source(
        &mut state,
        library,
        &LibrarySourceUpdate::Updated(Arc::new(missing_source_observation("first"))),
    );
    assert!(
        detail_snapshot(&state, library, "second").is_ready(),
        "evidence about another Resource leaves the shown detail current"
    );
    assert_eq!(next_detail_read(&state, library), None);

    let mut observation = missing_source_observation("second");
    subscriber_delivery::deliver_source(
        &mut state,
        library,
        &LibrarySourceUpdate::Updated(Arc::new(observation.clone())),
    );
    assert!(detail_snapshot(&state, library, "second").is_stale());
    assert_eq!(next_detail_read(&state, library).as_deref(), Some("second"));

    observation.report.scanned_at = "2026-09-13T00:01:00.000Z".into();
    subscriber_delivery::deliver_source(
        &mut state,
        library,
        &LibrarySourceUpdate::Updated(Arc::new(observation)),
    );
    subscriber_delivery::deliver_source(
        &mut state,
        library,
        &LibrarySourceUpdate::Error(engine::errors::RequestError::Storage {
            detail: "source unavailable".to_owned(),
        }),
    );
    let snapshot = state.libraries[library]
        .queries
        .snapshot::<engine::read_models::ResourceDetail>(&LibraryQueryKey::ResourceDetail(
            crate::test_id::<domain::identifiers::ResourceId>("second"),
        ));
    assert_eq!(
        snapshot,
        QuerySnapshot::Stale {
            retained: Some(Arc::new(detail)),
        }
    );
    assert_eq!(
        next_detail_read(&state, library),
        None,
        "identical evidence never restarts the detail read"
    );
}

#[test]
fn subscriber_mailbox_coalesces_every_delivery_kind_into_one_wake() {
    let (mut state, mailbox) = subscribed_delivery_registry();
    let library = test_library();
    let watch = WatchMessage::Event(WatchInvalidation {
        library: Some(LibraryWatchChange {
            resource_ids: None,
            root_changed: true,
            rescan: false,
        }),
        sources: None,
        activity: None,
        harness_detection_changed: false,
        plugins: false,
        plugin_root_changed: false,
    });
    deliver_batch(&mut state, &library, std::slice::from_ref(&watch));
    let superseded = LibraryStatusUpdate::ActivityUnavailable;
    let latest = LibraryStatusUpdate::Updated(Arc::new(LibraryStatusReadModel::empty(
        LibraryId::from_u128(1),
    )));
    deliver_read_model(&mut state, &library, superseded);
    deliver_read_model(&mut state, &library, latest.clone());
    let source = LibrarySourceUpdate::Error(engine::errors::RequestError::Cancelled);
    subscriber_delivery::deliver_source(&mut state, &library, &source);
    let resource = LibraryResourceUpdate::Error {
        resource_id: crate::test_id::<domain::identifiers::ResourceId>("resource"),
        error: engine::errors::RequestError::Cancelled,
    };
    let admission =
        registration(&mut state, &library)
            .queries
            .admit_read(LibraryQueryKey::ResourceDetail(crate::test_id::<
                domain::identifiers::ResourceId,
            >("resource")));
    deliver_resource(&mut state, &library, &admission, resource);
    let prompt_keys = (0..16)
        .map(|index| LibraryQueryKey::PromptDetail(format!("prompt:{index}")))
        .collect::<Vec<_>>();
    for key in prompt_keys.iter().chain(&prompt_keys) {
        subscriber_delivery::deliver_query_update(&mut state, &library, key);
    }

    assert_eq!(mailbox.pending_wakes(), 1, "every kind shares one wake");
    let delivery = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("coalesced delivery"));
    assert_eq!(delivery.watch, vec![watch.clone()]);
    assert_eq!(delivery.status.as_deref(), Some(&latest));
    assert_eq!(delivery.source, Some(source));
    let detail_key = LibraryQueryKey::ResourceDetail(crate::test_id::<
        domain::identifiers::ResourceId,
    >("resource"));
    assert_eq!(
        delivery.queries,
        prompt_keys
            .into_iter()
            .chain([detail_key])
            .collect::<std::collections::HashSet<_>>()
    );
    assert_eq!(mailbox.pending_wakes(), 0);
    assert!(mailbox.try_recv().is_none());

    state.energy_constrained = true;
    deliver_batch(&mut state, &library, std::slice::from_ref(&watch));
    assert!(
        mailbox
            .try_recv()
            .is_none_or(|delivery| delivery.watch.is_empty()),
        "constrained automatic work withholds refresh-triggering watch messages"
    );
}

#[gpui::test]
fn harness_detection_never_runs_on_the_foreground(cx: &mut TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    let detections = Arc::new(AtomicUsize::new(0));
    {
        let probe = Arc::clone(&detections);
        let mut state = handle.state.borrow_mut();
        state.harness_detection = registry::HarnessDetectionCache::Empty;
        state.harness_detector = Arc::new(move |host: &HarnessHost| {
            probe.fetch_add(1, Ordering::SeqCst);
            engine::harness_catalog::HarnessConfigurationReadModel {
                confirmed: host.is_confirmed(),
                harnesses: vec![engine::harness_catalog::DeviceHarnessState {
                    harness: domain::harness::HarnessId::Codex,
                    detected: true,
                    enabled: true,
                    active: true,
                    folder: None,
                    folder_from_env: None,
                }],
            }
        });
    }

    let placeholder = cx.update(|_| handle.state.borrow_mut().harness_read_model());
    assert!(placeholder.harnesses.iter().all(|state| !state.detected));
    assert!(
        handle
            .state
            .borrow_mut()
            .harness_read_model()
            .active()
            .is_empty()
    );
    assert_eq!(detections.load(Ordering::SeqCst), 0);

    assert!(cx.update(|app| {
        handle.configure_harnesses(app, true, [domain::harness::HarnessId::Codex])
    }));
    assert!(handle.state.borrow().harness_host.is_confirmed());
    let windows_see_the_new_configuration = cx.update(|app| {
        let availability = app.global::<ApplicationSupervisor>().harness_availability();
        let read_model = availability.read(app).read_model();
        read_model.confirmed
            && read_model
                .harnesses
                .iter()
                .any(|state| state.harness == domain::harness::HarnessId::Codex && state.enabled)
    });
    assert!(windows_see_the_new_configuration);
    assert_eq!(
        detections.load(Ordering::SeqCst),
        0,
        "detection waits for the background executor"
    );
    cx.run_until_parked();
    assert_eq!(detections.load(Ordering::SeqCst), 1);
    assert_eq!(
        handle.state.borrow_mut().harness_read_model().active(),
        vec![domain::harness::HarnessId::Codex]
    );
    assert!(matches!(
        handle.state.borrow().harness_detection,
        registry::HarnessDetectionCache::Detected(..)
    ));
}

#[gpui::test]
fn shutdown_marks_process_host_terminal_and_blocks_new_registrations(cx: &mut TestAppContext) {
    let root = temp_root();
    crate::library_test_support::write_current_schema_library(root.path());

    let result = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        let subscription = handle
            .register_library_blocking(app, root.path())
            .unwrap_or_else(|error| panic!("library registration: {error}"));
        let library = subscription.library_id().clone();
        drop(subscription);
        handle.shutdown();
        assert!(!handle.request_refresh(&library));
        handle.register_library_blocking(app, root.path())
    });
    assert!(matches!(result, Err(SupervisorError::ShuttingDown)));
}

#[gpui::test]
fn shutdown_drain_completes_once_owned_tasks_observe_teardown(cx: &mut TestAppContext) {
    let (_root, handle, subscription) = registered(cx);
    cx.run_until_parked();

    let drained = Rc::new(Cell::new(false));
    let observed = Rc::clone(&drained);
    cx.update(|app| {
        let background = app.background_executor().clone();
        app.spawn(async move |_| {
            handle.shutdown_and_drain(&background).await;
            observed.set(true);
        })
        .detach();
    });
    cx.run_until_parked();

    assert!(
        drained.get(),
        "shutdown drain waited on tasks that can never observe teardown"
    );
    drop(subscription);
}

/// Mirrors GPUI's native `PlatformScheduler::block`, which never pumps the foreground executor
/// during `App::shutdown` on macOS.
fn block_without_pumping_foreground<F: Future>(
    future: F,
    timeout: std::time::Duration,
) -> Option<F::Output> {
    use std::sync::Arc;
    use std::task::{Context, Poll, Wake, Waker};

    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
        fn wake_by_ref(self: &Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return Some(output);
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        std::thread::park_timeout(remaining);
    }
}

#[gpui::test]
fn shutdown_drain_completes_without_pumping_the_foreground_executor(cx: &mut TestAppContext) {
    let root = temp_root();
    let socket_dir = tempfile::tempdir().unwrap_or_else(|error| panic!("socket tempdir: {error}"));
    let socket_path = socket_dir.path().join("run").join("k.sock");
    let (handle, subscription) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().agent_socket_path = Some(socket_path.clone());
        let subscription = handle
            .register_library_blocking(app, root.path())
            .unwrap_or_else(|error| panic!("library registration: {error}"));
        (handle, subscription)
    });
    settle(cx);
    assert_eq!(
        cx.update(|app| app.global::<ApplicationSupervisor>().cli_socket_status()),
        crate::supervisor::CliSocketStatus::Running
    );
    assert!(
        socket_path.exists(),
        "expected IPC socket to be bound before shutdown"
    );
    let work = cx.update(|app| handle.begin_shutdown(app.background_executor()));
    let finished =
        block_without_pumping_foreground(work.drain(), std::time::Duration::from_secs(2));
    assert!(
        finished.is_some(),
        "shutdown drain deadlocked waiting on foreground tasks while the main thread was parked"
    );
    assert!(
        !socket_path.exists(),
        "IPC socket was not removed by background drain"
    );
    drop(subscription);
}

#[gpui::test]
fn subscribing_to_an_existing_library_admits_no_work_and_delivers_no_placeholder(
    cx: &mut TestAppContext,
) {
    let (root, handle, first) = registered(cx);
    let library = first.library_id().clone();
    let scheduler = handle.state.borrow().libraries.get(&library).map_or_else(
        || panic!("registered library missing"),
        |registration| registration.scheduler.clone(),
    );
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Reconcile(request))
            if request.refresh && request.sources.is_none()
    ));
    assert!(scheduler.take_next_maintenance().is_none());

    let second = cx
        .update(|app| handle.register_library_blocking(app, root.path()))
        .unwrap_or_else(|error| panic!("existing library subscription: {error}"));
    assert!(scheduler.take_next_maintenance().is_none());
    assert!(
        second
            .mailbox()
            .try_recv()
            .and_then(|delivery| delivery.status)
            .is_none()
    );

    second.unregister();
    first.unregister();
}

#[gpui::test]
fn library_lock_contention_does_not_gate_read_only_host_refresh(cx: &mut TestAppContext) {
    let root = temp_root();
    crate::library_test_support::write_current_schema_library(root.path());
    storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("initialize library: {error}"));

    let held = LibraryWriteSession::acquire(root.path())
        .unwrap_or_else(|error| panic!("first library lock: {error}"));
    assert!(matches!(
        LibraryWriteSession::acquire(root.path()),
        Err(AuthoringError::Locked { .. })
    ));

    let (_, subscription) = register(cx, root.path());
    let mailbox = subscription.mailbox();
    settle(cx);
    assert!(matches!(
        mailbox
            .try_recv()
            .and_then(|delivery| delivery.status)
            .as_deref(),
        Some(
            LibraryStatusUpdate::Updated(_)
                | LibraryStatusUpdate::ActivityUpdated(_)
                | LibraryStatusUpdate::ActivityUnavailable
        )
    ));

    drop(held);
    subscription.unregister();
}

#[gpui::test]
fn supervisor_executes_initial_schema_refresh_off_foreground(cx: &mut TestAppContext) {
    let root = temp_root();
    crate::library_test_support::write_current_schema_library(root.path());

    let (_, subscription) = register(cx, root.path());
    let mailbox = subscription.mailbox();

    settle(cx);

    let delivery = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("initial delivery"));
    let update = delivery
        .status
        .unwrap_or_else(|| panic!("initial read model"));
    match &*update {
        LibraryStatusUpdate::Updated(read_model)
        | LibraryStatusUpdate::ActivityUpdated(read_model) => {
            assert_eq!(read_model.resource_count, 0);
            assert_eq!(read_model.attention_count, 0);
            assert_eq!(read_model.installed_target_count, 0);
        }
        LibraryStatusUpdate::ActivityUnavailable => {}
        LibraryStatusUpdate::Error(error) => {
            panic!("initial refresh returned an error: {error}");
        }
    }

    assert!(subscription.request_page(&ResourcePageRequest::new(0, 25, "", None)));
    settle(cx);
    let keys = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("initial resource query"))
        .queries;
    assert!(matches!(
        keys.iter().next(),
        Some(crate::library_queries::LibraryQueryKey::ResourceCollection(
            _
        ))
    ));

    assert!(subscription.request_page(&ResourcePageRequest::new(0, 25, "", None)));
    let cached_keys = mailbox
        .try_recv()
        .unwrap_or_else(|| panic!("cached resource query"))
        .queries;
    assert_eq!(cached_keys, keys);

    subscription.unregister();
}

fn assert_initial_observation_complete(handle: &SupervisorHandle, library: &LibraryId) {
    let state = handle.state.borrow();
    let registration = state
        .libraries
        .get(library)
        .unwrap_or_else(|| panic!("registered library missing"));
    assert_eq!(
        registration.scheduler.initial_observation_state(),
        InitialObservationState::Complete
    );
}

#[gpui::test]
fn initial_observation_completes_without_a_window_page(cx: &mut TestAppContext) {
    let root = temp_root();
    let source_root = root.path().join("sources");
    fs::create_dir_all(&source_root).unwrap_or_else(|error| panic!("create source root: {error}"));
    crate::library_test_support::write_current_schema_library(root.path());

    let (handle, subscription) = register(cx, root.path());
    let library = subscription.library_id().clone();
    // Tests select no Harness, so no source root is derived on its own.
    cx.update(|app| {
        handle.state.borrow_mut().update_library_sources(
            &handle,
            app,
            &library,
            registry::WatchRoots {
                sources: vec![source_root],
                plugins: Vec::new(),
            },
            false,
        );
    });

    settle(cx);

    assert_initial_observation_complete(&handle, &library);

    assert!(subscription.request_page(&ResourcePageRequest::new(25, 25, "", None)));

    settle(cx);

    assert_initial_observation_complete(&handle, &library);

    assert!(subscription.request_page(&ResourcePageRequest::new(0, 25, "", None)));

    assert_initial_observation_complete(&handle, &library);

    settle(cx);

    assert_initial_observation_complete(&handle, &library);

    subscription.unregister();
}

#[gpui::test]
fn cli_mutations_run_through_the_write_fifo_and_refresh_window_read_models(
    cx: &mut TestAppContext,
) {
    use protocol::request::{Request, RequestEnvelope};
    let (_root, handle, subscription) = registered(cx);
    let mailbox = subscription.mailbox();
    settle(cx);
    while mailbox.try_recv().is_some() {}
    let host = handle.command_line_host_for_test();

    // The CLI host blocks its caller until this thread runs the lanes. Its thread wakes them, which
    // the test scheduler reports as an error unless parking is allowed first.
    cx.executor().allow_parking();
    let (answered, response) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = answered.send_blocking(host.handle(RequestEnvelope {
            actor: Some("cli:test".to_owned()),
            ..RequestEnvelope::new(Request::ResourceCreate {
                kind: domain::resource::ResourceKind::Skill,
                name: "From The Cli".to_owned(),
                description: String::new(),
                content: "# From the CLI".to_owned(),
                tags: Vec::new(),
                project_id: None,
                idempotency_key: None,
            })
        }));
    });
    let response = cx
        .foreground_executor()
        .block_test(response.recv())
        .unwrap_or_else(|_| panic!("the CLI request thread exited without answering"));
    assert!(response.ok, "{response:?}");
    settle(cx);
    match mailbox
        .try_recv()
        .and_then(|delivery| delivery.status)
        .as_deref()
    {
        Some(LibraryStatusUpdate::Updated(read_model)) => assert_eq!(read_model.resource_count, 1),
        other => panic!("windows must receive the committed read model, got {other:?}"),
    }
    subscription.unregister();
}

#[gpui::test]
fn registered_libraries_are_served_to_the_cli_until_unregistered(cx: &mut TestAppContext) {
    let (root, handle, subscription) = registered(cx);
    assert!(
        handle
            .state
            .borrow()
            .agent_hosts
            .find(Some(root.path()))
            .is_ok()
    );
    let cli_session = handle.command_line_host_for_test();
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("library location: {error}"));
    subscription.unregister();
    cx.run_until_parked();
    assert_no_library_served(&handle);
    assert!(
        matches!(
            runtime::owner::RuntimeOwner::acquire(&location),
            Err(runtime::owner::AlreadyOwned::Held { .. })
        ),
        "the owner lock outlives the registration while a session holds the runtime"
    );
    drop(cli_session);
    assert!(
        runtime::owner::RuntimeOwner::acquire(&location).is_ok(),
        "the last runtime reference releases the owner lock"
    );
}

#[gpui::test]
fn registration_opens_off_the_foreground_and_settles_with_the_subscription(
    cx: &mut TestAppContext,
) {
    let root = temp_root();
    let (release_open, open_gate) = async_channel::bounded::<()>(1);
    let (handle, first, second) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().open_gate = Some(open_gate);
        let first = handle.register_library(app, root.path());
        let second = handle.register_library(app, root.path());
        (handle, first, second)
    });
    cx.run_until_parked();

    cx.update(|_| {
        let state = handle.state.borrow();
        assert!(
            state.libraries.is_empty(),
            "nothing registers while the open is held"
        );
        assert_eq!(
            state.opening.len(),
            1,
            "both registrations await one shared open"
        );
    });

    drop(release_open);
    let first = cx
        .foreground_executor()
        .block_test(first)
        .unwrap_or_else(|error| panic!("first registration: {error}"));
    let second = cx
        .foreground_executor()
        .block_test(second)
        .unwrap_or_else(|error| panic!("second registration: {error}"));
    assert_eq!(first.library_id(), second.library_id());
    cx.update(|_| {
        let state = handle.state.borrow();
        assert_eq!(state.libraries.len(), 1);
        assert!(state.opening.is_empty());
    });
    first.unregister();
    second.unregister();
}

#[gpui::test]
fn an_abandoned_open_completes_and_releases_its_library(cx: &mut TestAppContext) {
    let root = temp_root();
    let (release, gate) = async_channel::bounded::<()>(1);
    let (handle, registration) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().open_gate = Some(gate);
        let registration = handle.register_library(app, root.path());
        (handle, registration)
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_| handle.state.borrow().opening.len()), 1);

    drop(registration);
    drop(release);
    settle(cx);
    cx.update(|_| {
        let state = handle.state.borrow();
        assert!(
            state.libraries.is_empty(),
            "an abandoned open left a registration with no subscriber"
        );
        assert!(state.opening.is_empty());
    });
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("library location: {error}"));
    assert!(runtime::owner::RuntimeOwner::acquire(&location).is_ok());

    let subscription = cx
        .foreground_executor()
        .block_test(cx.update(|app| handle.register_library(app, root.path())))
        .unwrap_or_else(|error| panic!("registration: {error}"));
    subscription.unregister();
}

#[gpui::test]
fn aliases_of_a_new_library_folder_share_one_open(cx: &mut TestAppContext) {
    let parent = temp_root();
    let root = parent.path().join("new");
    let link = parent.path().join("link");
    std::os::unix::fs::symlink(parent.path(), &link)
        .unwrap_or_else(|error| panic!("symlink: {error}"));
    let alias = link.join("new");
    let (release, gate) = async_channel::bounded::<()>(1);
    let (handle, first, second) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().open_gate = Some(gate);
        let first = handle.register_library(app, &root);
        let second = handle.register_library(app, &alias);
        (handle, first, second)
    });
    cx.run_until_parked();
    assert_eq!(cx.update(|_| handle.state.borrow().opening.len()), 1);

    drop(release);
    let first = cx
        .foreground_executor()
        .block_test(first)
        .unwrap_or_else(|error| panic!("first registration: {error}"));
    let second = cx
        .foreground_executor()
        .block_test(second)
        .unwrap_or_else(|error| panic!("second registration: {error}"));
    assert_eq!(first.library_id(), second.library_id());
    first.unregister();
    second.unregister();
}

#[gpui::test]
fn every_registration_awaiting_a_failed_open_gets_its_error(cx: &mut TestAppContext) {
    let root = temp_root();
    std::fs::write(root.path().join("workspace.db"), "not a database")
        .unwrap_or_else(|error| panic!("corrupt database: {error}"));
    let (handle, first, second) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        let first = handle.register_library(app, root.path());
        let second = handle.register_library(app, root.path());
        (handle, first, second)
    });

    let first = cx.foreground_executor().block_test(first);
    let second = cx.foreground_executor().block_test(second);

    assert!(matches!(first, Err(SupervisorError::LibraryUnavailable(_))));
    assert!(matches!(
        second,
        Err(SupervisorError::LibraryUnavailable(_))
    ));
    cx.update(|_| assert!(handle.state.borrow().opening.is_empty()));
}

#[gpui::test]
fn a_library_moved_while_open_is_in_use_at_its_new_path(cx: &mut TestAppContext) {
    let parent = temp_root();
    let original = parent.path().join("original");
    let moved = parent.path().join("moved");
    let (handle, subscription) = register(cx, &original);
    stop_watching(&handle, &subscription.library);
    fs::rename(&original, &moved).unwrap_or_else(|error| panic!("move folder: {error}"));

    let registration = cx.update(|app| handle.register_library(app, &moved));
    let result = cx.foreground_executor().block_test(registration);

    assert!(matches!(result, Err(SupervisorError::LibraryInUse(_))));
    cx.update(|_| assert_eq!(handle.state.borrow().libraries.len(), 1));
    subscription.unregister();
}

#[gpui::test]
fn registration_of_an_owned_library_reports_library_in_use(cx: &mut TestAppContext) {
    let root = temp_root();
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("initialize library: {error}"));
    let _owner = runtime::owner::RuntimeOwner::acquire(&location)
        .unwrap_or_else(|error| panic!("owner lock: {error}"));

    let registration = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>()
            .handle()
            .register_library(app, root.path())
    });
    let result = cx.foreground_executor().block_test(registration);
    assert!(matches!(result, Err(SupervisorError::LibraryInUse(_))));
}

#[gpui::test]
fn agent_changes_apply_wake_watchers_and_are_reported_for_undo(cx: &mut TestAppContext) {
    use protocol::request::{Request, RequestEnvelope};
    let root = temp_root();
    let home = temp_root();
    let no_harnesses =
        || harnesses::configuration::HarnessConfiguration::new(true, std::iter::empty());
    let envelope = |actor: &str, request: Request| RequestEnvelope {
        actor: Some(actor.to_owned()),
        ..RequestEnvelope::new(request)
    };
    {
        let location = storage::library_location::resolve_library_location(root.path())
            .unwrap_or_else(|error| panic!("library location: {error}"));
        let runtime = runtime::library::LibraryRuntime::open(
            location,
            no_harnesses(),
            HarnessEnvironment::for_home(home.path()),
        )
        .unwrap_or_else(|error| panic!("seed runtime: {error}"));
        let seed = runtime::host::Host::new(Arc::new(runtime), runtime::host::LaneDriver::Inline)
            .with_policy(runtime::preferences::AgentWritePolicy::default);
        let created = seed.handle(envelope(
            "cli:test",
            Request::ResourceCreate {
                kind: domain::resource::ResourceKind::Skill,
                name: "Review".to_owned(),
                description: String::new(),
                content: "# Review\n".to_owned(),
                tags: Vec::new(),
                project_id: None,
                idempotency_key: None,
            },
        ));
        assert!(created.ok, "{created:?}");
    }
    let (handle, subscription) = register_with(cx, root.path(), |handle| {
        configure_for_test(&mut handle.state.borrow_mut(), no_harnesses());
    });
    let library = subscription.library_id().clone();
    let changes = handle
        .watch_proposals(&library)
        .unwrap_or_else(|| panic!("registered libraries serve proposals"));
    let host = handle.command_line_host_for_test();
    cx.run_until_parked();
    assert!(
        matches!(changes.try_recv(), Err(async_channel::TryRecvError::Empty)),
        "nothing was proposed yet"
    );

    let agent_changes = handle
        .watch_agent_changes(&library)
        .unwrap_or_else(|| panic!("registered libraries report agent changes"));

    // The host blocks its caller until this thread runs the lanes. Its thread wakes them, which
    // the test scheduler reports as an error unless parking is allowed first.
    cx.executor().allow_parking();
    let (answered, response) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = answered.send_blocking(host.handle_as(
            envelope(
                "agent:codex",
                Request::ResourcePropose {
                    kind: domain::resource::ResourceKind::Skill,
                    selector: "review".to_owned(),
                    if_match: None,
                    proposal_id: None,
                    name: Some("Review".to_owned()),
                    description: Some(String::new()),
                    content: Some("# Review\nProposed.\n".to_owned()),
                    tags: Some(Vec::new()),
                },
            ),
            &engine::operation::Actor::app(),
        ));
    });
    let proposed = cx
        .foreground_executor()
        .block_test(response.recv())
        .unwrap_or_else(|_| panic!("the request thread exited without answering"));
    assert!(proposed.ok, "{proposed:?}");
    cx.run_until_parked();
    assert!(changes.try_recv().is_ok(), "the change woke the watcher");
    let change = agent_changes
        .try_recv()
        .unwrap_or_else(|error| panic!("the agent's change was reported: {error}"));
    assert!(
        change.agent == "codex" && change.previous_revision_id.is_some(),
        "undo goes back to the version before"
    );
    assert_eq!(change.name, "Review", "the notification names the skill");

    let proposals = cx.update(|app| handle.read_proposals(&library, app));
    let proposals = cx
        .foreground_executor()
        .block_test(proposals)
        .unwrap_or_else(|error| panic!("read proposals: {error}"));
    assert!(proposals.content.is_empty(), "nothing waits for a yes");
    subscription.unregister();
}

#[gpui::test]
fn applied_updates_reach_the_windows_watching(cx: &mut TestAppContext) {
    let root = temp_root();
    let (handle, subscription) = register_with(cx, root.path(), |handle| {
        configure_for_test(
            &mut handle.state.borrow_mut(),
            harnesses::configuration::HarnessConfiguration::new(true, std::iter::empty()),
        );
    });
    let library = subscription.library_id().clone();
    let applied_updates = handle
        .watch_applied_updates(&library)
        .unwrap_or_else(|| panic!("registered libraries report applied updates"));
    let applied = vec![super::sources::AppliedUpdate {
        source: domain::upstream::UpstreamSourceKind::Git {
            url: domain::upstream::SourceUrl::parse("https://github.com/acme/skills")
                .unwrap_or_else(|error| panic!("source url: {error}")),
            path: None,
            reference: None,
        },
        member: runtime::sources::UpdatedMember {
            resource_id: crate::test_id("review"),
            name: "review".to_owned(),
            previous_revision_id: crate::test_id("rev-1"),
            revision_id: crate::test_id("rev-2"),
        },
    }];
    super::proposals::updates_applied(&mut handle.state.borrow_mut(), &library, &applied);
    assert_eq!(applied_updates.try_recv().ok(), Some(applied));
    subscription.unregister();
}

fn create_history_resource(root: &Path, content: &str) -> domain::identifiers::ResourceId {
    storage::authoring::ResourceAuthoring::default()
        .create_resource(
            root,
            domain::inputs::CreateResourceInput {
                name: "History".into(),
                description: String::new(),
                kind: domain::resource::ResourceKind::Skill,
                content: content.into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
        )
        .unwrap_or_else(|error| panic!("fixture resource: {error}"))
        .id
        .clone()
}

fn head_revision(
    root: &Path,
    resource_id: &domain::identifiers::ResourceId,
) -> domain::identifiers::RevisionId {
    storage::library_store::LibraryStore::open(root)
        .and_then(|store| store.resource_head(resource_id))
        .unwrap_or_else(|error| panic!("fixture head: {error}"))
        .unwrap_or_else(|| panic!("fixture head is missing"))
        .revision_id
}

#[gpui::test]
fn history_reads_answer_revision_files(cx: &mut TestAppContext) {
    let root = temp_root();
    let resource_id = create_history_resource(root.path(), "# History");
    let head = head_revision(root.path(), &resource_id);

    let (_, subscription) = register(cx, root.path());
    let requests = subscription.request_handle();
    let files = requests
        .request_revision_files(resource_id, head.clone())
        .unwrap_or_else(|| panic!("revision files request was not admitted"));
    settle(cx);

    let files = files
        .try_recv()
        .unwrap_or_else(|| panic!("revision files were not answered"))
        .unwrap_or_else(|error| panic!("revision files failed: {error}"));
    assert_eq!(files.revision_id, head);
    assert_eq!(
        files.files[0].content,
        engine::read_models::RevisionFileContent::Text("# History".into())
    );
    subscription.unregister();
}

fn register_second_window(
    cx: &TestAppContext,
    handle: &SupervisorHandle,
    root: &Path,
) -> LibrarySubscription {
    cx.foreground_executor()
        .block_test(cx.update(|app| handle.register_library(app, root)))
        .unwrap_or_else(|error| panic!("second window registration: {error}"))
}

fn answered<T>(response: &engine::responder::Response<T>, read: &str) -> T {
    response
        .try_recv()
        .unwrap_or_else(|| panic!("the {read} read was not answered"))
        .unwrap_or_else(|error| panic!("the {read} read failed: {error}"))
}

#[gpui::test]
fn two_windows_reading_heads_and_deletion_plans_at_once_each_get_them(cx: &mut TestAppContext) {
    let root = temp_root();
    let resource_id = create_history_resource(root.path(), "# History");
    let (handle, first) = register(cx, root.path());
    let second = register_second_window(cx, &handle, root.path());
    let windows = [&first, &second];

    let heads = windows.map(|window| {
        window
            .request_resource_heads(vec![resource_id.clone()])
            .unwrap_or_else(|| panic!("the heads read was not admitted"))
    });
    settle(cx);
    let [first_heads, second_heads] = heads.map(|response| answered(&response, "heads"));
    assert_eq!(first_heads, second_heads);
    let Some(Ok(Some(head))) = first_heads.into_iter().next() else {
        panic!("the Resource's head was not read");
    };
    let (head, content) = head.into_parts();
    let precondition = domain::lineage::Precondition::HeadAndBundle {
        head,
        bundle_digest: content.bundle_digest,
    };

    let plans = windows.map(|window| {
        window
            .request_resource_deletion_plans(vec![(resource_id.clone(), precondition.clone())])
            .unwrap_or_else(|| panic!("the deletion plans read was not admitted"))
    });
    settle(cx);
    for (window, response) in ["first", "second"].into_iter().zip(plans) {
        let plans = answered(&response, "deletion plans");
        assert!(
            matches!(plans.as_slice(), [Ok(plan)] if plan.resource_id == resource_id),
            "the {window} window's plans: {plans:?}"
        );
    }
    first.unregister();
    second.unregister();
}

#[gpui::test]
fn two_windows_reading_one_resource_at_once_each_get_their_answer(cx: &mut TestAppContext) {
    let library = TwoRevisionLibrary::register(cx);
    let root = library.root.path();
    let handle = cx.update(|app| app.global::<ApplicationSupervisor>().handle());
    let second = register_second_window(cx, &handle, root);
    let windows = [
        library.subscription.request_handle(),
        second.request_handle(),
    ];
    let resource_id = &library.resource_id;

    let versions = windows.each_ref().map(|window| {
        window
            .request_resource_revisions(resource_id.clone(), 32)
            .unwrap_or_else(|| panic!("the versions read was not admitted"))
    });
    let history = windows[0]
        .request_resource_history(resource_id.clone(), 32)
        .unwrap_or_else(|| panic!("the history read was not admitted"));
    let files = windows.each_ref().map(|window| {
        window
            .request_revision_files(resource_id.clone(), library.first.clone())
            .unwrap_or_else(|| panic!("the files read was not admitted"))
    });
    let drafts = windows.each_ref().map(|window| {
        window
            .request_resource_draft(resource_id.clone())
            .unwrap_or_else(|| panic!("the draft read was not admitted"))
    });
    settle(cx);

    let [first_versions, second_versions] =
        versions.map(|response| answered(&response, "versions"));
    assert_eq!(first_versions, second_versions);
    assert_eq!(
        first_versions
            .iter()
            .map(|revision| revision.revision_id().clone())
            .collect::<Vec<_>>(),
        [library.second.clone(), library.first.clone()]
    );
    assert_eq!(answered(&history, "history").len(), 2);
    let [first_files, second_files] = files.map(|response| answered(&response, "files"));
    assert_eq!(first_files.revision_id, library.first);
    assert_eq!(first_files, second_files);
    assert_eq!(
        drafts.map(|response| answered(&response, "draft")),
        [None, None]
    );
    second.unregister();
    library.subscription.unregister();
}

struct TwoRevisionLibrary {
    root: TempDir,
    resource_id: domain::identifiers::ResourceId,
    first: domain::identifiers::RevisionId,
    second: domain::identifiers::RevisionId,
    subscription: LibrarySubscription,
}

impl TwoRevisionLibrary {
    fn register(cx: &TestAppContext) -> Self {
        let root = temp_root();
        let resource_id = create_history_resource(root.path(), "# First");
        let first = head_revision(root.path(), &resource_id);
        storage::authoring::ResourceAuthoring::default()
            .update_resource(
                root.path(),
                domain::inputs::UpdateResourceInput {
                    id: resource_id.clone(),
                    name: "History".into(),
                    description: String::new(),
                    content: "# Second".into(),
                    tags: Vec::new(),
                    invocation_policy: domain::resource::InvocationPolicy::default(),
                },
                &domain::lineage::Precondition::Head(first.clone()),
            )
            .unwrap_or_else(|error| panic!("fixture update: {error}"));
        let second = head_revision(root.path(), &resource_id);
        let (handle, subscription) = register(cx, root.path());
        stop_watching(&handle, &subscription.library);
        Self {
            root,
            resource_id,
            first,
            second,
            subscription,
        }
    }

    fn head(&self) -> domain::identifiers::RevisionId {
        head_revision(self.root.path(), &self.resource_id)
    }

    fn restore_first(
        &self,
        cx: &TestAppContext,
        expected_head: &domain::identifiers::RevisionId,
    ) -> runtime::outcomes::LibraryMutationUpdate {
        let result = self
            .subscription
            .submit_mutation(engine::mutations::LibraryMutation::RestoreRevision {
                resource_id: self.resource_id.clone(),
                revision_id: self.first.clone(),
                expected_head_revision_id: expected_head.clone(),
            })
            .unwrap_or_else(|| panic!("restore was not admitted"));
        settle(cx);
        result
            .try_recv()
            .unwrap_or_else(|error| panic!("restore was not answered: {error}"))
    }
}

#[gpui::test]
fn a_page_requested_while_a_resource_change_runs_is_read_at_once(cx: &mut TestAppContext) {
    use engine::read_models::ResourcePage;

    let (_root, handle, subscription) = registered(cx);
    stop_watching(&handle, &subscription.library);
    let mailbox = subscription.mailbox();
    let requests = subscription.request_handle();
    let shown = ResourcePageRequest::new(0, 25, "", None);
    let filter_typed_during_the_change = ResourcePageRequest::new(0, 25, "added", None);
    settle(cx);
    assert!(subscription.request_page(&shown));
    settle(cx);
    while mailbox.try_recv().is_some() {}

    let result = subscription
        .submit_mutation(engine::mutations::LibraryMutation::CreateResource {
            input: domain::inputs::CreateResourceInput {
                name: "Added".into(),
                description: String::new(),
                kind: domain::resource::ResourceKind::Skill,
                content: "# Added".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            project_id: None,
            idempotency_key: None,
        })
        .unwrap_or_else(|| panic!("create was not admitted"));
    while mailbox.try_recv().is_some() {}

    for request in [&shown, &filter_typed_during_the_change] {
        assert!(subscription.request_page(request));
        let waiting = requests
            .page_snapshot_for_request::<ResourcePage>(request)
            .unwrap_or_else(|| panic!("registered Library"));
        assert_eq!(
            waiting.error(),
            None,
            "a read during a change must not fail"
        );
    }

    settle(cx);
    assert!(
        result.try_recv().is_ok(),
        "the create was answered once the lanes ran"
    );
    let mut woken = Vec::new();
    while let Some(delivery) = mailbox.try_recv() {
        woken.extend(delivery.queries.iter().cloned());
    }
    for request in [&shown, &filter_typed_during_the_change] {
        assert!(
            woken.contains(&LibraryQueryStore::resource_key(request)),
            "the commit must wake a window showing {request:?}"
        );
    }

    assert!(subscription.request_page(&shown));
    settle(cx);
    let settled = requests
        .page_snapshot_for_request::<ResourcePage>(&shown)
        .unwrap_or_else(|| panic!("registered Library"));
    assert_eq!(settled.error(), None);
    assert!(settled.is_ready());
    assert_eq!(settled.into_data().map(|page| page.total_count), Some(1));

    subscription.unregister();
}

#[gpui::test]
fn a_copied_library_folder_does_not_attach_to_the_open_original(cx: &mut TestAppContext) {
    let parent = temp_root();
    let original = parent.path().join("original");
    let copy = parent.path().join("copy");
    storage::library_location::resolve_library_location(&original)
        .unwrap_or_else(|error| panic!("fixture Library: {error}"));
    fs::create_dir_all(&copy).unwrap_or_else(|error| panic!("copy folder: {error}"));
    let entries = fs::read_dir(&original).unwrap_or_else(|error| panic!("read fixture: {error}"));
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("workspace.db") {
            fs::copy(entry.path(), copy.join(name))
                .unwrap_or_else(|error| panic!("copy database: {error}"));
        }
    }

    let (handle, subscription) = register(cx, &original);
    let opening_copy = cx.update(|app| handle.register_library(app, &copy));
    let opened_copy = cx.foreground_executor().block_test(opening_copy);

    assert!(
        matches!(opened_copy, Err(SupervisorError::CopiedLibrary { .. })),
        "a copy must not attach to the registration of the folder it came from"
    );
    cx.run_until_parked();
    assert!(
        runtime::owner::RuntimeOwner::open(&copy).is_ok(),
        "the refused open releases the copy's owner lock"
    );
    cx.update(|_| {
        let state = handle.state.borrow();
        assert_eq!(state.libraries.len(), 1);
        assert!(state.libraries.contains_key(&subscription.library));
    });
    subscription.unregister();
}

#[gpui::test]
fn restore_is_refused_while_a_draft_is_pending(cx: &mut TestAppContext) {
    use domain::revision::RestoreRevisionError;
    use runtime::outcomes::LibraryMutationUpdate;

    let library = TwoRevisionLibrary::register(cx);
    let requests = library.subscription.request_handle();

    let draft = crate::resource_edit_session::drafts::build_resource_draft(
        crate::resource_edit_session::drafts::new_app_draft_id()
            .unwrap_or_else(|error| panic!("draft id: {error}")),
        library.resource_id.clone(),
        library.second.clone(),
        storage::library_store::LibraryStore::open(library.root.path())
            .and_then(|mut store| store.resource_revisions(library.resource_id.as_str(), 1))
            .unwrap_or_else(|error| panic!("head revision: {error}"))[0]
            .bundle_digest
            .as_str()
            .to_owned(),
        domain::resource::ResourceKind::Skill,
        &crate::resource_edit_session::ResourceEditSnapshot::new(
            "History".to_owned(),
            String::new(),
            Vec::new(),
            "# Unsaved".to_owned(),
        ),
        1,
    )
    .unwrap_or_else(|error| panic!("draft: {error}"));
    let draft_id = draft.draft_id().clone();
    let persisted = requests
        .persist_resource_draft(draft)
        .unwrap_or_else(|| panic!("draft write was not admitted"));
    settle(cx);
    assert!(matches!(persisted.try_recv(), Some(Ok(_))));
    let LibraryMutationUpdate::Error(error) = library.restore_first(cx, &library.second) else {
        panic!("a restore over a pending draft must be refused");
    };
    assert!(matches!(
        error.restore_error(),
        Some(RestoreRevisionError::DraftPending { .. })
    ));
    assert_eq!(library.head(), library.second);
    let cleared = requests
        .clear_resource_draft(library.resource_id.clone(), draft_id)
        .unwrap_or_else(|| panic!("draft clear was not admitted"));
    settle(cx);
    assert_eq!(cleared.try_recv(), Some(Ok(())));
    library.subscription.unregister();
}

#[gpui::test]
fn restore_against_a_moved_head_is_a_stale_head_conflict(cx: &mut TestAppContext) {
    use domain::revision::RestoreRevisionError;
    use runtime::outcomes::LibraryMutationUpdate;

    let library = TwoRevisionLibrary::register(cx);
    let LibraryMutationUpdate::Error(error) = library.restore_first(cx, &library.first) else {
        panic!("a restore against a moved head must be refused");
    };
    assert!(matches!(
        error.restore_error(),
        Some(RestoreRevisionError::StaleHead { .. })
    ));
    assert_eq!(library.head(), library.second);
    library.subscription.unregister();
}

#[gpui::test]
fn restore_appends_a_restored_head(cx: &mut TestAppContext) {
    use domain::revision::RevisionOrigin;
    use engine::mutations::MutationOutcome;
    use runtime::outcomes::LibraryMutationUpdate;

    let library = TwoRevisionLibrary::register(cx);
    let LibraryMutationUpdate::Completed {
        outcome: MutationOutcome::ResourceCommitted {
            head_revision_id, ..
        },
        ..
    } = library.restore_first(cx, &library.second)
    else {
        panic!("the restore must commit a new head");
    };
    assert_ne!(*head_revision_id, library.first);
    assert_eq!(*head_revision_id, library.head());

    let requests = library.subscription.request_handle();
    let history = requests
        .request_resource_revisions(library.resource_id.clone(), 32)
        .unwrap_or_else(|| panic!("history request was not admitted"));
    let files = requests
        .request_revision_files(library.resource_id.clone(), (*head_revision_id).clone())
        .unwrap_or_else(|| panic!("revision files request was not admitted"));
    settle(cx);
    let history = history
        .try_recv()
        .unwrap_or_else(|| panic!("history was not answered"))
        .unwrap_or_else(|error| panic!("history failed: {error}"));
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].revision_id(), &*head_revision_id);
    assert_eq!(
        history[0].origin(),
        Some(&RevisionOrigin::Restored {
            from_revision_id: library.first.clone(),
        })
    );
    let files = files
        .try_recv()
        .unwrap_or_else(|| panic!("revision files were not answered"))
        .unwrap_or_else(|error| panic!("revision files failed: {error}"));
    assert_eq!(
        files.files[0].content,
        engine::read_models::RevisionFileContent::Text("# First".into()),
        "the restored head has the first version's content"
    );
    library.subscription.unregister();
}

#[gpui::test]
fn opening_a_library_looks_for_no_git(cx: &mut TestAppContext) {
    let root = temp_root();
    let cache = temp_root();
    cx.update(|app| {
        crate::supervisor::sources::GitService::install(Some(cache.path()), app);
    });
    let (handle, subscription) = register(cx, root.path());
    cx.run_until_parked();
    let library = subscription.library_id().clone();
    cx.update(|app| handle.request_sources(&library, app));
    cx.run_until_parked();
    let read = subscription
        .request_handle()
        .snapshot::<Vec<engine::upstream::UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
        .and_then(QuerySnapshot::into_data);
    assert_eq!(read.map(|sources| sources.len()), Some(0));
    let git = cx
        .update(|app| crate::supervisor::sources::GitService::get(app))
        .unwrap_or_else(|| panic!("the app's git is installed"));
    assert!(
        !git.looked_for_git(),
        "git was looked for when a Library opened"
    );
    drop(subscription);
}

#[gpui::test]
fn asking_for_sources_invalidated_mid_read_starts_no_second_read(cx: &mut TestAppContext) {
    use crate::verify_faults::{FaultAnswer, ReadFault, VerifyFaults};
    use engine::commands::OperationKind;

    let root = temp_root();
    cx.update(|app| {
        VerifyFaults::install(
            app,
            &[ReadFault::new(OperationKind::ReadUpstream, FaultAnswer::Hold).times(1)],
        );
    });
    let (handle, subscription) = register(cx, root.path());
    cx.run_until_parked();
    let library = subscription.library_id().clone();
    let sources = || {
        subscription
            .request_handle()
            .snapshot::<Vec<engine::upstream::UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
            .unwrap_or_else(|| panic!("sources snapshot exists"))
    };
    cx.update(|app| handle.request_sources(&library, app));
    cx.run_until_parked();

    subscriber_delivery::invalidate_sources(&mut handle.state.borrow_mut(), &library);
    assert_eq!(sources(), QuerySnapshot::Loading { retained: None });

    cx.update(|app| handle.request_sources(&library, app));
    cx.run_until_parked();
    assert_eq!(
        sources(),
        QuerySnapshot::Loading { retained: None },
        "a second read would run unheld and settle the sources"
    );
    drop(subscription);
}

#[gpui::test]
fn completing_an_invalidated_in_flight_sources_read_reruns_automatically(cx: &mut TestAppContext) {
    let root = temp_root();
    let (handle, subscription) = register(cx, root.path());
    cx.run_until_parked();
    let library = subscription.library_id().clone();

    cx.update(|app| handle.request_sources(&library, app));
    {
        let mut state = handle.state.borrow_mut();
        subscriber_delivery::invalidate_sources(&mut state, &library);
        let snapshot = state.libraries[&library]
            .queries
            .snapshot::<Vec<engine::upstream::UpstreamSourceStatus>>(&LibraryQueryKey::Sources);
        assert_eq!(snapshot, QuerySnapshot::Loading { retained: None });
    }

    cx.run_until_parked();
    let snapshot = subscription
        .request_handle()
        .snapshot::<Vec<engine::upstream::UpstreamSourceStatus>>(&LibraryQueryKey::Sources)
        .unwrap_or_else(|| panic!("sources snapshot exists"));
    assert_eq!(snapshot, QuerySnapshot::Ready(Arc::new(Vec::new())));
    drop(subscription);
}

#[gpui::test]
fn unregistering_a_library_interrupts_its_host(cx: &mut TestAppContext) {
    let (root, handle, subscription) = registered(cx);
    let host = library_host(&handle, root.path());
    assert!(!host.interrupted(), "a registered host is not interrupted");
    subscription.unregister();
    cx.run_until_parked();
    assert!(
        host.interrupted(),
        "the host's in-flight fetch outlives its Library"
    );
}

#[gpui::test]
fn a_retired_library_admits_no_more_commands(cx: &mut TestAppContext) {
    let (root, handle, subscription) = registered(cx);
    let host = library_host(&handle, root.path());
    let read = |host: &runtime::host::Host| {
        let generation = host
            .runtime()
            .coordinator()
            .current_generation()
            .unwrap_or_else(|error| panic!("generation: {error}"));
        host.runtime().execute_direct(
            engine::commands::LibraryCommand::ReadResourceIds {
                generation,
                after: None,
                limit: 1,
            },
            engine::operation::Actor::app(),
        )
    };
    assert!(read(&host).is_ok(), "a served Library runs commands");

    subscription.unregister();
    cx.run_until_parked();

    let refused = read(&host);
    assert!(
        matches!(
            &refused,
            Err(runtime::errors::CommandFailure {
                class: engine::errors::FailureClass::Busy,
                detail,
            }) if *detail == engine::errors::AdmissionError::Closed.to_string()
        ),
        "the retired Library still ran a CLI session's command: {refused:?}"
    );
}

#[gpui::test]
fn shutdown_interrupts_every_host(cx: &mut TestAppContext) {
    let (root, handle, subscription) = registered(cx);
    let host = library_host(&handle, root.path());
    assert!(!host.interrupted());
    handle.shutdown();
    assert_no_library_served(&handle);
    assert!(host.interrupted(), "shutdown never reached the host");
    drop(subscription);
}

#[gpui::test]
fn re_picking_the_open_library_keeps_the_menu_bar_subscribed(cx: &mut TestAppContext) {
    let (root, handle, window) = registered(cx);
    let status = cx
        .foreground_executor()
        .block_test(cx.update(|app| {
            handle.register_library_with_interest(
                app,
                root.path(),
                LibrarySubscriptionInterest::STATUS,
            )
        }))
        .unwrap_or_else(|error| panic!("status registration: {error}"));
    let library = window.library_id().clone();

    let detached_window = window.registration_handle();
    drop(window);
    detached_window.unregister();
    let window = cx
        .foreground_executor()
        .block_test(cx.update(|app| handle.register_library(app, root.path())))
        .unwrap_or_else(|error| panic!("re-registration: {error}"));

    cx.update(|_| {
        let state = handle.state.borrow();
        let registration = state
            .libraries
            .get(&library)
            .unwrap_or_else(|| panic!("the re-picked Library is registered"));
        assert!(
            registration.subscribers.contains_key(&status.subscriber),
            "the re-pick dropped the menu bar's status subscription"
        );
    });
    drop(status);
    window.unregister();
}

#[gpui::test]
fn an_unregistered_library_retires_when_its_last_subscriber_leaves(cx: &mut TestAppContext) {
    let (root, handle, window) = registered(cx);
    let status = cx
        .foreground_executor()
        .block_test(cx.update(|app| {
            handle.register_library_with_interest(
                app,
                root.path(),
                LibrarySubscriptionInterest::STATUS,
            )
        }))
        .unwrap_or_else(|error| panic!("status registration: {error}"));

    window.unregister();
    assert_eq!(cx.update(|_| handle.state.borrow().libraries.len()), 1);
    drop(status);
    assert!(cx.update(|_| handle.state.borrow().libraries.is_empty()));
}

#[gpui::test]
fn quit_during_an_open_waits_for_the_open_to_release_the_library(cx: &mut TestAppContext) {
    let root = temp_root();
    let (release, gate) = async_channel::bounded::<()>(1);
    let (handle, registration) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().open_gate = Some(gate);
        let registration = handle.register_library(app, root.path());
        (handle, registration)
    });
    cx.run_until_parked();

    let drained = Rc::new(Cell::new(false));
    let observed = Rc::clone(&drained);
    let quitting = handle;
    cx.update(|app| {
        let background = app.background_executor().clone();
        app.spawn(async move |_| {
            quitting.shutdown_and_drain(&background).await;
            observed.set(true);
        })
        .detach();
    });
    cx.run_until_parked();
    assert!(
        !drained.get(),
        "quit finished while a Library was still opening"
    );

    drop(release);
    settle(cx);
    assert!(drained.get(), "quit never finished");
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("library location: {error}"));
    assert!(
        runtime::owner::RuntimeOwner::acquire(&location).is_ok(),
        "the Library opened during quit was still held after quit finished"
    );
    assert!(matches!(
        cx.foreground_executor().block_test(registration),
        Err(SupervisorError::ShuttingDown)
    ));
}

#[gpui::test]
fn quit_cancels_a_harness_detection_pass_in_flight(cx: &mut TestAppContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.state.borrow_mut().harness_detection = registry::HarnessDetectionCache::Empty;

    assert!(cx.update(|app| {
        handle.configure_harnesses(app, true, [domain::harness::HarnessId::Codex])
    }));
    handle.shutdown();
    settle(cx);

    assert!(
        !matches!(
            handle.state.borrow().harness_detection,
            registry::HarnessDetectionCache::Detected(..)
        ),
        "a detection pass landed after quit"
    );
}

pub(super) fn configure_for_test(
    registry: &mut LibraryRegistry,
    configuration: harnesses::configuration::HarnessConfiguration,
) {
    let environment = registry.harness_host.environment().clone();
    registry.harness_host = HarnessHost::new(configuration, environment);
}

fn detect_every_harness(
    host: &HarnessHost,
) -> engine::harness_catalog::HarnessConfigurationReadModel {
    let configuration = host.configuration();
    let mut read_model = engine::harness_catalog::HarnessConfigurationReadModel {
        confirmed: false,
        harnesses: harnesses::inventory::supported_harnesses()
            .into_iter()
            .map(|harness| engine::harness_catalog::DeviceHarnessState {
                harness,
                detected: true,
                enabled: false,
                active: false,
                folder: None,
                folder_from_env: None,
            })
            .collect(),
    };
    registry::reconfigure(&mut read_model, &configuration.snapshot());
    read_model
}

fn queued_harness_reconciliations(
    state: &LibraryRegistry,
    library: &LibraryId,
) -> Vec<domain::harness::HarnessId> {
    let scheduler = &state.libraries[library].scheduler;
    let mut harnesses = Vec::new();
    while let Some(work) =
        scheduler.take_next_scheduled(runtime::scheduling::LibraryExecutionClass::Maintenance)
    {
        if let runtime::scheduling::ScheduledLibraryWork::HarnessReconciliation(request) = work
            && let runtime::reconciliation_request::HarnessReconciliationScope::Harness(harness) =
                request.scope
        {
            harnesses.push(harness);
        }
    }
    harnesses.sort();
    harnesses
}

#[gpui::test]
fn a_replaced_detection_pass_keeps_the_work_of_the_change_it_replaced(cx: &mut TestAppContext) {
    use domain::harness::HarnessId;
    let (mut registry, _receiver) = subscribed_delivery_registry();
    configure_for_test(
        &mut registry,
        harnesses::configuration::HarnessConfiguration::new(true, []),
    );
    registry.harness_detector = Arc::new(detect_every_harness);
    let detected = detect_every_harness(&registry.harness_host);
    registry.harness_detection.install(detected, 0);
    let handle = SupervisorHandle {
        state: Rc::new(std::cell::RefCell::new(registry)),
    };

    cx.update(|app| {
        assert!(handle.configure_harnesses(app, true, [HarnessId::Codex]));
        assert!(handle.configure_harnesses(app, true, [HarnessId::Codex, HarnessId::ClaudeCode]));
    });
    settle(cx);

    let mut expected = vec![HarnessId::ClaudeCode, HarnessId::Codex];
    expected.sort();
    assert_eq!(
        queued_harness_reconciliations(&handle.state.borrow(), &test_library()),
        expected,
        "the replaced pass's newly active Harness was never reconciled"
    );
}

#[gpui::test]
fn a_slow_open_does_not_overwrite_a_newer_detection(cx: &mut TestAppContext) {
    let root = temp_root();
    let (release, gate) = async_channel::bounded::<()>(1);
    let (handle, registration) = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        let handle = app.global::<ApplicationSupervisor>().handle();
        handle.state.borrow_mut().open_gate = Some(gate);
        let registration = handle.register_library(app, root.path());
        (handle, registration)
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(detect_every_harness);
    assert!(cx.update(|app| {
        handle.configure_harnesses(app, true, [domain::harness::HarnessId::Codex])
    }));
    cx.run_until_parked();
    assert_eq!(
        handle.state.borrow_mut().harness_read_model().active(),
        vec![domain::harness::HarnessId::Codex]
    );

    drop(release);
    let subscription = cx
        .foreground_executor()
        .block_test(registration)
        .unwrap_or_else(|error| panic!("registration: {error}"));

    assert_eq!(
        handle.state.borrow_mut().harness_read_model().active(),
        vec![domain::harness::HarnessId::Codex],
        "the open's older detection replaced the newer pass"
    );
    subscription.unregister();
}

#[gpui::test]
fn a_failed_watcher_start_is_retried_by_the_next_sync(cx: &mut TestAppContext) {
    let library_root = temp_root();
    let (mut registry, _receiver) = subscribed_delivery_registry();
    let unwatchable_root = PathBuf::from("/");
    registration(&mut registry, &test_library()).root = unwatchable_root;
    let starts = Arc::clone(&registry.watch_starts);
    let handle = SupervisorHandle {
        state: Rc::new(std::cell::RefCell::new(registry)),
    };
    let roots = registry::WatchRoots {
        sources: vec![library_root.path().join("skills")],
        plugins: Vec::new(),
    };
    let sync = |cx: &mut TestAppContext| {
        cx.update(|app| {
            handle.state.borrow_mut().update_library_sources(
                &handle,
                app,
                &test_library(),
                roots.clone(),
                false,
            );
        });
        settle(cx);
    };

    sync(cx);
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    registration(&mut handle.state.borrow_mut(), &test_library()).root =
        library_root.path().to_path_buf();
    sync(cx);

    assert_eq!(
        starts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "a failed watcher start is never retried"
    );
    sync(cx);
    assert_eq!(
        starts.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "an installed watcher with the same roots is not restarted"
    );
}

#[gpui::test]
fn an_unchanged_detection_restarts_no_watcher(cx: &mut TestAppContext) {
    let library_root = temp_root();
    let (mut registry, _receiver) = subscribed_delivery_registry();
    registration(&mut registry, &test_library()).root = library_root.path().to_path_buf();
    registry.harness_detector = Arc::new(detect_every_harness);
    let detected = detect_every_harness(&registry.harness_host);
    registry.harness_detection.install(detected, 0);
    let starts = Arc::clone(&registry.watch_starts);
    let handle = SupervisorHandle {
        state: Rc::new(std::cell::RefCell::new(registry)),
    };
    let active = cx.update(|_| handle.state.borrow_mut().harness_read_model().active());
    cx.update(|app| {
        handle
            .state
            .borrow_mut()
            .refresh_harness_source_roots(&handle, app, true);
    });
    settle(cx);
    assert_eq!(starts.load(std::sync::atomic::Ordering::SeqCst), 1);

    cx.update(|app| {
        handle
            .state
            .borrow_mut()
            .detect_harnesses(&handle, app, Some(active.clone()));
    });
    settle(cx);

    assert_eq!(
        starts.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a detection that changed nothing active restarted the watcher"
    );
}

fn install_codex(home: &Path) {
    fs::create_dir_all(home.join(".codex")).unwrap_or_else(|error| panic!("codex folder: {error}"));
    let codex_bin = home.join(".local/bin/codex");
    fs::create_dir_all(codex_bin.parent().unwrap_or_else(|| panic!("bin dir")))
        .unwrap_or_else(|error| panic!("bin dir: {error}"));
    fs::write(&codex_bin, "#!/bin/sh\n").unwrap_or_else(|error| panic!("codex bin: {error}"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&codex_bin, fs::Permissions::from_mode(0o755))
            .unwrap_or_else(|error| panic!("chmod codex: {error}"));
    }
}

#[gpui::test]
fn opening_a_library_watches_its_projects_from_the_start(cx: &mut TestAppContext) {
    use domain::harness::HarnessId;
    let root = temp_root();
    let home = temp_root();
    install_codex(home.path());
    let project = home.path().join("comfy-app");
    fs::create_dir_all(&project).unwrap_or_else(|error| panic!("Project folder: {error}"));
    storage::library_store::LibraryStore::open(root.path())
        .and_then(|mut store| {
            store.publish_authoritative_snapshot(
                &domain::library::LibrarySnapshot {
                    projects: vec![domain::library::Project {
                        id: "project".into(),
                        name: "comfy-app".into(),
                        path: project.to_string_lossy().into_owned(),
                        resource_ids: Vec::new(),
                    }],
                    ..domain::library::LibrarySnapshot::default()
                },
                "previous-launch",
            )
        })
        .unwrap_or_else(|error| panic!("previous launch: {error}"));

    let (handle, subscription) = register_with(cx, root.path(), |handle| {
        handle.state.borrow_mut().harness_host =
            HarnessHost::at_home(home.path(), true, [HarnessId::Codex]);
    });
    settle(cx);

    let state = handle.state.borrow();
    let registration = &state.libraries[subscription.library_id()];
    assert!(
        registration
            .roots
            .sources
            .iter()
            .any(|root| root.starts_with(&project)),
        "{:?}",
        registration.roots.sources
    );
    assert_eq!(
        state.watch_starts.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "the first status restarted the watcher"
    );
    drop(state);
    subscription.unregister();
}

struct WatchedRegistration {
    _library_root: TempDir,
    _receiver: SubscriberMailboxReceiver,
    handle: SupervisorHandle,
    scheduler: LibraryScheduler,
    inject: Box<dyn Fn(WatchMessage)>,
    presence_change: Arc<std::sync::Mutex<Option<WatchInvalidation>>>,
}

impl WatchedRegistration {
    fn start(cx: &TestAppContext) -> Self {
        let library_root = temp_root();
        let (mut registry, receiver) = subscribed_delivery_registry();
        registration(&mut registry, &test_library()).root = library_root.path().to_path_buf();
        let runtime = InjectedWatch::default();
        let inject = Box::new(runtime.injector());
        let presence_change = Arc::clone(&runtime.presence_change);
        let handle = SupervisorHandle {
            state: Rc::new(std::cell::RefCell::new(registry)),
        };
        let scheduler = handle.state.borrow().libraries[&test_library()]
            .scheduler
            .clone();
        cx.update(|app| {
            let task = watch_task::spawn_watch_task(
                app,
                Box::new(runtime),
                Rc::downgrade(&handle.state),
                test_library(),
                scheduler.clone(),
            );
            registration(&mut handle.state.borrow_mut(), &test_library()).watch_task = task;
        });
        Self {
            _library_root: library_root,
            _receiver: receiver,
            handle,
            scheduler,
            inject,
            presence_change,
        }
    }

    fn replace(&self, cx: &TestAppContext) {
        cx.update(|app| {
            self.handle.state.borrow_mut().restart_watcher(
                &self.handle,
                app,
                &test_library(),
                None,
            );
        });
        settle(cx);
    }
}

#[gpui::test]
fn a_replaced_watcher_hands_over_the_activity_it_was_debouncing(cx: &mut TestAppContext) {
    let watched = WatchedRegistration::start(cx);
    (watched.inject)(WatchMessage::Event(WatchInvalidation {
        activity: Some(crate::library_watch::RootedRequest::activity_rescan(false)),
        ..WatchInvalidation::default()
    }));
    cx.run_until_parked();
    assert!(
        watched.scheduler.take_next_maintenance().is_none(),
        "the activity is still being debounced"
    );

    watched.replace(cx);

    assert!(
        matches!(
            watched.scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Activity(_))
        ),
        "the replaced watcher's pending activity was dropped"
    );
}

#[gpui::test]
fn a_harness_installed_just_before_the_watcher_is_replaced_is_detected(cx: &mut TestAppContext) {
    let watched = WatchedRegistration::start(cx);
    watched.handle.state.borrow_mut().harness_detector = Arc::new(detect_every_harness);
    cx.run_until_parked();
    *crate::library_watch::lock_unpoisoned(&watched.presence_change) = Some(WatchInvalidation {
        harness_detection_changed: true,
        ..WatchInvalidation::default()
    });

    watched.replace(cx);

    let detected = watched.handle.state.borrow().current_harness_read_model();
    assert!(detected.harnesses.iter().all(|harness| harness.detected));
}

#[gpui::test]
fn a_long_burst_of_changes_is_read_a_few_times_not_once_per_debounce(cx: &mut TestAppContext) {
    let watched = WatchedRegistration::start(cx);
    let source = PathBuf::from("/nonexistent/kitling-unit-test-home/.codex/skills");
    let pause = std::time::Duration::from_millis(200);
    let mut admitted = Vec::new();
    for step in 0..40_u32 {
        // Four seconds of changes, then four of quiet.
        if step < 20 {
            (watched.inject)(WatchMessage::Event(
                crate::library_watch::fixtures::source_change(
                    &source,
                    &[source.join(format!("skill-{step}"))],
                ),
            ));
        }
        cx.run_until_parked();
        cx.executor().advance_clock(pause);
        cx.run_until_parked();
        while watched.scheduler.take_next_maintenance().is_some() {
            admitted.push(pause * (step + 1));
        }
    }
    assert_eq!(
        admitted,
        [1_600, 3_200, 4_200].map(std::time::Duration::from_millis)
    );
}

#[gpui::test]
fn a_watcher_replaced_twice_still_hands_over_its_debounced_events(cx: &mut TestAppContext) {
    let watched = WatchedRegistration::start(cx);
    let source = PathBuf::from("/nonexistent/kitling-unit-test-home/.codex/skills");
    (watched.inject)(WatchMessage::Event(WatchInvalidation {
        sources: Some(crate::library_watch::RootedRequest {
            root_changed: false,
            request: engine::library_runtime::SourceRefreshRequest::dirty_roots([source.clone()]),
        }),
        ..WatchInvalidation::default()
    }));
    cx.run_until_parked();

    watched.replace(cx);
    watched.replace(cx);
    cx.executor()
        .advance_clock(crate::library_session::DEBOUNCE_DELAY * 2);
    settle(cx);

    assert!(
        matches!(
            watched.scheduler.take_next_maintenance(),
            Some(BackgroundLibraryMaintenance::Reconcile(request))
                if request
                    .sources
                    .as_ref()
                    .is_some_and(|sources| sources.dirty_roots == vec![source])
        ),
        "the first watcher's debounced events were dropped by the second replacement"
    );
}

#[gpui::test]
fn a_refused_detection_pass_follows_up_on_the_newer_detection(cx: &mut TestAppContext) {
    use domain::harness::HarnessId;
    let (mut registry, _receiver) = subscribed_delivery_registry();
    configure_for_test(
        &mut registry,
        harnesses::configuration::HarnessConfiguration::new(true, []),
    );
    registry.harness_detector = Arc::new(detect_every_harness);
    let detected = detect_every_harness(&registry.harness_host);
    registry.harness_detection.install(detected, 0);
    let handle = SupervisorHandle {
        state: Rc::new(std::cell::RefCell::new(registry)),
    };
    cx.update(|app| assert!(handle.configure_harnesses(app, true, [HarnessId::Codex])));

    {
        let mut state = handle.state.borrow_mut();
        let mut nothing_detected = detect_every_harness(&state.harness_host);
        for harness in &mut nothing_detected.harnesses {
            harness.detected = false;
            harness.active = false;
        }
        let ticket = state.next_detection_ticket();
        state.harness_detection.install(nothing_detected, ticket);
    }
    settle(cx);

    assert!(
        handle
            .state
            .borrow_mut()
            .harness_read_model()
            .active()
            .is_empty(),
        "the later-started detection stays installed"
    );
    assert_eq!(
        queued_harness_reconciliations(&handle.state.borrow(), &test_library()),
        Vec::<HarnessId>::new(),
        "the refused pass reconciled from its older detection"
    );
}

#[gpui::test]
fn a_changed_target_root_raises_a_notice_before_delivery(cx: &mut TestAppContext) {
    use domain::harness::HarnessId;
    let home = temp_root();
    install_codex(home.path());
    let root = temp_root();
    let environment = HarnessEnvironment::for_home(home.path());
    let mut targets = harnesses::inventory::discover_targets(&[], &environment);
    let codex = targets
        .iter_mut()
        .find(|target| target.harness == HarnessId::Codex)
        .unwrap_or_else(|| panic!("Codex has a user Target"));
    codex.root_path = home
        .path()
        .join("work/codex")
        .to_string_lossy()
        .into_owned();
    storage::library_store::LibraryStore::open(root.path())
        .and_then(|mut store| {
            store.publish_authoritative_snapshot(
                &domain::library::LibrarySnapshot {
                    targets,
                    ..domain::library::LibrarySnapshot::default()
                },
                "previous-launch",
            )
        })
        .unwrap_or_else(|error| panic!("previous launch: {error}"));
    let host = HarnessHost::at_home(home.path(), true, [HarnessId::Codex]);

    let (handle, subscription) = register_with(cx, root.path(), |handle| {
        handle.state.borrow_mut().harness_host = host.clone();
    });
    settle(cx);

    let changes = cx.update(|app| {
        app.global::<ApplicationSupervisor>()
            .harness_availability()
            .read(app)
            .root_changes()
            .to_vec()
    });
    assert_eq!(
        changes,
        [engine::harness_catalog::TargetRootChange {
            harness: HarnessId::Codex,
            previous: "~/work/codex".to_owned(),
            current: "~/.codex".to_owned(),
        }]
    );
    let configuration = host.configuration();
    assert!(
        !configuration
            .delivery_harnesses(host.environment())
            .contains(&HarnessId::Codex),
        "Codex is delivered to before the person chose its folder"
    );

    cx.update(|app| handle.use_new_harness_folder(HarnessId::Codex, app));
    assert!(
        configuration
            .delivery_harnesses(host.environment())
            .contains(&HarnessId::Codex)
    );
    subscription.unregister();
}

fn assert_no_library_served(handle: &SupervisorHandle) {
    let found = handle.state.borrow().agent_hosts.find(None).map(|_| ());
    assert!(
        matches!(
            &found,
            Err(protocol::response::ErrorBody {
                code: protocol::response::ErrorCode::AppUnavailable,
                ..
            })
        ),
        "{found:?}"
    );
}

#[gpui::test]
fn external_owner_lock_fails_without_waiting_for_in_process_release(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap_or_else(|error| panic!("tempdir: {error}"));
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("location: {error}"));
    let _external_owner = runtime::owner::RuntimeOwner::acquire(&location)
        .unwrap_or_else(|error| panic!("owner: {error}"));
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });

    let started = std::time::Instant::now();
    let result = cx.update(|app| handle.register_library_blocking(app, root.path()));
    let elapsed = started.elapsed();

    let error = result.err();
    assert!(
        matches!(error, Some(SupervisorError::LibraryInUse(_))),
        "expected LibraryInUse, got {error:?}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "external lock should fail fast instead of waiting 2s; took {elapsed:?}"
    );
}

#[test]
fn a_reopen_waits_for_a_retired_runtime_still_dropping_its_owner_lock() {
    let root = temp_root();
    let location = storage::library_location::resolve_library_location(root.path())
        .unwrap_or_else(|error| panic!("location: {error}"));
    let mut dropping_owner = Some(
        runtime::owner::RuntimeOwner::acquire(&location)
            .unwrap_or_else(|error| panic!("owner: {error}")),
    );
    let runtime_already_dropped = std::sync::Weak::new();
    let mut libraries = registry::LibraryRegistry::default();
    libraries.retiring_roots.insert(
        root.path().to_path_buf(),
        registry::Retirement::now(runtime_already_dropped),
    );
    let release = libraries.owner_release(root.path());
    let mut pauses = 0;

    let opened = registry::acquire_owner(root.path(), release, || {
        pauses += 1;
        drop(dropping_owner.take());
    });

    assert_eq!(
        opened
            .map(|owned| owned.location.id)
            .map_err(|error| error.to_string()),
        Ok(location.id)
    );
    assert_eq!(pauses, 1);
}
