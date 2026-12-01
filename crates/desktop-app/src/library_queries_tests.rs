use super::*;

fn failure(detail: &str) -> SupervisorError {
    SupervisorError::Content {
        detail: detail.to_owned(),
    }
}
use engine::{
    ids::{Generation, LibraryId},
    insights::{
        activity::{ActivityWindow, ResourceInsightSummary},
        resource_ordering::ResourceSort,
    },
    read_models::ResourceListEntry,
};

fn resource_entry(id: &str) -> ResourceListEntry {
    ResourceListEntry {
        id: crate::test_id(id.to_owned()),
        slug: crate::test_id(id.to_owned()),
        name: id.to_owned(),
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
        waiting_edit: None,
    }
}

fn publish(store: &mut LibraryQueryStore, value: CachedQueryValue) {
    let admission = store.admit_read(value.key());
    assert!(store.complete_read(&admission, Ok(value)));
}

#[test]
fn admitted_content_reads_publish_ready_data() {
    let mut store = LibraryQueryStore::default();
    let prompt = crate::content_authoring::fixtures::prompt("prompt body");
    let prompt_key = LibraryQueryKey::PromptDetail(prompt.id.as_str().into());
    assert!(store.begin_key(&prompt_key));
    assert!(!store.begin_key(&prompt_key));
    publish(
        &mut store,
        CachedQueryValue::Prompt(Arc::new(prompt.clone())),
    );
    let snapshot = store.snapshot::<Prompt>(&prompt_key);
    assert_eq!(snapshot.state, QueryLoadState::Ready);
    assert_eq!(snapshot.data.as_deref(), Some(&prompt));

    let document = crate::content_authoring::fixtures::document("context body");
    let document_key = LibraryQueryKey::ContextDocument(document.id.to_string());
    assert!(store.begin_key(&document_key));
    publish(
        &mut store,
        CachedQueryValue::ContextDocument(Arc::new(document.clone())),
    );
    let snapshot = store.snapshot::<ContextDocument>(&document_key);
    assert_eq!(snapshot.state, QueryLoadState::Ready);
    assert_eq!(snapshot.data.as_deref(), Some(&document));
}

#[test]
fn a_read_that_answers_another_key_fails_as_a_mismatched_query() {
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryKey::PromptDetail("expected".into());
    let admission = store.admit_read(key.clone());
    let other = crate::content_authoring::fixtures::prompt("other body");
    assert!(store.complete_read(&admission, Ok(CachedQueryValue::Prompt(Arc::new(other)))));
    let snapshot = store.snapshot::<Prompt>(&key);
    assert_eq!(snapshot.state, QueryLoadState::Failed);
    assert_eq!(snapshot.error, Some(SupervisorError::MismatchedQuery));
}

#[test]
fn each_family_keeps_only_its_most_recently_requested_settled_key() {
    let mut store = LibraryQueryStore::default();
    let first = LibraryQueryKey::PromptDetail("first".into());
    let second = LibraryQueryKey::PromptDetail("second".into());
    let collection = LibraryQueryKey::PromptCollection {
        query: String::new(),
    };
    for key in [&first, &collection] {
        assert!(store.fail_key(key, failure("settled")));
    }
    // A read in flight survives a newer key of its family, so its result still lands.
    let in_flight = LibraryQueryKey::PromptDetail("in flight".into());
    assert!(store.begin_key(&in_flight));
    assert!(store.begin_key(&second));
    let mut details = store.keys_for_family(QueryFamily::PromptDetail);
    details.sort_by_key(|key| format!("{key:?}"));
    assert_eq!(details, [in_flight.clone(), second.clone()]);
    // Another family is untouched.
    assert_eq!(
        store.keys_for_family(QueryFamily::PromptCollection),
        [collection]
    );
    assert_eq!(
        store.snapshot::<Prompt>(&first).state,
        QueryLoadState::NeverLoaded
    );

    assert!(store.fail_key(&in_flight, failure("settled")));
    assert!(store.fail_key(&second, failure("settled")));
    assert!(store.begin_key(&first));
    assert_eq!(store.keys_for_family(QueryFamily::PromptDetail), [first]);
}

