use super::*;

fn failure(detail: &str) -> SupervisorError {
    SupervisorError::Content {
        detail: detail.to_owned(),
    }
}
use crate::resource_test_support::{test_list_entry, test_resource_page};
use engine::insights::{activity::ActivityWindow, resource_ordering::ResourceSort};

/// The page answering `request` with a row per id in `ids`, out of `total_count`.
fn listed_page(request: &ResourcePageRequest, total_count: usize, ids: &[&str]) -> ResourcePage {
    ResourcePage {
        total_count,
        ..test_resource_page(request, ids.iter().map(|id| test_list_entry(id)).collect())
    }
}

fn publish(store: &mut LibraryQueryStore, value: CachedQueryValue) {
    let admission = store.admit_read(value.key());
    assert_eq!(
        store.complete_read(&admission, Ok(value)),
        ReadCompletion::Published
    );
}

#[test]
fn admitted_content_reads_publish_ready_data() {
    let mut store = LibraryQueryStore::default();
    let prompt = crate::content_authoring::fixtures::prompt("prompt body");
    let prompt_key = LibraryQueryKey::PromptDetail(prompt.id.as_str().into());
    assert!(store.request_key(&prompt_key));
    assert!(!store.request_key(&prompt_key));
    publish(
        &mut store,
        CachedQueryValue::Prompt(Arc::new(prompt.clone())),
    );
    let snapshot = store.snapshot::<Prompt>(&prompt_key);
    assert_eq!(snapshot, QuerySnapshot::Ready(Arc::new(prompt)));

    let document = crate::content_authoring::fixtures::document("context body");
    let document_key = LibraryQueryKey::ContextDocument(document.id.to_string());
    assert!(store.request_key(&document_key));
    publish(
        &mut store,
        CachedQueryValue::ContextDocument(Arc::new(document.clone())),
    );
    let snapshot = store.snapshot::<ContextDocument>(&document_key);
    assert_eq!(snapshot, QuerySnapshot::Ready(Arc::new(document)));
}

#[test]
fn a_read_that_answers_another_key_fails_as_a_mismatched_query() {
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryKey::PromptDetail("expected".into());
    let admission = store.admit_read(key.clone());
    let other = crate::content_authoring::fixtures::prompt("other body");
    assert_eq!(
        store.complete_read(&admission, Ok(CachedQueryValue::Prompt(Arc::new(other)))),
        ReadCompletion::Published
    );
    let snapshot = store.snapshot::<Prompt>(&key);
    assert_eq!(
        snapshot,
        QuerySnapshot::Failed {
            retained: None,
            error: SupervisorError::MismatchedQuery,
        }
    );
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
    // A read a worker runs survives a newer key of its family, so its result still lands.
    let in_flight = LibraryQueryKey::PromptDetail("in flight".into());
    let _running = store.admit_read(in_flight.clone());
    assert!(store.request_key(&second));
    let mut details = store.keys_for_family(QueryFamily::PromptDetail);
    details.sort_by_key(|key| format!("{key:?}"));
    assert_eq!(details, [in_flight.clone(), second.clone()]);
    // Another family is untouched.
    assert_eq!(
        store.keys_for_family(QueryFamily::PromptCollection),
        [collection]
    );
    assert_eq!(store.snapshot::<Prompt>(&first), QuerySnapshot::Unrequested);

    assert!(store.fail_key(&in_flight, failure("settled")));
    assert!(store.fail_key(&second, failure("settled")));
    assert!(store.request_key(&first));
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
    assert!(store.request_key(&LibraryQueryStore::resource_key(&first)));
    assert!(!store.request_key(&LibraryQueryStore::resource_key(&first)));
    let page = listed_page(&first, 4, &["a", "b"]);
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    assert!(store.snapshot::<ResourcePage>(&key).is_ready());
    assert!(store.request_key(&LibraryQueryStore::resource_key(&second)));
    let page = listed_page(&second, 4, &["c", "d"]);
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    let snapshot = store.snapshot::<ResourcePage>(&key);
    // Every reader of the key shares the one retained prefix.
    assert!(
        snapshot
            .data()
            .zip(store.snapshot::<ResourcePage>(&key).data())
            .is_some_and(|(first, second)| Arc::ptr_eq(first, second))
    );
    assert_eq!(
        snapshot
            .into_data()
            .unwrap_or_else(|| panic!("prefix"))
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    let bounded = store
        .page_snapshot_for_request::<ResourcePage>(&second)
        .into_data()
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
    let page = listed_page(&first, 2, &["a"]);
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    let retained_name = |store: &LibraryQueryStore| {
        store
            .snapshot::<ResourcePage>(&key)
            .into_data()
            .map_or_else(
                || panic!("retained resource prefix"),
                |page| page.entries[0].name.as_ptr(),
            )
    };
    let before = retained_name(&store);
    let page = listed_page(&second, 2, &["b"]);
    publish(&mut store, CachedQueryValue::ResourcePage(Arc::new(page)));
    // A continuation moves into the retained prefix; copying the prefix per page is O(N²).
    assert_eq!(retained_name(&store), before);
}

#[test]
fn failed_resource_continuation_retains_prefix_and_can_restart() {
    let request = ResourcePageRequest::new(0, 1, "", None);
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryStore::resource_key(&request);
    let first = listed_page(&request, 3, &["a"]);
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(first.clone())),
    );
    let gap = ResourcePageRequest {
        offset: 2,
        ..request.clone()
    };
    assert!(store.request_key(&LibraryQueryStore::resource_key(&gap)));
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(test_resource_page(&gap, Vec::new()))),
    );
    let failed = store.snapshot::<ResourcePage>(&key);
    assert!(
        matches!(
            &failed,
            QuerySnapshot::Failed {
                retained: Some(retained),
                error: SupervisorError::Request(engine::errors::RequestError::Stale { .. }),
            } if retained.as_ref() == &first
        ),
        "a page past the retained prefix is a stale continuation: {failed:?}"
    );
    assert!(store.request_key(&LibraryQueryStore::resource_key(&request)));
    let replacement = test_resource_page(&request, Vec::new());
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(replacement.clone())),
    );
    let refreshed = store.snapshot::<ResourcePage>(&key);
    assert_eq!(refreshed, QuerySnapshot::Ready(Arc::new(replacement)));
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
    let page = test_resource_page(&request, Vec::new());
    assert_eq!(
        store.complete_read(&first, Err(failure("old failure"))),
        ReadCompletion::Ignored
    );
    assert_eq!(
        store.complete_read(
            &first,
            Ok(CachedQueryValue::ResourcePage(Arc::new(page.clone())))
        ),
        ReadCompletion::Ignored
    );
    let loading = store.snapshot::<ResourcePage>(&key);
    assert_eq!(loading, QuerySnapshot::Loading { retained: None });
    assert_eq!(
        store.complete_read(
            &current,
            Ok(CachedQueryValue::ResourcePage(Arc::new(page.clone())))
        ),
        ReadCompletion::Published
    );
    assert_eq!(
        store.complete_read(&current, Err(failure("duplicate failure"))),
        ReadCompletion::Ignored
    );
    let ready = store.snapshot::<ResourcePage>(&key);
    assert_eq!(ready, QuerySnapshot::Ready(Arc::new(page)));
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
        let page = test_resource_page(&excluded, Vec::new());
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
    let page = test_resource_page(&request, Vec::new());
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(page.clone())),
    );
    let snapshot = store.snapshot::<ResourcePage>(&LibraryQueryStore::resource_key(&request));
    assert_eq!(snapshot, QuerySnapshot::Ready(Arc::new(page)));
    // Snapshots share the retained page instead of copying it.
    let shared = store
        .page_snapshot_for_request::<ResourcePage>(&request)
        .into_data();
    assert!(
        snapshot
            .into_data()
            .zip(shared)
            .is_some_and(|(first, second)| Arc::ptr_eq(&first, &second))
    );
}

