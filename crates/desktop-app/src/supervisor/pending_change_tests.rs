//! Pending changes in the supervisor: per-Resource busy, publication beside a change in flight,
//! and settling only once the reads a window shows caught up.

use super::registry::LibraryRegistry;
use super::subscriber_delivery::{deliver_page, deliver_read_model, settle_resource_change};
use super::subscriber_mailbox::SubscriberMailboxReceiver;
use super::tests::{subscribed_delivery_registry, test_library};
use crate::library_queries::LibraryQueryStore;
use crate::pending_changes::{Expected, PendingChangeError};
use crate::query_state::QueryLoadState;
use domain::identifiers::ResourceId;
use engine::{
    ids::Generation,
    mutations::{DeletedResource, DeletionSkip, MutationOutcome, SkippedDeletion, StoppedDeletion},
    queries::ResourcePageRequest,
    read_models::{LibraryStatusReadModel, ResourcePage},
};
use runtime::outcomes::{
    LibraryMutationError, LibraryMutationUpdate, LibraryPageUpdate, LibraryStatusUpdate,
};
use runtime::scheduling::ResourceMutationId;
use std::sync::Arc;

fn id(name: &str) -> ResourceId {
    crate::test_id(name)
}

fn entry(name: &str) -> engine::read_models::ResourceListEntry {
    use engine::insights::activity::{ActivityWindow, ResourceInsightSummary};
    engine::read_models::ResourceListEntry {
        id: id(name),
        slug: crate::test_id(name),
        name: name.to_owned(),
        description: String::new(),
        kind: domain::resource::ResourceKind::Skill,
        file_count: 1,
        source_count: 0,
        tags: Vec::new(),
        available_harnesses: Vec::new(),
        plugin_harnesses: Vec::new(),
        harness_source_status: None,
        harness_installation_status: None,
        insights: ResourceInsightSummary::empty(ActivityWindow::Lifetime),
        head: None,
        off: false,
        origin_summary: None,
        edited_in: None,
    }
}

fn request() -> ResourcePageRequest {
    ResourcePageRequest::new(0, 25, "", None)
}

/// A submitted change of `names` to `expected`.
fn submit(
    registry: &mut LibraryRegistry,
    names: &[&str],
    expected: Expected,
) -> ResourceMutationId {
    let changes = &mut registry
        .libraries
        .get_mut(&test_library())
        .unwrap_or_else(|| panic!("registration"))
        .changes;
    let change = changes
        .request(names.iter().map(|name| id(name)), expected, 0)
        .unwrap_or_else(|error| panic!("admission: {error}"));
    changes
        .submitted(change)
        .unwrap_or_else(|error| panic!("submission: {error}"));
    change
}

/// Reads the shown page into the store: `names` listed.
fn read_page(registry: &mut LibraryRegistry, names: &[&str]) {
    let key = LibraryQueryStore::resource_key(&request());
    let admission = registry
        .libraries
        .get_mut(&test_library())
        .unwrap_or_else(|| panic!("registration"))
        .queries
        .admit_read(key);
    let mut page = ResourcePage::empty(test_library(), Generation::default(), &request());
    page.entries = names.iter().map(|name| entry(name)).collect();
    page.total_count = names.len();
    deliver_page(
        registry,
        &test_library(),
        &admission,
        LibraryPageUpdate::Updated(page),
    );
}

/// The window shows the page [`read_page`] reads.
fn show_page(registry: &mut LibraryRegistry) {
    registry
        .libraries
        .get_mut(&test_library())
        .and_then(|registration| registration.subscribers.get_mut(&1))
        .unwrap_or_else(|| panic!("subscriber"))
        .shown_page = Some(LibraryQueryStore::resource_key(&request()));
}

fn completed(outcome: MutationOutcome) -> LibraryMutationUpdate {
    LibraryMutationUpdate::Completed {
        read_model: Arc::new(LibraryStatusReadModel::empty(test_library())),
        outcome,
        delivery: None,
    }
}

fn drain(
    mailbox: &SubscriberMailboxReceiver,
) -> Vec<crate::supervisor::subscriber_mailbox::SubscriberDelivery> {
    std::iter::from_fn(|| mailbox.try_recv()).collect()
}

fn is_busy(registry: &LibraryRegistry, name: &str) -> bool {
    registry.libraries[&test_library()]
        .changes
        .is_busy(&id(name))
}

/// A long Turn off holds only its own Resources: another Resource's change is admitted beside
/// it, and pages and the status read meanwhile publish to every window at once.
#[test]
fn a_turn_off_in_flight_holds_back_neither_reads_nor_other_resources() {
    let (mut registry, mailbox) = subscribed_delivery_registry();
    submit(&mut registry, &["a"], Expected::Off(true));
    let _ = drain(&mailbox);

    assert_eq!(
        registry
            .libraries
            .get_mut(&test_library())
            .map(|registration| registration
                .changes
                .request([id("a")], Expected::Deleted, 0)),
        Some(Err(PendingChangeError::ResourceBusy)),
        "its own Resources wait"
    );
    submit(&mut registry, &["b"], Expected::Deleted);

    read_page(&mut registry, &["a", "b", "c"]);
    deliver_read_model(
        &mut registry,
        &test_library(),
        LibraryStatusUpdate::Updated(Arc::new(LibraryStatusReadModel::empty(test_library()))),
    );

    let key = LibraryQueryStore::resource_key(&request());
    assert_eq!(
        registry.libraries[&test_library()].queries.load_state(&key),
        QueryLoadState::Ready,
        "the page read during the Turn off was published"
    );
    let deliveries = drain(&mailbox);
    assert!(
        deliveries
            .iter()
            .any(|delivery| delivery.queries.contains(&key))
    );
    assert!(deliveries.iter().any(|delivery| delivery.status.is_some()));
}