#[test]
fn inflight_resource_pages_publish_one_prefix_to_independent_consumers() {
    let first = ResourcePageRequest::new(0, 2, "", None);
    let second = ResourcePageRequest {
        offset: 2,
        ..first.clone()
    };
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryStore::resource_key(&first);
    assert!(store.begin_key(&LibraryQueryStore::resource_key(&first)));
    assert!(!store.begin_key(&LibraryQueryStore::resource_key(&first)));
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &first);
    page.total_count = 4;
    page.entries = vec![resource_entry("a"), resource_entry("b")];
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    assert_eq!(
        store.snapshot::<ResourcePage>(&key).state,
        QueryLoadState::Ready
    );
    assert!(store.begin_key(&LibraryQueryStore::resource_key(&second)));
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &second);
    page.total_count = 4;
    page.entries = vec![resource_entry("c"), resource_entry("d")];
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    let snapshot = store.snapshot::<ResourcePage>(&key);
    // Every reader of the key shares the one retained prefix.
    assert!(
        snapshot
            .data
            .as_ref()
            .zip(store.snapshot::<ResourcePage>(&key).data)
            .is_some_and(|(first, second)| Arc::ptr_eq(first, &second))
    );
    assert_eq!(
        snapshot
            .data
            .unwrap_or_else(|| panic!("prefix"))
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    let bounded = store
        .page_snapshot_for_request::<ResourcePage>(&second)
        .data
        .unwrap_or_else(|| panic!("second page"));
    assert_eq!(bounded.entries[0].id, "c");
    assert_eq!(bounded.offset, 2);
}

#[test]
fn appended_pages_extend_the_retained_prefix_without_copying_it() {
    let first = ResourcePageRequest::new(0, 1, "", None);
    let second = ResourcePageRequest {
        offset: 1,
        ..first.clone()
    };
    let key = LibraryQueryStore::resource_key(&first);
    let mut store = LibraryQueryStore::default();
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &first);
    page.total_count = 2;
    page.entries = vec![resource_entry("a")];
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    let retained_name = |store: &LibraryQueryStore| {
        store.snapshot::<ResourcePage>(&key).data.map_or_else(
            || panic!("retained resource prefix"),
            |page| page.entries[0].name.as_ptr(),
        )
    };
    let before = retained_name(&store);
    let mut page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &second);
    page.total_count = 2;
    page.entries = vec![resource_entry("b")];
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    // A continuation moves into the retained prefix; copying the prefix per page is O(N²).
    assert_eq!(retained_name(&store), before);
}

#[test]
fn failed_resource_continuation_retains_prefix_and_can_restart() {
    let request = ResourcePageRequest::new(0, 1, "", None);
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryStore::resource_key(&request);
    let mut first = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    first.total_count = 3;
    first.entries = vec![resource_entry("a")];
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(first.clone())),
    );
    let gap = ResourcePageRequest {
        offset: 2,
        ..request.clone()
    };
    assert!(store.begin_key(&LibraryQueryStore::resource_key(&gap)));
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(ResourcePage::empty(
            LibraryId::from_u128(1),
            Generation::default(),
            &gap,
        ))),
    );
    let failed = store.snapshot::<ResourcePage>(&key);
    assert_eq!(failed.state, QueryLoadState::RefreshFailed);
    assert_eq!(failed.data.as_deref(), Some(&first));
    assert!(failed.error.is_some());
    assert!(store.begin_key(&LibraryQueryStore::resource_key(&request)));
    let replacement = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(replacement.clone())),
    );
    let refreshed = store.snapshot::<ResourcePage>(&key);
    assert_eq!(refreshed.data.as_deref(), Some(&replacement));
    assert!(refreshed.error.is_none());
    assert_eq!(refreshed.state, QueryLoadState::Ready);
}