#[test]
fn request_snapshot_retains_data_while_exposing_stale_state_after_invalidation() {
    let request = ResourcePageRequest::new(0, 10, "search", None);
    let page = test_resource_page(&request, Vec::new());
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
    assert_eq!(
        snapshot,
        QuerySnapshot::Stale {
            retained: Some(Arc::new(page)),
        }
    );
}

#[test]
fn contiguous_pages_share_one_prefix_and_can_be_requested_again() {
    let first = ResourcePageRequest::new(0, 2, "search", None);
    let second = ResourcePageRequest::new(2, 2, "search", None);
    let first_page = listed_page(&first, 4, &["first", "second"]);
    let second_page = listed_page(&second, 4, &["third", "fourth"]);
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
        snapshot.data().map(|page| page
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
    let first_page = listed_page(&first, 6, &["first", "second"]);
    let skipped_page = listed_page(&skipped, 6, &["fifth", "sixth"]);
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
    assert!(snapshot.data().is_none());
    assert!(matches!(
        snapshot,
        QuerySnapshot::Failed {
            retained: None,
            error: SupervisorError::Request(engine::errors::RequestError::Stale { .. }),
        }
    ));
}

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
}

#[test]
fn family_invalidation_retires_an_in_flight_attempt_before_publication() {
    let request = ResourcePageRequest::new(0, 10, "search", None);
    let mut store = LibraryQueryStore::default();
    publish(
        &mut store,
        CachedQueryValue::ResourcePage(Arc::new(test_resource_page(&request, Vec::new()))),
    );
    let key = LibraryQueryStore::resource_key(&request);
    let admission = store.admit_read(key);

    assert_eq!(store.invalidate_family(QueryFamily::ResourceCollection), 1);
    assert_eq!(
        store.complete_read(
            &admission,
            Ok(CachedQueryValue::ResourcePage(Arc::new(
                test_resource_page(&request, Vec::new())
            ))),
        ),
        ReadCompletion::RerunNeeded
    );
    assert_eq!(
        store.snapshot::<ResourcePage>(&LibraryQueryStore::resource_key(&request)),
        QuerySnapshot::Stale {
            retained: Some(Arc::new(test_resource_page(&request, Vec::new()))),
        }
    );
}

