//! Fan-out of controller and watcher results to Library subscribers, and the query-fence
//! invalidation that accompanies each publication.

use super::registry::{LibraryRegistration, LibraryRegistry, remove_library_subscriber};
use super::subscriber_mailbox::SubscriberMailbox;
use crate::{
    library_queries::{CachedQueryValue, LibraryQueryKey, QueryFamily, QueryReadAdmission},
    library_watch::{WatchInvalidation, WatchMessage},
    query_state::{QueryPhase, ReadCompletion},
};
use engine::{ids::LibraryId, read_models::LibraryStatusReadModel};
use runtime::errors::SupervisorError;
use runtime::outcomes::{
    LibraryMutationUpdate, LibraryPageUpdate, LibraryResourceUpdate, LibrarySourceUpdate,
    LibraryStatusUpdate,
};
use runtime::scheduling::ResourceMutationId;
use std::sync::Arc;

pub(super) fn deliver_messages(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    messages: &[WatchMessage],
    invalidation: Option<&WatchInvalidation>,
) {
    for message in messages {
        if let WatchMessage::Error(error) = message {
            tracing::warn!(%library, error, "filesystem observation continuity lost");
        }
    }
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    let mut closed = Vec::new();
    let paused = state.energy_constrained;
    let invalidated_keys = invalidation
        .and_then(|invalidation| invalidation.library.as_ref())
        .map_or_default(|change| {
            invalidate_resource_ids(registration, change.resource_ids.as_deref())
        });
    for (&subscriber, mailbox) in &registration.subscribers {
        for message in messages {
            if paused
                && matches!(
                    message,
                    WatchMessage::Event(trigger)
                        if trigger.library_refresh() || trigger.source_refresh()
                )
            {
                continue;
            }
            if mailbox.post_watch(message.clone()) == Some(false) {
                closed.push(subscriber);
                break;
            }
        }
    }
    for subscriber in closed {
        remove_library_subscriber(registration, subscriber);
    }
    for key in invalidated_keys {
        deliver_query_update(state, library, &key);
    }
}

pub(super) fn deliver_read_model(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    update: LibraryStatusUpdate,
) {
    if let Some(registration) = state.libraries.get_mut(library) {
        match &update {
            LibraryStatusUpdate::Updated(model) | LibraryStatusUpdate::ActivityUpdated(model) => {
                registration.queries.publish_status(Arc::clone(model));
            }
            LibraryStatusUpdate::Error(error) => {
                registration.queries.fail_status(error.clone().into());
            }
            LibraryStatusUpdate::ActivityUnavailable => {}
        }
    }
    if matches!(update, LibraryStatusUpdate::Updated(_)) {
        super::proposals::library_changed(state, library);
    }
    // One shared update for every subscriber and the status cache, never a read-model copy.
    let update = Arc::new(update);
    deliver_to_subscribers(state, library, |mailbox| {
        Some(mailbox.post_status(Arc::clone(&update)))
    });
}

pub(super) fn deliver_page(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    update: LibraryPageUpdate,
) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    let result = match update {
        LibraryPageUpdate::Updated(page) => Ok(CachedQueryValue::ResourcePage(Arc::new(page))),
        LibraryPageUpdate::Error { error } => Err(error.into()),
    };
    match registration.queries.complete_read(admission, result) {
        ReadCompletion::Published | ReadCompletion::RerunNeeded => {
            deliver_query_update(state, library, admission.key());
        }
        ReadCompletion::Ignored => {}
    }
}

pub(super) fn deliver_resource(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    update: LibraryResourceUpdate,
) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    if let LibraryQueryKey::ResourceDetail(resource_id) = admission.key()
        && registration.changes.is_writing(resource_id)
    {
        registration.queries.retire_read(admission);
        return;
    }
    let result = match update {
        LibraryResourceUpdate::Updated(detail) => {
            Ok(CachedQueryValue::ResourceDetail(Arc::from(detail)))
        }
        LibraryResourceUpdate::Error { error, .. } => Err(error.into()),
    };
    match registration.queries.complete_read(admission, result) {
        ReadCompletion::Published | ReadCompletion::RerunNeeded => {
            deliver_query_update(state, library, admission.key());
        }
        ReadCompletion::Ignored => {}
    }
}