#[test]
fn a_read_admitted_during_a_mutation_keeps_keys_waiting_on_it() {
    let mut store = LibraryQueryStore::default();
    let family = QueryFamily::PromptCollection;
    let waiting = LibraryQueryKey::PromptCollection {
        query: "waiting".into(),
    };
    let queued = LibraryQueryKey::PromptCollection {
        query: "queued".into(),
    };
    store.retain_key(&waiting);
    assert_eq!(
        store.snapshot::<PromptPage>(&waiting).state,
        QueryLoadState::NeverLoaded
    );
    assert!(store.needs_revalidation(&waiting));

    let admission = store.admit_read_beside_waiting(queued);
    assert!(store.accepts_read(&admission));
    assert!(store.keys_for_family(family).contains(&waiting));
    assert!(
        store.begin_key(&waiting),
        "a waiting key has no attempt blocking its later read"
    );
}

#[test]
fn read_admission_rejects_invalidated_replaced_and_completed_attempts() {
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryKey::PromptDetail("prompt".into());
    let first = store.admit_read(key.clone());
    assert!(store.accepts_read(&first));
    store.invalidate_family(QueryFamily::PromptDetail);
    let replacement = store.admit_read(key.clone());
    assert!(!store.accepts_read(&first));
    assert!(store.accepts_read(&replacement));
    assert!(!store.retire_read(&first));
    assert!(store.accepts_read(&replacement));
    assert!(store.fail_key(
        &key,
        SupervisorError::Content {
            detail: "read failed".to_owned()
        }
    ));
    assert!(!store.accepts_read(&replacement));
    let retried = store.admit_read(key.clone());
    assert!(store.accepts_read(&retried));
    let mut reopened = LibraryQueryStore::default();
    let fresh = reopened.admit_read(key);
    assert!(!reopened.accepts_read(&retried));
    assert!(reopened.accepts_read(&fresh));
    assert!(reopened.retire_read(&fresh));
    assert!(!reopened.accepts_read(&fresh));
}

#[test]
fn completion_uses_its_captured_attempt_for_success_and_failure() {
    let mut store = LibraryQueryStore::default();
    let request = ResourcePageRequest::new(0, 10, "", None);
    let key = LibraryQueryStore::resource_key(&request);
    let first = store.admit_read(key.clone());
    store.invalidate_family(QueryFamily::ResourceCollection);
    let current = store.admit_read(key.clone());
    let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    assert!(!store.complete_read(&first, Err(failure("old failure"))));
    assert!(!store.complete_read(
        &first,
        Ok(CachedQueryValue::ResourcePage(Arc::new(page.clone())))
    ));
    let loading = store.snapshot::<ResourcePage>(&key);
    assert_eq!(loading.state, QueryLoadState::Loading);
    assert!(loading.error.is_none());
    assert!(store.complete_read(
        &current,
        Ok(CachedQueryValue::ResourcePage(Arc::new(page.clone())))
    ));
    assert!(!store.complete_read(&current, Err(failure("duplicate failure"))));
    let ready = store.snapshot::<ResourcePage>(&key);
    assert_eq!(ready.data.as_deref(), Some(&page));
    assert_eq!(ready.state, QueryLoadState::Ready);
    assert!(ready.error.is_none());
}

#[test]
fn collection_identity_excludes_pagination_but_preserves_all_result_affecting_inputs() {
    let first =
        ResourcePageRequest::new(0, 32, "search", Some(domain::resource::ResourceKind::Skill))
            .for_harness(domain::harness::HarnessId::Codex)
            .with_scope(engine::queries::ResourceScope::project("project"))
            .with_activity_window(ActivityWindow::Days30)
            .with_sort(ResourceSort::LoadsDescending);
    let next = ResourceCollectionKey::from_request(&ResourcePageRequest {
        offset: 32,
        limit: 32,
        ..first.clone()
    });
    assert_eq!(ResourceCollectionKey::from_request(&first), next);
    assert_eq!(next.page_request(32, 32).offset, 32);
    assert_eq!(next.page_request(32, 32).limit, 32);
    for excluded in [
        first
            .clone()
            .with_kind_operator(engine::queries::ResourceFilterOperator::IsNot),
        first.with_harness_operator(engine::queries::ResourceFilterOperator::IsNot),
    ] {
        let key = ResourceCollectionKey::from_request(&excluded);
        assert_ne!(key, next);
        assert_eq!(key.page_request(0, 32), excluded);
        let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &excluded);
        assert_eq!(
            LibraryQueryStore::resource_key_for_page(&page),
            LibraryQueryKey::ResourceCollection(key)
        );
    }
}

