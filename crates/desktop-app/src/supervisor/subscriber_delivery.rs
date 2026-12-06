//! Fan-out of controller and watcher results to Library subscribers, and the query-fence
//! invalidation that accompanies each publication.

use super::registry::{LibraryRegistration, LibraryRegistry, remove_library_subscriber};
use super::subscriber_mailbox::SubscriberMailbox;
use crate::{
    library_queries::{CachedQueryValue, LibraryQueryKey, QueryFamily, QueryReadAdmission},
    library_watch::{WatchInvalidation, WatchMessage},
};
use engine::{ids::LibraryId, read_models::LibraryStatusReadModel};
use runtime::errors::SupervisorError;
use runtime::outcomes::{
    LibraryMutationUpdate, LibraryPageUpdate, LibraryResourceUpdate, LibrarySourceUpdate,
    LibraryStatusUpdate,
};
use runtime::scheduling::ResourceMutationId;
use std::sync::Arc;

/// Fans a watcher batch out to subscribers and invalidates the queries its coalesced
/// `invalidation` covers.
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
    if registration.queries.complete_read(admission, result) {
        deliver_query_update(state, library, admission.key());
    }
}

/// Settles a Resource detail read; subscribers learn of it through its query key.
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
    if registration.queries.complete_read(admission, result) {
        deliver_query_update(state, library, admission.key());
    }
}

pub(super) fn deliver_query_update(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    key: &LibraryQueryKey,
) {
    if let LibraryQueryKey::ResourceDetail(resource_id) = key
        && !state.energy_constrained
        && let Some(registration) = state.libraries.get(library)
        && !registration.changes.is_writing(resource_id)
        && registration.shows_resource(resource_id)
        && registration.queries.needs_revalidation(key)
    {
        let _ = registration.scheduler.enqueue_resource(resource_id.clone());
    }
    deliver_to_subscribers(state, library, |mailbox| mailbox.post_query(key.clone()));
    settle_caught_up_changes(state, library);
}

/// Tells every window the changes to Resources in flight, after they moved.
pub(super) fn post_pending_changes(registration: &LibraryRegistration) {
    let pending = registration.changes.snapshot();
    for mailbox in registration.subscribers.values() {
        let _ = mailbox.post_pending_changes(std::sync::Arc::clone(&pending));
    }
}

/// Settles every committed change whose reads have caught up with it, and tells every window
/// when one did. A change that settled leaves its rows to the page read after it, which the
/// window takes in with the same delivery.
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

/// Whether every read a committed change waits for shows it: the Resource page each window
/// shows and the details a window shows of one of its Resources, read again since the commit
/// made them stale; and the sources, once read again. A read in flight or stale still answers
/// for the Library before the change; one that failed is not waited for (it is never retried
/// on its own).
fn reads_caught_up<'a>(
    queries: &crate::library_queries::LibraryQueryStore,
    mut subscribers: impl Iterator<Item = &'a super::subscriber_mailbox::SubscriberMailbox>,
    change: &crate::pending_changes::PendingChange,
) -> bool {
    use crate::query_state::QueryLoadState;
    let waiting = |key: &LibraryQueryKey| {
        matches!(
            queries.load_state(key),
            QueryLoadState::Stale | QueryLoadState::Loading | QueryLoadState::Refreshing
        )
    };
    !waiting(&LibraryQueryKey::Sources)
        && subscribers.all(|mailbox| {
            mailbox.shown_page.as_ref().is_none_or(|key| !waiting(key))
                && mailbox.shown_resource.as_ref().is_none_or(|resource_id| {
                    !change.resources().contains(resource_id)
                        || !waiting(&LibraryQueryKey::ResourceDetail(resource_id.clone()))
                })
        })
}

/// Moves `change` on with its write's answer (committed, in part or whole, or failed), tells
/// every window, then advances the query fences the answer makes stale: every Resource of the
/// change is read again, done or not (a run that stopped names only the one it stopped at).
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
                for key in invalidate_resource_details(registration, Some(&resources)) {
                    if !keys.contains(&key) {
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

/// The Resources of a change its committed `outcome` did: a Delete run did the ones it deleted
/// (those it skipped, and those after a stop, are restored); Turn off, Turn on and Keep leave
/// only the ones they refused. Every other outcome did all of them.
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

/// Advances the query fences `invalidate` selects, publishes the committed read model when one
/// is given, then wakes subscribers for every invalidated key. The read model is shared by the
/// status cache and every subscriber.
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

/// Reads the status again once automatic delivery has nothing queued or running, when the last
/// one published left `Outdated` copies out of attention because that delivery was about to
/// update them. A copy it could not update (the install failed, its harness is held, the copy was
/// left alone) needs attention now: the fresh status tells the menu bar, and the Resource lists
/// are read again. While automatic work is paused
/// nothing is awaited either, so pausing it ends the wait the same way.
pub(super) fn recount_attention_after_delivery(state: &mut LibraryRegistry, library: &LibraryId) {
    let Some(registration) = state.libraries.get(library) else {
        return;
    };
    let waited_on_delivery = registration
        .queries
        .snapshot::<LibraryStatusReadModel>(&LibraryQueryKey::Status)
        .data
        .is_some_and(|status| status.awaiting_delivery_count > 0);
    if !waited_on_delivery || registration.scheduler.awaits_delivery() {
        return;
    }
    if !registration.scheduler.enqueue_reconcile(true, false) {
        tracing::warn!(%library, "the status could not be read again after delivery");
    }
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, [QueryFamily::ResourceCollection])
    });
}