pub(super) fn deliver_query_update(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    key: &LibraryQueryKey,
) {
    // A change to the shown Resource settles only once its detail is read again, so that read
    // does not wait for the Mac to cool down.
    if let LibraryQueryKey::ResourceDetail(resource_id) = key
        && let Some(registration) = state.libraries.get(library)
        && (!state.energy_constrained || registration.changes.is_busy(resource_id))
        && !registration.changes.is_writing(resource_id)
        && registration.shows_resource(resource_id)
        && registration.queries.phase(key) == QueryPhase::Stale
    {
        let _ = registration.scheduler.enqueue_resource(resource_id.clone());
    }
    deliver_to_subscribers(state, library, |mailbox| mailbox.post_query(key.clone()));
    settle_caught_up_changes(state, library);
}

pub(super) fn post_pending_changes(registration: &LibraryRegistration) {
    let pending = registration.changes.snapshot();
    for mailbox in registration.subscribers.values() {
        let _ = mailbox.post_pending_changes(std::sync::Arc::clone(&pending));
    }
}

pub(super) fn settle_caught_up_changes(state: &mut LibraryRegistry, library: &LibraryId) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    if !registration.changes.any_committed() {
        return;
    }
    let (queries, subscribers) = (&registration.queries, &registration.subscribers);
    let settled = registration
        .changes
        .settle(|change| reads_caught_up(queries, subscribers.values(), change));
    if !settled.is_empty() {
        post_pending_changes(registration);
    }
}

/// A read in flight or stale still answers for the Library before the change; one that failed
/// is not waited for, since it is never retried on its own.
fn reads_caught_up<'a>(
    queries: &crate::library_queries::LibraryQueryStore,
    mut subscribers: impl Iterator<Item = &'a super::subscriber_mailbox::SubscriberMailbox>,
    change: &crate::pending_changes::PendingChange,
) -> bool {
    let awaits_read = |key: &LibraryQueryKey| queries.phase(key).awaits_read();
    !awaits_read(&LibraryQueryKey::Sources)
        && subscribers.all(|mailbox| {
            mailbox
                .shown_page
                .as_ref()
                .is_none_or(|key| !awaits_read(key))
                && mailbox.shown_resource.as_ref().is_none_or(|resource_id| {
                    !change.resources().contains(resource_id)
                        || !awaits_read(&LibraryQueryKey::ResourceDetail(resource_id.clone()))
                })
        })
}

pub(super) fn settle_resource_change(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    change: ResourceMutationId,
    update: &LibraryMutationUpdate,
) {
    invalidate_and_deliver(state, library, None, |registration| {
        let resources = registration
            .changes
            .get(change)
            .map_or_default(|change| change.resources().iter().cloned().collect::<Vec<_>>());
        let moved = match update {
            LibraryMutationUpdate::Completed {
                read_model,
                outcome,
                ..
            } => registration
                .changes
                .committed(
                    change,
                    read_model.generation.get(),
                    &done_resources(outcome, &resources),
                )
                .map(drop),
            LibraryMutationUpdate::Error(_) => registration.changes.failed(change).map(drop),
        };
        if let Err(error) = moved {
            tracing::warn!(%error, "a change to Resources could not move with its answer");
        }
        post_pending_changes(registration);
        match update {
            LibraryMutationUpdate::Completed { outcome, .. } => {
                // The watcher is about to report these writes; see `drop_own_write_echo`.
                registration
                    .changes
                    .record_own_writes(&resources, std::time::Instant::now());
                let mut keys = invalidate_mutation_queries(registration, outcome);
                let deleted = deleted_resource_ids(outcome);
                for key in invalidate_resource_details(registration, Some(&resources)) {
                    let is_deleted = matches!(
                        &key,
                        LibraryQueryKey::ResourceDetail(id) if deleted.contains(id)
                    );
                    if !is_deleted && !keys.contains(&key) {
                        keys.push(key);
                    }
                }
                keys
            }
            LibraryMutationUpdate::Error(_) => {
                invalidate_resource_ids(registration, Some(&resources))
            }
        }
    });
}