#[test]
fn prompt_and_context_keys_retain_the_backend_query_verbatim() {
    let prompt = ContentPageRequest::new(0, 10, "  Mixed Case  ");
    let context = ContentPageRequest::new(0, 10, "  Mixed Case  ");
    assert_eq!(
        LibraryQueryStore::prompt_key(&prompt),
        LibraryQueryKey::PromptCollection {
            query: "  Mixed Case  ".into()
        }
    );
    assert_eq!(
        LibraryQueryStore::context_key(&context),
        LibraryQueryKey::ContextCollection {
            query: "  Mixed Case  ".into()
        }
    );
}

#[test]
fn typed_snapshot_keeps_data_and_state_together() {
    let request = ResourcePageRequest::new(0, 10, "search", None);
    let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(page.clone())),
    );
    let snapshot = store.snapshot::<ResourcePage>(&LibraryQueryStore::resource_key(&request));
    assert_eq!(snapshot.data.as_deref(), Some(&page));
    assert_eq!(snapshot.state, QueryLoadState::Ready);
    assert!(snapshot.error.is_none());
    // Snapshots share the retained page instead of copying it.
    let shared = store
        .page_snapshot_for_request::<ResourcePage>(&request)
        .data;
    assert!(
        snapshot
            .data
            .zip(shared)
            .is_some_and(|(first, second)| Arc::ptr_eq(&first, &second))
    );
}

#[test]
fn request_snapshot_retains_data_while_exposing_stale_state_after_invalidation() {
    let request = ResourcePageRequest::new(0, 10, "search", None);
    let page = ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request);
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(page.clone())),
    );
    assert!(
        store
            .cache
            .invalidate(&LibraryQueryStore::resource_key(&request))
    );

    assert!(!store.page_ready::<ResourcePage>(&request));
    let snapshot = store.page_snapshot_for_request::<ResourcePage>(&request);
    assert_eq!(snapshot.data.as_deref(), Some(&page));
    assert_eq!(snapshot.state, QueryLoadState::Stale);
}

#[test]
fn contiguous_pages_share_one_prefix_and_can_be_requested_again() {
    let first = ResourcePageRequest::new(0, 2, "search", None);
    let second = ResourcePageRequest::new(2, 2, "search", None);
    let mut first_page =
        ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &first);
    first_page.entries = vec![resource_entry("first"), resource_entry("second")];
    first_page.total_count = 4;
    let mut second_page =
        ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &second);
    second_page.entries = vec![resource_entry("third"), resource_entry("fourth")];
    second_page.total_count = 4;
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(first_page)),
    );
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(second_page)),
    );

    assert!(store.page_ready::<ResourcePage>(&first));
    assert!(store.page_ready::<ResourcePage>(&second));
    let snapshot = store.page_snapshot_for_request::<ResourcePage>(&second);
    assert_eq!(
        snapshot.data.as_ref().map(|page| page
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>()),
        Some(vec!["third", "fourth"])
    );
}

#[test]
fn noncontiguous_pages_do_not_create_a_false_prefix() {
    let first = ResourcePageRequest::new(0, 2, "search", None);
    let skipped = ResourcePageRequest::new(4, 2, "search", None);
    let mut first_page =
        ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &first);
    first_page.entries = vec![resource_entry("first"), resource_entry("second")];
    first_page.total_count = 6;
    let mut skipped_page =
        ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &skipped);
    skipped_page.entries = vec![resource_entry("fifth"), resource_entry("sixth")];
    skipped_page.total_count = 6;
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(first_page)),
    );
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(skipped_page)),
    );

    assert!(!store.page_ready::<ResourcePage>(&skipped));
    let snapshot = store.page_snapshot_for_request::<ResourcePage>(&skipped);
    assert!(snapshot.data.is_none());
}