/// A committed change keeps its result shown until the page the window shows was read again
/// after it, and the window gets the page and the settled change in one delivery: a row never
/// comes back for a frame in between.
#[test]
fn a_change_settles_only_once_the_shown_page_is_read_again() {
    let (mut registry, mailbox) = subscribed_delivery_registry();
    show_page(&mut registry);
    read_page(&mut registry, &["a", "b"]);
    let change = submit(&mut registry, &["a"], Expected::Deleted);
    let _ = drain(&mailbox);

    settle_resource_change(
        &mut registry,
        &test_library(),
        change,
        &completed(MutationOutcome::ResourceDeleted {
            resource_id: id("a"),
            native_artifact_count: 0,
        }),
    );
    assert!(
        is_busy(&registry, "a"),
        "settled before the page was read again"
    );
    let committed = drain(&mailbox);
    let pending = committed
        .iter()
        .find_map(|delivery| delivery.pending_changes.clone())
        .unwrap_or_else(|| panic!("the commit was not told"));
    assert!(pending.is_busy(&id("a")));
    assert!(
        pending.deleted(&id("a"), None),
        "the details still show it going"
    );

    read_page(&mut registry, &["b"]);
    assert!(!is_busy(&registry, "a"));
    let settled = drain(&mailbox);
    assert_eq!(settled.len(), 1);
    assert!(
        settled[0]
            .queries
            .contains(&LibraryQueryStore::resource_key(&request()))
    );
    assert!(
        settled[0]
            .pending_changes
            .as_ref()
            .is_some_and(|pending| !pending.is_busy(&id("a"))),
        "the settled change came apart from the page read after it"
    );
}

/// A write that failed leaves nothing pending: the window shows the Library as published again,
/// and the reads it went stale for are read again.
#[test]
fn a_failed_write_shows_its_resources_as_published() {
    let (mut registry, mailbox) = subscribed_delivery_registry();
    read_page(&mut registry, &["a"]);
    let change = submit(&mut registry, &["a"], Expected::Deleted);
    let _ = drain(&mailbox);

    settle_resource_change(
        &mut registry,
        &test_library(),
        change,
        &LibraryMutationUpdate::Error(LibraryMutationError::rejected("disk full")),
    );

    assert!(!is_busy(&registry, "a"));
    let deliveries = drain(&mailbox);
    let pending = deliveries
        .iter()
        .find_map(|delivery| delivery.pending_changes.clone())
        .unwrap_or_else(|| panic!("the failure was not told"));
    assert!(!pending.is_busy(&id("a")));
    assert!(!pending.deleted(&id("a"), None));
    assert!(
        deliveries.iter().any(|delivery| delivery
            .queries
            .contains(&LibraryQueryStore::resource_key(&request()))),
        "the page is read again"
    );
}

/// A Delete run that skipped its second Resource and stopped at its third keeps the first
/// shown deleted until its reads catch up, and shows the other two as they are at once.
#[test]
fn a_run_that_stopped_keeps_what_went_and_restores_the_rest() {
    let (mut registry, mailbox) = subscribed_delivery_registry();
    show_page(&mut registry);
    read_page(&mut registry, &["a", "b", "c"]);
    let change = submit(&mut registry, &["a", "b", "c"], Expected::Deleted);
    let _ = drain(&mailbox);

    settle_resource_change(
        &mut registry,
        &test_library(),
        change,
        &completed(MutationOutcome::ResourcesDeleted {
            deleted: vec![DeletedResource {
                resource_id: id("a"),
                native_artifact_count: 0,
            }],
            skipped: vec![SkippedDeletion {
                resource_id: id("b"),
                reason: DeletionSkip::Changed,
            }],
            stopped: Some(StoppedDeletion {
                resource_id: id("c"),
                reason: "the disk failed".to_owned(),
            }),
        }),
    );

    let pending = registry.libraries[&test_library()].changes.snapshot();
    assert!(pending.deleted(&id("a"), None));
    assert!(!pending.deleted(&id("b"), None));
    assert!(!pending.deleted(&id("c"), None));
    assert!(!is_busy(&registry, "b") && !is_busy(&registry, "c"));
    read_page(&mut registry, &["b", "c"]);
    assert!(!is_busy(&registry, "a"));
}

/// An answer for a change the Library no longer knows (its window switched Library and back)
/// moves nothing and leaves the Library's changes as they are.
#[test]
fn a_late_answer_for_an_abandoned_change_does_nothing() {
    let (mut registry, mailbox) = subscribed_delivery_registry();
    let change = submit(&mut registry, &["a"], Expected::Deleted);
    let abandoned = registry
        .libraries
        .get_mut(&test_library())
        .map(|registration| registration.changes.abandon_all());
    assert_eq!(abandoned, Some(vec![change]));
    let current = submit(&mut registry, &["a"], Expected::Off(true));
    let _ = drain(&mailbox);

    settle_resource_change(
        &mut registry,
        &test_library(),
        change,
        &completed(MutationOutcome::ResourceDeleted {
            resource_id: id("a"),
            native_artifact_count: 0,
        }),
    );

    let changes = &registry.libraries[&test_library()].changes;
    assert!(
        changes.get(current).is_some(),
        "the late answer ended another change"
    );
    assert_eq!(
        changes.snapshot().expected(&id("a"), None),
        Some(Expected::Off(true))
    );
}