fn done_resources(
    outcome: &engine::mutations::MutationOutcome,
    resources: &[domain::identifiers::ResourceId],
) -> std::collections::BTreeSet<domain::identifiers::ResourceId> {
    use engine::mutations::MutationOutcome;
    let refused = match outcome {
        MutationOutcome::ResourcesDeleted { deleted, .. } => {
            return deleted
                .iter()
                .map(|deleted| deleted.resource_id.clone())
                .collect();
        }
        MutationOutcome::TurnedOff { refused, .. }
        | MutationOutcome::TurnedOn { refused, .. }
        | MutationOutcome::OffCopiesTrashed { refused, .. }
        | MutationOutcome::ResourcesKept { refused, .. } => refused.as_slice(),
        _ => &[],
    };
    resources
        .iter()
        .filter(|resource| {
            !refused
                .iter()
                .any(|refused| refused.resource_id == **resource)
        })
        .cloned()
        .collect()
}

pub(super) fn invalidate_and_deliver(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    read_model: Option<Arc<LibraryStatusReadModel>>,
    invalidate: impl FnOnce(&mut LibraryRegistration) -> Vec<LibraryQueryKey>,
) {
    let keys = state.libraries.get_mut(library).map_or_default(invalidate);
    if let Some(read_model) = read_model {
        deliver_read_model(state, library, LibraryStatusUpdate::Updated(read_model));
    }
    for key in keys {
        deliver_query_update(state, library, &key);
    }
}

/// The last status left `Outdated` copies out of attention because delivery was about to update
/// them; a copy it could not update needs attention now. Pausing automatic work ends the wait
/// the same way.
pub(super) fn recount_attention_after_delivery(state: &mut LibraryRegistry, library: &LibraryId) {
    let Some(registration) = state.libraries.get(library) else {
        return;
    };
    let waited_on_delivery = registration
        .queries
        .snapshot::<LibraryStatusReadModel>(&LibraryQueryKey::Status)
        .into_data()
        .is_some_and(|status| status.awaiting_delivery_count > 0);
    if !waited_on_delivery || registration.scheduler.awaits_delivery() {
        return;
    }
    if !registration.scheduler.enqueue_refresh() {
        tracing::warn!(%library, "the status could not be read again after delivery");
    }
    show_lists_again(state, library);
}

/// Reads the open lists again. Nothing in the Library changed, so open details stay as they are.
fn show_lists_again(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, [QueryFamily::ResourceCollection])
    });
}

/// What has a Resource's name in a harness changed: the lists say so, and so does its own page.
pub(super) fn show_taken_names_again(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(
            registration,
            [QueryFamily::ResourceCollection, QueryFamily::ResourceDetail],
        )
    });
}

/// Call before releasing the registry borrow, so an accepted mutation cannot race a read
/// publication that still represents the pre-admission epoch.
pub(super) fn invalidate_resource_mutation_queries(
    registration: &mut LibraryRegistration,
) -> Vec<LibraryQueryKey> {
    invalidate_resource_ids(registration, None)
}

pub(super) fn invalidate_resource_ids(
    registration: &mut LibraryRegistration,
    resource_ids: Option<&[domain::identifiers::ResourceId]>,
) -> Vec<LibraryQueryKey> {
    let mut keys = invalidate_query_families(
        registration,
        [QueryFamily::Status, QueryFamily::ResourceCollection],
    );
    keys.extend(invalidate_resource_details(registration, resource_ids));
    keys
}