/// Merges `second` into `first` and reads it back as the requested second page.
fn assert_contiguous_pages_merge<P>(first: &P, second: &P, second_request: &P::Request)
where
    P: CollectionPage + PartialEq + std::fmt::Debug,
{
    let mut merged =
        merge_page(first.clone(), second.clone()).unwrap_or_else(|_| panic!("merged prefix"));
    assert_eq!(
        page_for_request(Arc::new(merged.clone()), second_request).as_deref(),
        Some(second)
    );
    let (offset, limit, entries) = merged.window();
    assert_eq!((*offset, *limit, entries.len()), (0, 4, 4));
}

#[test]
fn content_pages_merge_into_retained_prefixes() {
    let prompt = |index| domain::prompt_context::PromptSummary {
        id: match domain::identifiers::PromptId::try_new(format!("prompt-{index}")) {
            Ok(id) => id,
            Err(error) => panic!("valid Prompt ID: {error}"),
        },
        name: format!("Prompt {index}"),
        slug: format!("prompt-{index}"),
        description: String::new(),
        content_format: domain::prompt_context::ContentFormat::Markdown,
        digest: String::new(),
        updated_at: String::new(),
    };
    let prompt_page = |offset: usize| PromptPage {
        offset,
        limit: 2,
        query: "query".into(),
        total_count: 4,
        entries: vec![prompt(offset), prompt(offset + 1)],
    };
    assert_contiguous_pages_merge(
        &prompt_page(0),
        &prompt_page(2),
        &ContentPageRequest::new(2, 2, "query"),
    );

    let collection = |index| ContextCollectionSummary {
        id: crate::test_id(format!("collection-{index}")),
        title: format!("Collection {index}"),
        description: String::new(),
        document_count: 0,
        slug: String::new(),
        project_id: None,
        file_count: 0,
        token_count: 0,
        created_at: String::new(),
        updated_at: String::new(),
    };
    let collection_page = |offset: usize| ContextCollectionPage {
        offset,
        limit: 2,
        query: "query".into(),
        total_count: 4,
        entries: vec![collection(offset), collection(offset + 1)],
    };
    assert_contiguous_pages_merge(
        &collection_page(0),
        &collection_page(2),
        &ContentPageRequest::new(2, 2, "query"),
    );

    let document = |index| domain::prompt_context::ContextDocumentSummary {
        id: crate::test_id(format!("document-{index}")),
        collection_id: crate::test_id("collection"),
        relative_path: format!("document-{index}.md"),
        name: format!("Document {index}"),
        description: String::new(),
        content_format: domain::prompt_context::ContentFormat::Markdown,
        digest: format!("digest-{index}"),
        token_count: 0,
        updated_at: String::new(),
    };
    let document_page = |offset: usize| ContextDocumentPage {
        collection_id: "collection".into(),
        offset,
        limit: 2,
        query: "query".into(),
        total_count: 4,
        entries: vec![document(offset), document(offset + 1)],
    };
    assert_contiguous_pages_merge(
        &document_page(0),
        &document_page(2),
        &ContextDocumentPageRequest::new("collection", 2, 2, "query"),
    );
    assert!(
        page_for_request(
            Arc::new(document_page(0)),
            &ContextDocumentPageRequest::new("collection", 0, 2, "other"),
        )
        .is_none()
    );
}

#[test]
fn family_invalidation_retires_an_in_flight_attempt_before_publication() {
    let request = ResourcePageRequest::new(0, 10, "search", None);
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(ResourcePage::empty(
            LibraryId::from_u128(1),
            Generation::default(),
            &request,
        ))),
    );
    let key = LibraryQueryStore::resource_key(&request);
    let admission = store.admit_read(key);

    assert_eq!(store.invalidate_family(QueryFamily::ResourceCollection), 1);
    assert!(!store.complete_read(
        &admission,
        Ok(CachedQueryValue::ResourcePage(Arc::new(
            ResourcePage::empty(LibraryId::from_u128(1), Generation::default(), &request,)
        ))),
    ));
}
