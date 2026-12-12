//! Tests for `paged_query_collection.rs`.

use super::*;
use desktop_app::library_queries::LibraryQueryStore;
use desktop_app::supervisor::ApplicationSupervisor;
use desktop_app::supervisor::LibrarySubscription;
use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
use domain::prompt_context::ContextCollectionSummary;
use gpui::TestAppContext;
use proptest::prelude::*;
use tempfile::{TempDir, tempdir};

fn context(id: &str) -> ContextCollectionSummary {
    ContextCollectionSummary {
        id: desktop_app::test_id(id),
        title: id.to_owned(),
        description: String::new(),
        document_count: 0,
        slug: String::new(),
        project_id: None,
        file_count: 0,
        token_count: 0,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn contexts_page(total_count: usize, ids: &[&str]) -> ContextCollectionPage {
    ContextCollectionPage {
        offset: 0,
        limit: ids.len(),
        query: String::new(),
        total_count,
        entries: ids.iter().map(|id| context(id)).collect(),
    }
}

#[test]
fn a_read_without_a_request_handle_reports_the_library_unavailable() {
    let mut prompts = PagedQueryCollection::<PromptPage>::new(2, None);
    let update = prompts.refresh("design".into());
    assert!(update.needs_render());
    assert_eq!(update.acceptance(), None);
    assert!(!prompts.is_loading());
    assert_eq!(
        prompts.error().map(SharedString::as_ref),
        Some(PROMPT_UNAVAILABLE)
    );

    let mut contexts = PagedQueryCollection::<ContextCollectionPage>::new(2, None);
    contexts.refresh(String::new());
    assert_eq!(
        contexts.error().map(SharedString::as_ref),
        Some(CONTEXT_UNAVAILABLE)
    );
}

#[test]
fn load_more_requests_only_while_the_collection_has_more() {
    let mut contexts = PagedQueryCollection::<ContextCollectionPage>::new(2, None);
    contexts
        .pages_mut()
        .accept(contexts_page(2, &["alpha", "beta"]));
    assert_eq!(contexts.load_more(), PageUpdate::default());
    assert_eq!(contexts.error(), None);

    contexts
        .pages_mut()
        .accept(contexts_page(3, &["alpha", "beta"]));
    assert!(contexts.has_more());
    assert!(contexts.load_more().needs_render());
    assert_eq!(
        contexts.error().map(SharedString::as_ref),
        Some(CONTEXT_UNAVAILABLE),
        "the next page was requested"
    );
}

#[test]
fn clear_drops_pages_and_load_state() {
    let mut contexts = PagedQueryCollection::<ContextCollectionPage>::new(2, None);
    contexts
        .pages_mut()
        .accept(contexts_page(3, &["alpha", "beta"]));
    contexts.load_more();
    assert!(contexts.error().is_some());

    contexts.clear();
    assert!(contexts.entries().is_empty());
    assert_eq!(contexts.total_count(), 0);
    assert_eq!(contexts.error(), None);
    assert!(!contexts.is_loading());
}

#[test]
fn an_update_for_a_query_the_collection_does_not_observe_changes_nothing() {
    let mut prompts = PagedQueryCollection::<PromptPage>::new(2, None);
    let key = LibraryQueryKey::PromptCollection {
        query: String::new(),
    };
    assert_eq!(prompts.receive_update(&key), PageUpdate::default());
    assert_eq!(prompts.error(), None);
}

/// Weakest first.
const ACCEPTANCES: [Option<PageAcceptance>; 5] = [
    None,
    Some(PageAcceptance::Rejected),
    Some(PageAcceptance::Revalidating),
    Some(PageAcceptance::Updated),
    Some(PageAcceptance::Replaced),
];

fn page_updates() -> impl Strategy<Value = PageUpdate> {
    (
        0..ACCEPTANCES.len(),
        any::<bool>(),
        prop::option::of((0_u64..4).prop_map(Duration::from_secs)),
    )
        .prop_map(|(strength, notify, retry_after)| PageUpdate {
            acceptance: ACCEPTANCES[strength],
            notify,
            retry_after,
        })
}

proptest! {
    /// Updates folded over one call read as one update: the strongest acceptance, a render if
    /// any asked for one, and the latest retry.
    #[test]
    fn folded_updates_keep_the_strongest(
        first in page_updates(),
        second in page_updates(),
        third in page_updates(),
    ) {
        let nothing = PageUpdate::default();
        prop_assert_eq!(nothing.then(first), first);
        prop_assert_eq!(first.then(nothing), first);
        prop_assert_eq!(first.then(second).then(third), first.then(second.then(third)));

        let strength = |update: PageUpdate| {
            ACCEPTANCES
                .iter()
                .position(|acceptance| *acceptance == update.acceptance)
        };
        let folded = first.then(second);
        prop_assert_eq!(strength(folded), strength(first).max(strength(second)));
        prop_assert_eq!(folded.changed(), first.changed() || second.changed());
        prop_assert_eq!(folded.needs_render(), first.needs_render() || second.needs_render());
        prop_assert_eq!(folded.retry_after, second.retry_after.or(first.retry_after));
    }
}

fn settle(cx: &TestAppContext) {
    for _ in 0..5 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
    }
}

fn open_library(cx: &TestAppContext) -> (TempDir, LibrarySubscription) {
    let root = tempdir().unwrap_or_else(|error| panic!("temporary library: {error}"));
    desktop_app::library_test_support::write_current_schema_library(root.path());
    let subscription = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>()
            .handle()
            .register_library_blocking(app, root.path())
            .unwrap_or_else(|error| panic!("library registration: {error}"))
    });
    settle(cx);
    (root, subscription)
}