/// Advances every Resource-dependent query fence as one application-thread transition. The
/// journal admission caller invokes this before releasing the registry borrow, so an accepted
/// mutation cannot race a read publication that still represents the pre-admission epoch.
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

/// Advances the query fences a committed `outcome` makes stale, as its effects say: the status,
/// the Resources it changed, and the sources when it changed them or one of those Resources is a
/// member of a source the store holds (a rename, a new version, a delete).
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
    let mut keys = match &effects.resources {
        ChangedResources::None => invalidate_query_families(registration, [QueryFamily::Status]),
        ChangedResources::Lists => invalidate_query_families(
            registration,
            [QueryFamily::Status, QueryFamily::ResourceCollection],
        ),
        ChangedResources::These(resource_ids) => {
            invalidate_resource_ids(registration, Some(resource_ids))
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

/// Reads the Library's sources again in every window that holds them, after a change no commit
/// reports: a check, a pause, a plugin observation.
pub(super) fn invalidate_sources(state: &mut LibraryRegistry, library: &LibraryId) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, QueryFamily::SOURCES)
    });
}

/// Publishes `statuses`, the sources as a check left them, to every window: the read the check
/// made stale would bring nothing newer.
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

/// Invalidates every key of `families`. The Library's Skills go with the Resource lists: a list
/// read again is a Skill added, adopted, renamed or deleted.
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

/// The list family a not-found answer for `key` shows to be stale. The item was deleted by a
/// writer this process never heard from (an agent, another app), so the list cached beside it
/// still names it. Only the list is read again, never the item's own query, so a page that
/// keeps a missing item open cannot read it in a loop.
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

/// Reads `family`, a list [`stale_list_after`] found stale, again in every window.
fn invalidate_stale_list(state: &mut LibraryRegistry, library: &LibraryId, family: QueryFamily) {
    invalidate_and_deliver(state, library, None, |registration| {
        invalidate_query_families(registration, [family])
    });
}

pub(super) fn publish_prompt_command(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    result: Result<engine::prompts::PromptCommandResult, SupervisorError>,
) {
    let stale_list = stale_list_after(admission.key(), &result);
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    let result = result.map(|result| match result {
        engine::prompts::PromptCommandResult::Page(page) => {
            CachedQueryValue::PromptPage(Arc::new(page))
        }
        engine::prompts::PromptCommandResult::Prompt(prompt) => {
            CachedQueryValue::Prompt(Arc::new(prompt))
        }
    });
    if registration.queries.complete_read(admission, result) {
        deliver_query_update(state, library, admission.key());
    }
    if let Some(family) = stale_list {
        invalidate_stale_list(state, library, family);
    }
}

pub(super) fn publish_context_command(
    state: &mut LibraryRegistry,
    library: &LibraryId,
    admission: &QueryReadAdmission,
    result: Result<engine::contexts::ContextCommandResult, SupervisorError>,
) {
    let stale_list = stale_list_after(admission.key(), &result);
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    let result = result.and_then(|result| match result {
        engine::contexts::ContextCommandResult::Collections(page) => {
            Ok(CachedQueryValue::ContextCollections(Arc::new(page)))
        }
        engine::contexts::ContextCommandResult::Documents(page) => {
            Ok(CachedQueryValue::ContextDocuments(Arc::new(page)))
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
        // Proposals are read for the proposal inbox directly, never as a query.
        engine::contexts::ContextCommandResult::Proposals(_)
        | engine::contexts::ContextCommandResult::Proposal(_) => {
            Err(SupervisorError::MismatchedQuery)
        }
    });
    if registration.queries.complete_read(admission, result) {
        deliver_query_update(state, library, admission.key());
    }
    if let Some(family) = stale_list {
        invalidate_stale_list(state, library, family);
    }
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
                QueryFamily::ContextDocumentCollection,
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

/// A pass that left history to read: tells every window which harnesses are still to go (sorted,
/// each once), and keeps the list for windows that subscribe later. Nothing once history is read.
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

/// The first activity pass with nothing left to read: tells every window once, and remembers it
/// for windows that subscribe later. Later passes say nothing new.
pub(super) fn deliver_usage_history_read(state: &mut LibraryRegistry, library: &LibraryId) {
    let Some(registration) = state.libraries.get_mut(library) else {
        return;
    };
    if std::mem::replace(&mut registration.usage_history_read, true) {
        return;
    }
    deliver_to_subscribers(state, library, SubscriberMailbox::post_usage_history_read);
}

/// Posts to every subscriber of `library`; `send` returns `None` for a subscriber outside the
/// kind's interest and `Some(false)` for one whose receiver is gone, which is then removed.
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
        // One warning is recorded even though no window is registered to receive it.
        assert_eq!(std::fs::read_to_string(capture.path())?.lines().count(), 1);
        Ok(())
    }
}