pub(super) fn invalidate_mutation_queries(
    registration: &mut LibraryRegistration,
    outcome: &engine::mutations::MutationOutcome,
) -> Vec<LibraryQueryKey> {
    use engine::mutation_effects::ChangedResources;
    let effects = outcome.effects();
    let sources_changed = effects.sources_changed
        || registration
            .queries
            .sources_name_a_member(effects.resources.named());
    let deleted = deleted_resource_ids(outcome);
    if !deleted.is_empty() {
        evict_deleted_resource_details(registration, &deleted);
    }
    if matches!(
        outcome,
        engine::mutations::MutationOutcome::PackageImported { .. }
    ) {
        registration.changes.library_imported();
        post_pending_changes(registration);
    }
    let mut keys = match &effects.resources {
        ChangedResources::None => invalidate_query_families(registration, [QueryFamily::Status]),
        ChangedResources::Lists => invalidate_query_families(
            registration,
            [QueryFamily::Status, QueryFamily::ResourceCollection],
        ),
        ChangedResources::These(resource_ids) => {
            let remaining: Vec<_> = resource_ids
                .iter()
                .filter(|id| !deleted.contains(*id))
                .cloned()
                .collect();
            if remaining.is_empty() {
                invalidate_query_families(
                    registration,
                    [QueryFamily::Status, QueryFamily::ResourceCollection],
                )
            } else {
                invalidate_resource_ids(registration, Some(&remaining))
            }
        }
        ChangedResources::All => invalidate_query_families(
            registration,
            [
                QueryFamily::Status,
                QueryFamily::ResourceCollection,
                QueryFamily::ResourceDetail,
            ],
        ),
    };
    if sources_changed {
        for key in invalidate_query_families(registration, QueryFamily::SOURCES) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
    }
    keys
}

fn deleted_resource_ids(
    outcome: &engine::mutations::MutationOutcome,
) -> Vec<domain::identifiers::ResourceId> {
    match outcome {
        engine::mutations::MutationOutcome::ResourceDeleted { resource_id, .. } => {
            vec![resource_id.clone()]
        }
        engine::mutations::MutationOutcome::ResourcesDeleted { deleted, .. } => deleted
            .iter()
            .map(|entry| entry.resource_id.clone())
            .collect(),
        _ => Vec::new(),
    }
}

fn evict_deleted_resource_details(
    registration: &mut LibraryRegistration,
    deleted: &[domain::identifiers::ResourceId],
) {
    for id in deleted {
        registration
            .queries
            .remove(&LibraryQueryKey::ResourceDetail(id.clone()));
    }
    for mailbox in registration.subscribers.values_mut() {
        if mailbox
            .shown_resource
            .as_ref()
            .is_some_and(|shown| deleted.contains(shown))
        {
            mailbox.shown_resource = None;
        }
    }
}

pub(super) fn invalidate_sources(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, QueryFamily::SOURCES)
    });
}

pub(super) fn publish_sources(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    statuses: Vec<engine::upstream::UpstreamSourceStatus>,
) {
    invalidate_and_deliver(state, library, None, |registration| {
        vec![
            registration
                .queries
                .publish_read(CachedQueryValue::Sources(Arc::new(statuses))),
        ]
    });
}

fn invalidate_resource_details(
    registration: &mut LibraryRegistration,
    resource_ids: Option<&[domain::identifiers::ResourceId]>,
) -> Vec<LibraryQueryKey> {
    let keys = registration
        .queries
        .keys_for_family(QueryFamily::ResourceDetail)
        .into_iter()
        .filter(|key| match key {
            LibraryQueryKey::ResourceDetail(id) => resource_ids.is_none_or(|ids| ids.contains(id)),
            _ => false,
        })
        .collect::<Vec<_>>();
    for key in &keys {
        registration.queries.invalidate(key);
    }
    keys
}