#[test]
fn a_read_invalidated_in_flight_stays_loading_and_reruns_once_it_completes() {
    let mut store = LibraryQueryStore::default();
    let key = LibraryQueryKey::Sources;
    assert_eq!(store.phase(&key), QueryPhase::Unrequested);

    let first = store.admit_read(key.clone());
    assert_eq!(
        store.snapshot::<Vec<UpstreamSourceStatus>>(&key),
        QuerySnapshot::Loading { retained: None }
    );

    // Repeated invalidations while the first read is in flight coalesce: the key still waits on
    // that read, so nobody asking for it starts another.
    assert_eq!(store.invalidate_family(QueryFamily::Sources), 1);
    assert_eq!(store.invalidate_family(QueryFamily::Sources), 1);
    assert_eq!(
        store.snapshot::<Vec<UpstreamSourceStatus>>(&key),
        QuerySnapshot::Loading { retained: None }
    );
    assert_eq!(store.phase(&key), QueryPhase::Loading);
    assert!(!store.phase(&key).starts_read_when_asked());
    assert!(!store.request_key(&key));
    assert!(!store.accepts_read(&first));

    // When the retired first attempt finishes, its stale payload is discarded and it signals
    // `RerunNeeded` once so the supervisor starts a fresh attempt.
    assert_eq!(
        store.complete_read(&first, Ok(CachedQueryValue::Sources(Arc::new(Vec::new())))),
        ReadCompletion::RerunNeeded
    );
    assert_eq!(
        store.complete_read(&first, Ok(CachedQueryValue::Sources(Arc::new(Vec::new())))),
        ReadCompletion::Ignored
    );
    assert_eq!(
        store.snapshot::<Vec<UpstreamSourceStatus>>(&key),
        QuerySnapshot::Stale { retained: None }
    );

    // The fresh attempt settles the key cleanly to `Ready`.
    let rerun = store.admit_read(key.clone());
    assert_eq!(
        store.complete_read(&rerun, Ok(CachedQueryValue::Sources(Arc::new(Vec::new())))),
        ReadCompletion::Published
    );
    assert_eq!(
        store.snapshot::<Vec<UpstreamSourceStatus>>(&key),
        QuerySnapshot::Ready(Arc::new(Vec::new()))
    );
}

#[test]
fn a_request_superseded_before_it_runs_leaves_nothing_loading() {
    let mut store = LibraryQueryStore::default();
    let request = |query: &str| ContentPageRequest::new(0, 25, query);
    let first = LibraryQueryStore::prompt_key(&request("a"));
    let newer = LibraryQueryStore::prompt_key(&request("ab"));
    assert!(store.request_key(&first));
    assert_eq!(
        store.snapshot::<PromptPage>(&first),
        QuerySnapshot::Loading { retained: None }
    );

    // The newer query replaces the queued one before any worker admits it.
    assert!(store.request_key(&newer));
    assert_eq!(
        store.snapshot::<PromptPage>(&first),
        QuerySnapshot::Unrequested
    );
    assert_eq!(
        store.keys_for_family(QueryFamily::PromptCollection),
        std::slice::from_ref(&newer)
    );

    // A request the scheduler dropped unrun is taken back, so whoever watches asks again.
    assert!(store.withdraw_request(&newer));
    assert_eq!(
        store.snapshot::<PromptPage>(&newer),
        QuerySnapshot::Stale { retained: None }
    );
    assert!(!store.withdraw_request(&newer));
}

#[test]
fn resource_collection_key_distinguishes_off_filter_and_pages_preserve_off_count() {
    use engine::queries::ResourceOffFilter;

    let all_req = ResourcePageRequest::new(0, 10, "", None).with_off_filter(ResourceOffFilter::All);
    let on_req =
        ResourcePageRequest::new(0, 10, "", None).with_off_filter(ResourceOffFilter::OnlyOn);
    let off_req =
        ResourcePageRequest::new(0, 10, "", None).with_off_filter(ResourceOffFilter::OnlyOff);

    let all_key = ResourceCollectionKey::from_request(&all_req);
    let on_key = ResourceCollectionKey::from_request(&on_req);
    let off_key = ResourceCollectionKey::from_request(&off_req);
    assert_ne!(all_key, on_key);
    assert_ne!(on_key, off_key);
    assert_ne!(all_key, off_key);
    assert_eq!(
        on_key.page_request(0, 10).off_filter,
        ResourceOffFilter::OnlyOn
    );
    assert_eq!(
        off_key.page_request(0, 10).off_filter,
        ResourceOffFilter::OnlyOff
    );

    let mut first = ResourcePage {
        off_count: 3,
        ..listed_page(&on_req, 2, &["a"])
    };
    let windowed = first.with_window(0, 1, first.entries.clone());
    assert_eq!(windowed.off_filter, ResourceOffFilter::OnlyOn);
    assert_eq!(windowed.off_count, 3);

    let next = ResourcePage {
        off_count: 5,
        ..listed_page(&on_req, 2, &["b"])
    };
    assert!(first.continued_by(&next));
    first.absorb(&next);
    assert_eq!(first.off_count, 5);
}
