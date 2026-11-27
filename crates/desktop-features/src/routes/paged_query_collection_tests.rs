//! Tests for `paged_query_collection.rs`.

use super::*;
use desktop_app::library_queries::LibraryQueryStore;
use desktop_app::supervisor::ApplicationSupervisor;
use domain::prompt_context::ContextCollectionSummary;
use gpui::TestAppContext;
use tempfile::tempdir;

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

    let mut documents = PagedQueryCollection::<ContextDocumentPage>::new(2, None);
    documents.refresh(String::new());
    assert_eq!(
        documents.error().map(SharedString::as_ref),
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
fn clear_drops_pages_scope_and_load_state() {
    let mut documents = PagedQueryCollection::<ContextDocumentPage>::new(2, None);
    documents.set_scope("research".into());
    documents.pages_mut().accept(ContextDocumentPage {
        collection_id: "research".into(),
        offset: 0,
        limit: 2,
        query: String::new(),
        total_count: 3,
        entries: Vec::new(),
    });
    documents.load_more();
    assert!(documents.error().is_some());

    documents.clear();
    assert!(documents.entries().is_empty());
    assert_eq!(documents.total_count(), 0);
    assert_eq!(documents.error(), None);
    assert!(!documents.is_loading());
    assert_eq!(documents.scope, String::new());
}

#[test]
fn changing_scope_drops_entries_read_under_the_previous_one() {
    let mut contexts = PagedQueryCollection::<ContextCollectionPage>::new(2, None);
    contexts.pages_mut().accept(contexts_page(1, &["alpha"]));
    contexts.set_scope(());
    assert_eq!(
        contexts.entries().len(),
        1,
        "the same scope keeps its entries"
    );

    let mut documents = PagedQueryCollection::<ContextDocumentPage>::new(2, None);
    documents.set_scope("research".into());
    documents.pages_mut().accept(ContextDocumentPage {
        collection_id: "research".into(),
        offset: 0,
        limit: 2,
        query: String::new(),
        total_count: 5,
        entries: Vec::new(),
    });
    documents.set_scope("research".into());
    assert_eq!(documents.total_count(), 5);
    documents.set_scope("notes".into());
    assert_eq!(documents.total_count(), 0);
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

#[test]
fn a_call_that_revalidates_reports_its_strongest_acceptance() {
    let revalidating = PageUpdate {
        acceptance: Some(PageAcceptance::Revalidating),
        notify: true,
        retry_after: None,
    };
    let updated = PageUpdate {
        acceptance: Some(PageAcceptance::Updated),
        notify: false,
        retry_after: None,
    };
    let folded = revalidating.then(updated);
    assert_eq!(folded.acceptance(), Some(PageAcceptance::Updated));
    assert!(folded.changed());
    assert!(folded.needs_render());

    let replaced = PageUpdate {
        acceptance: Some(PageAcceptance::Replaced),
        ..PageUpdate::default()
    };
    assert_eq!(
        replaced.then(updated).acceptance(),
        Some(PageAcceptance::Replaced)
    );
    assert_eq!(
        PageUpdate::default().then(PageUpdate::default()),
        PageUpdate::default()
    );
}

/// Drives queued Library work until the foreground and background executors are idle.
fn settle(cx: &TestAppContext) {
    for _ in 0..5 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
    }
}

/// A first read submits and waits; once the Library publishes the page, the update accepts it.
/// A second refresh of the same query reuses the published page without another read.
#[gpui::test]
fn a_refresh_reads_once_and_reuses_the_published_page(cx: &TestAppContext) {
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

    let mut prompts =
        PagedQueryCollection::<PromptPage>::new(2, Some(subscription.request_handle()));
    let update = prompts.refresh(String::new());
    assert!(prompts.is_loading());
    assert_eq!(prompts.error(), None);
    assert_eq!(update.acceptance(), None);
    settle(cx);

    let key = LibraryQueryStore::prompt_key(&ContentPageRequest::new(0, 2, String::new()));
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
/// published. The collection must ask again rather than wait for it.
#[gpui::test]
fn a_read_retired_by_a_change_while_it_runs_is_asked_again(cx: &TestAppContext) {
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
    let library = subscription.library_id().clone();
    let invalidate = |cx: &TestAppContext| {
        cx.update(|app| {
            app.global::<ApplicationSupervisor>()
                .handle()
                .invalidate_prompt_queries_for_test(&library);
        });
    };
    let key = LibraryQueryStore::prompt_key(&ContentPageRequest::new(0, 2, String::new()));
    let mut prompts =
        PagedQueryCollection::<PromptPage>::new(2, Some(subscription.request_handle()));
    prompts.refresh(String::new());
    settle(cx);
    prompts.receive_update(&key);
    assert!(!prompts.is_loading());

    for steps in 0..200 {
        // The retained page goes stale, so the collection reads it again.
        invalidate(cx);
        prompts.receive_update(&key);
        assert!(prompts.is_loading(), "a stale page is read again");
        for _ in 0..steps {
            cx.executor().tick();
        }
        // A change lands while that read may be running.
        invalidate(cx);
        prompts.receive_update(&key);
        settle(cx);
        prompts.receive_update(&key);
        assert!(
            !prompts.is_loading(),
            "the collection still waits after a change at step {steps}"
        );
    }

    prompts.set_request_handle(None);
    drop(subscription);
}