fn invalidate_query_families(
    registration: &mut LibraryRegistration,
    families: impl IntoIterator<Item = QueryFamily>,
) -> Vec<LibraryQueryKey> {
    let mut families = families.into_iter().collect::<Vec<_>>();
    if families.contains(&QueryFamily::ResourceCollection)
        && !families.contains(&QueryFamily::LibrarySkills)
    {
        families.push(QueryFamily::LibrarySkills);
    }
    let keys = families
        .iter()
        .flat_map(|family| registration.queries.keys_for_family(*family))
        .collect();
    for family in families {
        registration.queries.invalidate_family(family);
    }
    keys
}

/// The item was deleted by a writer this process never heard from. Only the list is read again,
/// never the item's own query, so a page that keeps a missing item open cannot read it in a loop.
fn stale_list_after<T>(
    key: &LibraryQueryKey,
    result: &Result<T, SupervisorError>,
) -> Option<QueryFamily> {
    let Err(error) = result else {
        return None;
    };
    if !matches!(
        error.failure_class(),
        engine::errors::FailureClass::NotFound
    ) {
        return None;
    }
    match key {
        LibraryQueryKey::PromptDetail(_) => Some(QueryFamily::PromptCollection),
        LibraryQueryKey::ContextCollectionDetail(_) => Some(QueryFamily::ContextCollection),
        _ => None,
    }
}

fn invalidate_stale_list(state: &mut LibraryRegistry, library: &LibraryId, family: QueryFamily) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, [family])
    });
}

fn publish_query(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    result: Result<CachedQueryValue, SupervisorError>,
) {
    let stale_list = stale_list_after(admission.key(), &result);
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    match registration.queries.complete_read(admission, result) {
        ReadCompletion::Published => {
            deliver_query_update(state, library, admission.key());
            if let Some(family) = stale_list {
                invalidate_stale_list(state, library, family);
            }
        }
        ReadCompletion::RerunNeeded => {
            deliver_query_update(state, library, admission.key());
        }
        ReadCompletion::Ignored => {}
    }
}

pub(super) fn publish_prompt_command(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    result: Result<engine::prompts::PromptCommandResult, SupervisorError>,
) {
    let result = result.map(|result| match result {
        engine::prompts::PromptCommandResult::Page(page) => {
            CachedQueryValue::PromptPage(Arc::new(page))
        }
        engine::prompts::PromptCommandResult::Prompt(prompt) => {
            CachedQueryValue::Prompt(Arc::new(prompt))
        }
    });
    publish_query(state, library, admission, result);
}

pub(super) fn publish_context_command(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    result: Result<engine::contexts::ContextCommandResult, SupervisorError>,
) {
    let result = result.and_then(|result| match result {
        engine::contexts::ContextCommandResult::Collections(page) => {
            Ok(CachedQueryValue::ContextCollections(Arc::new(page)))
        }
        engine::contexts::ContextCommandResult::Collection(collection) => {
            Ok(CachedQueryValue::ContextCollection(Arc::new(collection)))
        }
        engine::contexts::ContextCommandResult::Document(document) => {
            Ok(CachedQueryValue::ContextDocument(Arc::new(document)))
        }
        engine::contexts::ContextCommandResult::Rendered(rendered) => {
            Ok(CachedQueryValue::ContextRendered(Arc::new(rendered)))
        }
        engine::contexts::ContextCommandResult::Documents(_)
        | engine::contexts::ContextCommandResult::Proposals(_) => {
            Err(SupervisorError::MismatchedQuery)
        }
    });
    publish_query(state, library, admission, result);
}

pub(super) fn invalidate_prompt_queries(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(
            registration,
            [QueryFamily::PromptCollection, QueryFamily::PromptDetail],
        )
    });
}

pub(super) fn invalidate_context_queries(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(
            registration,
            [
                QueryFamily::ContextCollection,
                QueryFamily::ContextCollectionDetail,
                QueryFamily::ContextDocument,
                QueryFamily::ContextRendered,
            ],
        )
    });
}

