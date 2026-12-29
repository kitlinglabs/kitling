//! Pending changes in the supervisor.

use super::registry::LibraryRegistry;
use super::subscriber_delivery::{
    deliver_page, deliver_read_model, deliver_resource, invalidate_and_deliver,
    invalidate_mutation_queries, settle_resource_change,
};
use super::subscriber_mailbox::SubscriberMailboxReceiver;
use super::tests::{
    next_detail_read, publish_detail, registration, show_detail, subscribed_delivery_registry,
    test_library,
};
use crate::library_queries::{LibraryQueryKey, LibraryQueryStore};
use crate::pending_changes::{Expected, PendingChangeError};
use crate::resource_test_support::{test_list_entry, test_resource_detail, test_resource_page};
use domain::identifiers::ResourceId;
use engine::{
    mutations::{
        DeletedResource, DeletionSkip, MutationOutcome, SkippedDeletion, StoppedDeletion,
        TurnedOffResource,
    },
    queries::ResourcePageRequest,
    read_models::{LibraryStatusReadModel, ResourcePage},
};
use runtime::outcomes::{
    LibraryMutationError, LibraryMutationUpdate, LibraryPageUpdate, LibraryResourceUpdate,
    LibraryStatusUpdate,
};
use runtime::scheduling::ResourceMutationId;
use std::sync::Arc;

fn id(name: &str) -> ResourceId {
    crate::test_id(name)
}

fn request() -> ResourcePageRequest {
    ResourcePageRequest::new(0, 25, "", None)
}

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

fn read_page(registry: &mut LibraryRegistry, names: &[&str]) {
    let key = LibraryQueryStore::resource_key(&request());
    let admission = registry
        .libraries
        .get_mut(&test_library())
        .unwrap_or_else(|| panic!("registration"))
        .queries
        .admit_read(key);
    let page = ResourcePage {
        total_count: names.len(),
        ..test_resource_page(
            &request(),
            names.iter().map(|name| test_list_entry(name)).collect(),
        )
    };
    deliver_page(
        registry,
        &test_library(),
        &admission,
        LibraryPageUpdate::Updated(page),
    );
}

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
    assert!(
        registry.libraries[&test_library()]
            .queries
            .snapshot::<ResourcePage>(&key)
            .is_ready(),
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

/// The window gets the page and the settled change in one delivery, so a row never comes back
/// for a frame in between.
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

#[test]
fn a_change_to_the_shown_resource_settles_while_automatic_work_is_paused() {
    let library = test_library();
    let (mut registry, _mailbox) = subscribed_delivery_registry();
    registry.energy_constrained = true;
    let shown = registration(&mut registry, &library);
    publish_detail(shown, "a");
    show_detail(shown, Some("a"));
    let change = submit(&mut registry, &["a"], Expected::Off(true));

    settle_resource_change(
        &mut registry,
        &library,
        change,
        &completed(MutationOutcome::TurnedOff {
            turned_off: vec![TurnedOffResource {
                resource_id: id("a"),
                removed: 1,
                left: Vec::new(),
                plugin_loads: Vec::new(),
            }],
            refused: Vec::new(),
        }),
    );
    assert!(is_busy(&registry, "a"));
    assert_eq!(next_detail_read(&registry, &library).as_deref(), Some("a"));

    let admission = registration(&mut registry, &library)
        .queries
        .admit_read(LibraryQueryKey::ResourceDetail(id("a")));
    deliver_resource(
        &mut registry,
        &library,
        &admission,
        LibraryResourceUpdate::Updated(Box::new(test_resource_detail("a", "revision", "Read me"))),
    );
    assert!(!is_busy(&registry, "a"));
}

/// Importing a Library file needs an empty Library and keeps the file's Resource ids, so what a
/// person deleted to make room comes back under the same ids.
#[test]
fn a_resource_imported_after_its_deletion_is_shown() {
    for delete_settles_first in [true, false] {
        let (mut registry, mailbox) = subscribed_delivery_registry();
        show_page(&mut registry);
        read_page(&mut registry, &["a"]);
        let deletion = submit(&mut registry, &["a"], Expected::Deleted);
        settle_resource_change(
            &mut registry,
            &test_library(),
            deletion,
            &completed(MutationOutcome::ResourcesDeleted {
                deleted: vec![DeletedResource {
                    resource_id: id("a"),
                    native_artifact_count: 0,
                }],
                skipped: Vec::new(),
                stopped: None,
            }),
        );
        if delete_settles_first {
            read_page(&mut registry, &[]);
        }
        let _ = drain(&mailbox);

        invalidate_and_deliver(&mut registry, &test_library(), None, |registration| {
            invalidate_mutation_queries(
                registration,
                &MutationOutcome::PackageImported {
                    resources: 1,
                    sources: 0,
                },
            )
        });
        read_page(&mut registry, &["a"]);

        let shown = registry.libraries[&test_library()].changes.snapshot();
        assert!(
            !shown.deleted(&id("a"), None),
            "delete settled first: {delete_settles_first}"
        );
        let posted = drain(&mailbox)
            .into_iter()
            .rev()
            .find_map(|delivery| delivery.pending_changes)
            .unwrap_or_else(|| panic!("the window was not told"));
        assert!(!posted.deleted(&id("a"), None));
    }
}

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

#[test]
fn a_change_still_waits_when_an_in_flight_first_sources_read_is_invalidated() {
    use crate::library_queries::{CachedQueryValue, LibraryQueryKey};
    use crate::query_state::ReadCompletion;
    use crate::supervisor::subscriber_delivery::deliver_query_update;

    let (mut registry, _mailbox) = subscribed_delivery_registry();
    let sources_first = registry
        .libraries
        .get_mut(&test_library())
        .unwrap_or_else(|| panic!("registration"))
        .queries
        .admit_read(LibraryQueryKey::Sources);
    let change = submit(&mut registry, &["a"], Expected::Deleted);
    settle_resource_change(
        &mut registry,
        &test_library(),
        change,
        &completed(MutationOutcome::UpstreamUpdatesStopped {
            resource_id: id("a"),
        }),
    );
    assert!(
        registry.libraries[&test_library()]
            .changes
            .get(change)
            .is_some(),
        "change must wait while invalidated in-flight sources read has not rerun"
    );

    assert_eq!(
        registry
            .libraries
            .get_mut(&test_library())
            .unwrap_or_else(|| panic!("registration"))
            .queries
            .complete_read(
                &sources_first,
                Ok(CachedQueryValue::Sources(Arc::new(Vec::new()))),
            ),
        ReadCompletion::RerunNeeded
    );
    deliver_query_update(&mut registry, &test_library(), &LibraryQueryKey::Sources);
    assert!(
        registry.libraries[&test_library()]
            .changes
            .get(change)
            .is_some(),
        "change must keep waiting until the replacement sources read publishes"
    );

    let sources_rerun = registry
        .libraries
        .get_mut(&test_library())
        .unwrap_or_else(|| panic!("registration"))
        .queries
        .admit_read(LibraryQueryKey::Sources);
    assert_eq!(
        registry
            .libraries
            .get_mut(&test_library())
            .unwrap_or_else(|| panic!("registration"))
            .queries
            .complete_read(
                &sources_rerun,
                Ok(CachedQueryValue::Sources(Arc::new(Vec::new()))),
            ),
        ReadCompletion::Published
    );
    deliver_query_update(&mut registry, &test_library(), &LibraryQueryKey::Sources);
    assert!(
        registry.libraries[&test_library()]
            .changes
            .get(change)
            .is_none(),
        "change settles once the fresh sources read publishes"
    );
}