fn prompts_over(subscription: &LibrarySubscription) -> PagedQueryCollection<PromptPage> {
    PagedQueryCollection::new(2, Some(subscription.request_handle()))
}

fn first_prompt_page() -> LibraryQueryKey {
    LibraryQueryStore::prompt_key(&ContentPageRequest::new(0, 2, String::new()))
}

fn fault_prompt_pages(answer: FaultAnswer, cx: &TestAppContext) {
    crate::test_harness::fault(&[ReadFault::content(ContentRead::PromptPage, answer)], cx);
}

#[gpui::test]
fn a_busy_read_waits_out_every_pause_before_it_is_an_error(cx: &TestAppContext) {
    let (_root, subscription) = open_library(cx);
    let mut prompts = prompts_over(&subscription);
    fault_prompt_pages(FaultAnswer::Busy, cx);
    prompts.refresh(String::new());
    for pause in crate::busy_backoff::BUSY_BACKOFF {
        settle(cx);
        let update = prompts.receive_update(&first_prompt_page());
        assert_eq!(update.retry_after, Some(pause));
        assert!(prompts.is_loading(), "before {pause:?}");
        assert_eq!(prompts.error(), None, "before {pause:?}");
        prompts.ask_again();
    }
    settle(cx);
    let update = prompts.receive_update(&first_prompt_page());
    assert_eq!(update, PageUpdate::render(), "nothing is left to wait for");
    assert!(!prompts.is_loading());
    assert!(prompts.error().is_some());

    // Asking again by hand starts over, and a page that loads clears it all.
    crate::test_harness::fault(&[], cx);
    prompts.retry();
    assert!(prompts.is_loading());
    assert_eq!(prompts.error(), None);
    settle(cx);
    let update = prompts.receive_update(&first_prompt_page());
    assert_eq!(update.acceptance(), Some(PageAcceptance::Replaced));
    assert!(!prompts.is_loading());

    prompts.set_request_handle(None);
    drop(subscription);
}

#[gpui::test]
fn a_failed_read_is_an_error_at_once(cx: &TestAppContext) {
    let (_root, subscription) = open_library(cx);
    let mut prompts = prompts_over(&subscription);
    fault_prompt_pages(FaultAnswer::Fail, cx);
    prompts.refresh(String::new());
    settle(cx);
    assert_eq!(
        prompts.receive_update(&first_prompt_page()),
        PageUpdate::render()
    );
    assert!(!prompts.is_loading());
    assert!(prompts.error().is_some());

    prompts.set_request_handle(None);
    drop(subscription);
}

#[gpui::test]
fn a_refresh_reads_once_and_reuses_the_published_page(cx: &TestAppContext) {
    let (_root, subscription) = open_library(cx);

    let mut prompts = prompts_over(&subscription);
    let update = prompts.refresh(String::new());
    assert!(prompts.is_loading());
    assert_eq!(prompts.error(), None);
    assert_eq!(update.acceptance(), None);
    settle(cx);

    let key = first_prompt_page();
    let update = prompts.receive_update(&key);
    assert_eq!(update.acceptance(), Some(PageAcceptance::Replaced));
    assert!(update.needs_render());
    assert!(!prompts.is_loading());
    assert_eq!(prompts.error(), None);

    let update = prompts.refresh(String::new());
    assert_eq!(
        update.acceptance(),
        Some(PageAcceptance::Replaced),
        "a published page is accepted without a read"
    );
    assert!(!prompts.is_loading());

    prompts.set_request_handle(None);
    drop(subscription);
}

/// A Prompt change that lands while a page read runs retires that read, so its answer is never
/// published. The collection waits for that read rather than starting a second one beside it,
/// then asks again once its dropped answer returns.
#[gpui::test]
fn a_read_retired_by_a_change_while_it_runs_is_asked_again(cx: &TestAppContext) {
    let (_root, subscription) = open_library(cx);
    let library = subscription.library_id().clone();
    let invalidate = |cx: &TestAppContext| {
        cx.update(|app| {
            app.global::<ApplicationSupervisor>()
                .handle()
                .invalidate_prompt_queries_for_test(&library);
        });
    };
    let key = first_prompt_page();
    let mut prompts = prompts_over(&subscription);
    prompts.refresh(String::new());
    settle(cx);
    prompts.receive_update(&key);
    assert!(!prompts.is_loading());

    for steps in 0.. {
        // The retained page goes stale, so the collection reads it again.
        invalidate(cx);
        prompts.receive_update(&key);
        assert!(prompts.is_loading(), "a stale page is read again");
        // Past the last task of the read there is no new point to interrupt it at.
        let read_finished = !(0..steps).all(|_| cx.executor().tick());
        // A change lands while that read may be running.
        invalidate(cx);
        prompts.receive_update(&key);
        settle(cx);
        // A retired read returns no page: the collection asks again, and that read settles.
        prompts.receive_update(&key);
        settle(cx);
        prompts.receive_update(&key);
        assert!(
            !prompts.is_loading(),
            "the collection still waits after a change at step {steps}"
        );
        if read_finished {
            assert!(steps > 2, "the read has points to interrupt: {steps}");
            break;
        }
    }

    prompts.set_request_handle(None);
    drop(subscription);
}