pub(super) fn deliver_source(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    update: &LibrarySourceUpdate,
) {
    invalidate_and_deliver(state, library, None, |registration| {
        let previous = match &registration.last_source_update {
            Some(LibrarySourceUpdate::Updated(result)) => Some(result.as_ref()),
            _ => None,
        };
        let mut ids = Vec::new();
        let changed = if let LibrarySourceUpdate::Updated(result) = update {
            for missing in &result.missing_sources {
                if previous.is_none_or(|previous| !previous.missing_sources.contains(missing))
                    && let Ok(id) =
                        domain::identifiers::ResourceId::try_new(missing.resource_id.clone())
                {
                    ids.push(id);
                }
            }
            if let Some(previous) = previous {
                for missing in &previous.missing_sources {
                    if !result.missing_sources.contains(missing)
                        && let Ok(id) =
                            domain::identifiers::ResourceId::try_new(missing.resource_id.clone())
                    {
                        ids.push(id);
                    }
                }
            }
            previous.is_none_or(|previous| {
                previous.candidates != result.candidates
                    || previous.missing_sources != result.missing_sources
                    || previous.report.items != result.report.items
                    || previous.report.diagnostics != result.report.diagnostics
                    || previous.report.excluded_surfaces != result.report.excluded_surfaces
                    || previous.watch_roots != result.watch_roots
            })
        } else {
            false
        };
        registration.last_source_update = Some(update.clone());
        if changed {
            let mut keys =
                invalidate_query_families(registration, [QueryFamily::ResourceCollection]);
            // Missing-source metadata can change without changing canonical text.
            keys.extend(invalidate_resource_details(registration, Some(&ids)));
            keys
        } else {
            Vec::new()
        }
    });
    deliver_to_subscribers(state, library, |mailbox| {
        mailbox.post_source(update.clone())
    });
}

pub(super) fn deliver_usage_history_reading(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    mut harnesses: Vec<domain::harness::HarnessId>,
) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    if registration.usage_history_read {
        return;
    }
    harnesses.sort();
    harnesses.dedup();
    registration.usage_history_reading.clone_from(&harnesses);
    deliver_to_subscribers(state, library, |mailbox| {
        mailbox.post_usage_history_reading(harnesses.clone())
    });
}

pub(super) fn deliver_usage_history_read(state: &mut LibraryRegistry, library: &LibraryId) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    if std::mem::replace(&mut registration.usage_history_read, true) {
        return;
    }
    deliver_to_subscribers(state, library, SubscriberMailbox::post_usage_history_read);
}

fn deliver_to_subscribers(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    mut send: impl FnMut(&SubscriberMailbox) -> Option<bool>,
) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    let closed = registration
        .subscribers
        .iter()
        .filter_map(|(&subscriber, mailbox)| {
            send(mailbox)
                .is_some_and(|sent| !sent)
                .then_some(subscriber)
        })
        .collect::<Vec<_>>();
    for subscriber in closed {
        remove_library_subscriber(registration, subscriber);
    }
}

pub(super) fn admit_initial_observation(state: &LibraryRegistry, library: &LibraryId) -> bool {
    let Some(registration) = state.libraries.get(library) else {
        return false;
    };
    registration
        .scheduler
        .set_automatic_paused(state.energy_constrained);
    registration
        .scheduler
        .admit_initial_observation(registration.source_checks_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watcher_failures_are_captured_without_registered_windows() -> std::io::Result<()> {
        // Keep a second dispatcher registered while capturing. With a single live dispatcher,
        // tracing-core computes a new callsite's interest from the registering thread's default, so
        // a callsite first hit by a concurrent test without a subscriber stays disabled here.
        let _second_dispatcher =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let capture = tempfile::NamedTempFile::new()?;
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(capture.reopen()?))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            deliver_messages(
                &mut LibraryRegistry::default(),
                &LibraryId::from_u128(1),
                &[WatchMessage::Error("test watcher failed".to_owned())],
                Some(&WatchInvalidation::continuity_lost()),
            );
        });
        assert_eq!(
            std::fs::read_to_string(capture.path())?.lines().count(),
            1,
            "one warning is recorded even though no window is registered to receive it"
        );
        Ok(())
    }
}
