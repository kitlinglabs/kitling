use super::*;
use crate::test_support::TestResult;
use storage::test_support::test_id;

fn poll_delay(shutdown: &Receiver<()>, timer: impl Future<Output = ()>) -> Option<Delay> {
    let mut delay = std::pin::pin!(delay_unless_shutdown(shutdown, timer));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match delay.as_mut().poll(&mut context) {
        std::task::Poll::Ready(delay) => Some(delay),
        std::task::Poll::Pending => None,
    }
}

#[test]
fn closing_the_scheduler_interrupts_a_pending_delay() {
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    let shutdown = scheduler.shutdown_signal();
    assert_eq!(poll_delay(&shutdown, std::future::pending()), None);

    scheduler.close();

    // The timer never completes, so only teardown can end the wait.
    assert_eq!(
        poll_delay(&shutdown, std::future::pending()),
        Some(Delay::Shutdown)
    );
}

#[test]
fn an_open_scheduler_lets_the_delay_elapse() {
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    let shutdown = scheduler.shutdown_signal();

    assert_eq!(
        poll_delay(&shutdown, std::future::ready(())),
        Some(Delay::Elapsed)
    );
    assert!(!scheduler.shutdown_signal().is_closed());
}

fn activity_change(path: &str) -> ActivityScanRequest {
    let Ok(source_id) =
        engine::usage::UsageSourceId::try_new(harnesses::usage::CODEX_USAGE_SOURCE_ID)
    else {
        panic!("static Codex usage source id is invalid");
    };
    let change = engine::usage::UsageSourceChange::new(
        engine::usage::UsageSourceKey::new(domain::harness::HarnessId::Codex, source_id),
        [engine::usage::UsageChangedPath::try_new(path)
            .unwrap_or_else(|error| panic!("invalid fixture path: {error}"))],
    )
    .unwrap_or_else(|error| panic!("invalid fixture change: {error}"));
    ActivityScanRequest::dirty_sources(vec![change])
}

#[test]
fn streaming_activity_waits_for_a_quiet_period() {
    let start = Instant::now();
    let mut debounce = ActivityDebounce::default();
    assert_eq!(debounce.deadline(), None);
    debounce.record(activity_change("one.jsonl"), start);
    debounce.record(
        activity_change("two.jsonl"),
        start + Duration::from_millis(300),
    );
    let quiet = start + Duration::from_millis(300) + ACTIVITY_DEBOUNCE_DELAY;
    assert_eq!(debounce.deadline(), Some(quiet));
    assert!(debounce.take_due(start + ACTIVITY_DEBOUNCE_DELAY).is_none());
    let due = debounce
        .take_due(quiet)
        .unwrap_or_else(|| panic!("quiet activity was not released"));
    let mut expected = activity_change("one.jsonl");
    expected.merge(activity_change("two.jsonl"));
    assert_eq!(due, expected);
    assert_eq!(debounce.deadline(), None);
}

#[test]
fn continuous_activity_is_released_by_the_max_wait() {
    let start = Instant::now();
    let mut debounce = ActivityDebounce::default();
    let mut now = start;
    while now < start + ACTIVITY_DEBOUNCE_MAX_WAIT {
        debounce.record(activity_change("stream.jsonl"), now);
        assert!(debounce.take_due(now).is_none());
        now += Duration::from_millis(300);
    }
    assert_eq!(
        debounce.deadline(),
        Some(start + ACTIVITY_DEBOUNCE_MAX_WAIT)
    );
    assert!(debounce.take_due(now).is_some());
    debounce.record(activity_change("next.jsonl"), now);
    assert_eq!(debounce.deadline(), Some(now + ACTIVITY_DEBOUNCE_DELAY));
}

#[test]
fn a_reconciliation_pass_is_summarised_once_when_it_ends() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_all_harness_reconciliation());
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::HarnessReconciliation(_))
    ));
    assert!(scheduler.harness_reconciliation_busy());
    scheduler.tally_reconciled_target(ReconciledTarget::Delivered);
    scheduler.tally_reconciled_target(ReconciledTarget::LeftAlone);
    // The step queued its continuation: the pass goes on.
    assert!(scheduler.enqueue_harness_reconciliation_request(
        crate::reconciliation_request::HarnessReconciliationRequest::all_active()
    ));
    assert_eq!(
        scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
        None
    );
    assert!(scheduler.harness_reconciliation_busy());

    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some()
    );
    scheduler.tally_reconciled_target(ReconciledTarget::Delivered);
    assert_eq!(
        scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
        Some(ReconciliationTally {
            delivered: 2,
            left_alone: 1,
            failed: 0,
        })
    );
    assert!(!scheduler.harness_reconciliation_busy());
    assert_eq!(
        scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
        None
    );
}

#[test]
fn awaited_delivery_follows_a_pass_from_its_commit_until_it_ends() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    let awaited = scheduler.awaited_delivery();
    let resource = test_id::<ResourceId>("resource");
    let only_resource = AwaitedDelivery::Resources(vec![resource.clone()].into());
    let pass = HarnessReconciliationRequest::resource(resource);
    assert_eq!(awaited.current(), AwaitedDelivery::Nothing);

    scheduler.hold_committed_delivery(&pass);
    assert_eq!(awaited.current(), only_resource, "held from the commit");
    assert!(scheduler.queue_committed_delivery(Some(pass)));
    assert_eq!(
        awaited.current(),
        only_resource,
        "queued in place of the hold"
    );

    let Some(ScheduledLibraryWork::HarnessReconciliation(step)) =
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
    else {
        panic!("the pass was not queued");
    };
    assert_eq!(awaited.current(), only_resource, "while its step runs");
    assert!(scheduler.enqueue_automatic_harness_mutation(
        LibraryMutation::ExportPortablePackage {
            destination: "install".into(),
        },
        step.clone(),
        "codex".to_owned(),
    ));
    assert_eq!(
        scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance),
        None
    );
    assert_eq!(awaited.current(), only_resource, "while its install waits");

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::AutomaticHarnessMutation(_))
    ));
    assert_eq!(awaited.current(), only_resource, "while its install runs");
    // Publishing the install queues the pass's continuation before settling.
    assert!(
        scheduler.enqueue_harness_reconciliation_request(
            step.after_automatic_target("codex".to_owned())
        )
    );
    let _ = scheduler.settle_harness_reconciliation(LibraryExecutionClass::SerializedWrite);
    assert_eq!(
        awaited.current(),
        only_resource,
        "while its continuation waits"
    );

    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some()
    );
    let _ = scheduler.settle_harness_reconciliation(LibraryExecutionClass::Maintenance);
    assert_eq!(
        awaited.current(),
        AwaitedDelivery::Nothing,
        "the pass ended"
    );
    assert!(!scheduler.awaits_delivery());
}

#[test]
fn awaited_delivery_covers_everything_for_a_full_pass_and_nothing_while_paused() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    let awaited = scheduler.awaited_delivery();
    assert!(
        scheduler.enqueue_harness_reconciliation_request(
            HarnessReconciliationRequest::resources(vec![
                test_id::<ResourceId>("b"),
                test_id::<ResourceId>("a"),
            ])
            .unwrap_or_else(|| panic!("no Resources selected"))
        )
    );
    assert_eq!(
        awaited.current(),
        AwaitedDelivery::Resources(
            vec![test_id::<ResourceId>("a"), test_id::<ResourceId>("b")].into()
        )
    );
    assert!(scheduler.enqueue_harness_reconciliation(domain::harness::HarnessId::Codex));
    assert_eq!(awaited.current(), AwaitedDelivery::Everything);

    scheduler.set_automatic_paused(true);
    assert_eq!(awaited.current(), AwaitedDelivery::Nothing);
    scheduler.set_automatic_paused(false);
    assert_eq!(awaited.current(), AwaitedDelivery::Everything);
}

/// A commit whose job never settled (it panicked) holds nothing once the write lane moves on.
#[test]
fn the_write_lane_drops_a_commit_hold_its_job_left_behind() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    scheduler.hold_committed_delivery(&HarnessReconciliationRequest::resource(
        test_id::<ResourceId>("resource"),
    ));
    assert!(scheduler.awaits_delivery());
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::SerializedWrite)
            .is_none()
    );
    assert!(!scheduler.awaits_delivery());
}

#[test]
fn long_usage_observation_does_not_hold_the_writer_gate() {
    let activity = ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Activity(
        ActivityScanRequest::full_scan(),
    ));
    // The lane's first observation may initialize token footprints under the storage write
    // session; every later scan leaves queued writes free to run.
    assert!(activity.requires_writer_gate(false));
    assert!(!activity.requires_writer_gate(true));
    assert!(
        !ScheduledLibraryWork::HarnessReconciliation(HarnessReconciliationRequest::all_active())
            .requires_writer_gate(true)
    );
    assert!(
        ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(
            engine::library_runtime::ReconcileRequest::sources(SourceRefreshRequest::full_scan()),
        ))
        .requires_writer_gate(true)
    );
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(
        scheduler.enqueue_resource_draft_write(ResourceDraftWriteRequest::clear(
            test_id::<domain::identifiers::ResourceId>("resource"),
            test_id::<domain::identifiers::DraftId>("draft"),
            engine::responder::channel().0,
        ))
    );
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::SerializedWrite)
            .is_some_and(|write| write.requires_writer_gate(true))
    );
}

#[test]
fn closing_stops_admission_and_releases_every_lane() {
    let (scheduler, read, write, maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_all_harness_reconciliation());
    let shutdown = scheduler.shutdown_signal();
    scheduler.close();
    assert!(!scheduler.enqueue_page(ResourcePageRequest::new(0, 10, "closed", None)));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
    let _ = maintenance.try_recv();
    for receiver in [read, write, maintenance, shutdown] {
        assert!(receiver.is_closed());
        assert_eq!(
            receiver.try_recv(),
            Err(async_channel::TryRecvError::Closed)
        );
    }
}

#[test]
fn follow_up_batches_do_not_inherit_execution_ancestry() -> std::io::Result<()> {
    // Keep a second dispatcher registered while capturing. With a single live dispatcher,
    // tracing-core computes a new callsite's interest from the registering thread's default, so
    // a callsite first hit by a concurrent test without a subscriber stays disabled here.
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let output = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Mutex::new(output.reopen()?))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        assert!(scheduler.enqueue_all_harness_reconciliation());
        scheduler
            .work_span(LibraryExecutionClass::Maintenance)
            .in_scope(|| {
                assert!(scheduler.admit(LibraryExecutionClass::SerializedWrite, |_| true));
            });
        scheduler
            .work_span(LibraryExecutionClass::SerializedWrite)
            .in_scope(|| {
                tracing::warn!("follow-up execution");
            });
    });
    let captured = std::fs::read_to_string(output.path())?;
    let event = captured
        .lines()
        .find(|line| line.contains("follow-up execution"))
        .ok_or_else(|| std::io::Error::other("execution warning missing"))?;
    assert_eq!(event.matches("supervisor.batch").count(), 1, "{event}");
    Ok(())
}

#[test]
fn queued_work_retains_request_context_after_admission_scope_ends() -> std::io::Result<()> {
    use tracing_subscriber::{layer::SubscriberExt, registry::LookupSpan};
    #[derive(Clone)]
    struct CausalLinks(Arc<Mutex<Vec<(String, String)>>>);
    impl<S> tracing_subscriber::Layer<S> for CausalLinks
    where
        S: tracing::Subscriber + for<'a> LookupSpan<'a>,
    {
        fn on_follows_from(
            &self,
            span: &tracing::span::Id,
            follows: &tracing::span::Id,
            context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let (Some(span), Some(follows), Ok(mut links)) =
                (context.span(span), context.span(follows), self.0.lock())
            else {
                panic!("causal link requires live spans and an available capture lock");
            };
            links.push((span.name().to_owned(), follows.name().to_owned()));
        }
    }
    // Keep a second dispatcher registered while capturing. With a single live dispatcher,
    // tracing-core computes a new callsite's interest from the registering thread's default, so
    // a callsite first hit by a concurrent test without a subscriber stays disabled here.
    let _second_dispatcher = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let links = CausalLinks(Arc::default());
    let output = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::registry().with(links.clone()).with(
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(Mutex::new(output.reopen()?)),
    );
    tracing::subscriber::with_default(subscriber, || {
        let (scheduler, _interactive, _write, _maintenance) = LibraryScheduler::new();
        {
            let _request =
                tracing::info_span!("test.request", request_id = "retained-request").entered();
            assert!(scheduler.enqueue_reconcile(
                engine::library_runtime::ReconcileRequest::refresh_and_sources(
                    SourceRefreshRequest::full_scan(),
                ),
            ));
        }
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_some()
        );
        scheduler
            .work_span(LibraryExecutionClass::Maintenance)
            .in_scope(|| {
                tracing::warn!("correlated execution failure");
            });
    });
    let captured = std::fs::read_to_string(output.path())?;
    let failure = captured
        .lines()
        .find(|line| line.contains("correlated execution failure"))
        .ok_or_else(|| std::io::Error::other("execution warning missing"))?;
    assert!(
        links
            .0
            .lock()
            .map_err(|_| std::io::Error::other("causal links lock poisoned"))?
            .contains(&("supervisor.batch".to_owned(), "test.request".to_owned(),))
    );
    assert!(failure.contains("batch_id"), "{failure}");
    Ok(())
}

#[test]
fn source_progress_ignores_older_completion_and_preserves_pending_work() {
    let (scheduler, _, _, _) = LibraryScheduler::new();
    let first = scheduler.begin_source_check();
    let second = scheduler.begin_source_check();
    scheduler.finish_source_check(first, SourceCheckOutcome::Completed);
    assert!(scheduler.source_check_progress().running);
    let _ = scheduler.enqueue_reconcile_sources(SourceRefreshRequest::full_scan());
    scheduler.finish_source_check(second, SourceCheckOutcome::Failed);
    let progress = scheduler.source_check_progress();
    assert!(!progress.running);
    assert!(progress.pending);
    assert_eq!(progress.last_outcome, Some(SourceCheckOutcome::Failed));
    assert_eq!(progress.operation_id, second);
}

#[test]
fn pause_retains_automatic_scope_and_manual_checks_still_run() {
    let (scheduler, _, _, _) = LibraryScheduler::new();
    scheduler.set_automatic_paused(true);
    let first = std::path::PathBuf::from("/harness/skills/one");
    let second = std::path::PathBuf::from("/harness/skills/two");
    let _ = scheduler.enqueue_automatic_observation(
        false,
        Some(SourceRefreshRequest::dirty_roots([first.clone()])),
        Some(ActivityScanRequest::full_scan()),
    );
    let _ = scheduler.enqueue_automatic_observation(
        false,
        Some(SourceRefreshRequest::dirty_roots([second.clone()])),
        None,
    );
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
    let _ = scheduler.enqueue_reconcile_sources(SourceRefreshRequest::full_scan());
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::Maintenance(
            BackgroundLibraryMaintenance::Reconcile(request),
        )) if request.sources.as_ref().is_some_and(|sources| sources.full_scan)
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
    scheduler.set_automatic_paused(false);
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::Maintenance(
            BackgroundLibraryMaintenance::Reconcile(request),
        )) if request
            .sources
            .as_ref()
            .is_some_and(|sources| sources.dirty_roots == vec![first, second])
    ));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::Maintenance(
            BackgroundLibraryMaintenance::Activity(_)
        ))
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
}

#[test]
fn prompt_and_context_reads_share_the_bounded_content_lane() {
    let (scheduler, wake_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    assert!(scheduler.enqueue_prompt_command(
        1,
        PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "")),
    ));
    assert!(scheduler.enqueue_context_command(
        1,
        ContextCommand::ReadCollections(engine::content::ContentPageRequest::new(0, 10, "",)),
    ));
    assert_eq!(wake_receiver.try_recv(), Ok(()));
    assert_eq!(
        wake_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::ContentRead(
            ContentReadRequest::Prompt { .. }
        ))
    ));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::ContentRead(
            ContentReadRequest::Context { .. }
        ))
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
            .is_none()
    );
}

fn prompt_page(subscriber: SubscriberId, offset: usize, query: &str) -> ContentReadRequest {
    ContentReadRequest::Prompt {
        subscriber,
        command: PromptCommand::ReadPage(engine::content::ContentPageRequest::new(
            offset, 10, query,
        )),
    }
}
fn collections(subscriber: SubscriberId, offset: usize, query: &str) -> ContentReadRequest {
    ContentReadRequest::Context {
        subscriber,
        command: ContextCommand::ReadCollections(engine::content::ContentPageRequest::new(
            offset, 10, query,
        )),
    }
}
fn documents(collection: &str, query: &str) -> ContentReadRequest {
    ContentReadRequest::Context {
        subscriber: 9,
        command: ContextCommand::ReadDocuments(engine::contexts::ContextDocumentPageRequest::new(
            collection, 0, 10, query,
        )),
    }
}

#[test]
fn newer_content_queries_supersede_only_matching_subscriber_pages() {
    let prompt_detail = ContentReadRequest::Prompt {
        subscriber: 7,
        command: PromptCommand::Read {
            id: test_id::<domain::identifiers::PromptId>("detail"),
        },
    };
    let context_detail = ContentReadRequest::Context {
        subscriber: 7,
        command: ContextCommand::ReadDocument {
            id: "document".to_owned(),
        },
    };

    let cases = [
        (
            "newer prompt query",
            prompt_page(7, 0, "first"),
            prompt_page(7, 0, "latest"),
            true,
        ),
        (
            "other subscriber",
            prompt_page(8, 0, "other"),
            prompt_page(7, 0, "latest"),
            false,
        ),
        (
            "prompt detail read",
            prompt_detail,
            prompt_page(7, 0, "latest"),
            false,
        ),
        (
            "new first page",
            prompt_page(10, 10, "query"),
            prompt_page(10, 0, "query"),
            true,
        ),
        (
            "same query next page",
            collections(9, 0, "query"),
            collections(9, 10, "query"),
            false,
        ),
        (
            "newer collection query",
            collections(7, 0, "first"),
            collections(7, 0, "latest"),
            true,
        ),
        (
            "context detail read",
            context_detail,
            collections(7, 0, "latest"),
            false,
        ),
        (
            "prompt and context lanes",
            prompt_page(7, 0, "first"),
            collections(7, 0, "latest"),
            false,
        ),
        (
            "same document collection",
            documents("collection-a", "first"),
            documents("collection-a", "latest"),
            true,
        ),
        (
            "other document collection",
            documents("collection-b", "first"),
            documents("collection-a", "latest"),
            false,
        ),
    ];
    for (case, queued, newer, superseded) in cases {
        assert_eq!(queued.superseded_by(&newer), superseded, "{case}");
    }
}

#[test]
fn removing_a_subscriber_purges_only_its_queued_content_reads() {
    let (scheduler, _wake_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();

    assert!(scheduler.enqueue_prompt_command(
        13,
        PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "queued")),
    ));
    assert!(scheduler.enqueue_context_command(
        13,
        ContextCommand::ReadDocument {
            id: "detail".to_owned(),
        },
    ));
    assert!(scheduler.enqueue_prompt_command(
        14,
        PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "other")),
    ));

    scheduler.remove_content_reads_for_subscriber(13);

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::ContentRead(ContentReadRequest::Prompt {
            subscriber: 14,
            command: PromptCommand::ReadPage(request),
            ..
        })) if request.query == "other"
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
            .is_none()
    );
}

#[test]
fn replacement_query_is_admitted_when_the_content_lane_is_full() {
    let (scheduler, _wake_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    assert!(scheduler.enqueue_prompt_command(
        12,
        PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "old")),
    ));
    for index in 1..MAX_PENDING_CONTENT_READS {
        assert!(scheduler.enqueue_prompt_command(
            12,
            PromptCommand::Read {
                id: test_id::<domain::identifiers::PromptId>(format!("detail-{index}")),
            },
        ));
    }

    assert!(scheduler.enqueue_prompt_command(
        12,
        PromptCommand::ReadPage(engine::content::ContentPageRequest::new(0, 10, "latest")),
    ));
    let mut pages = Vec::new();
    while let Some(work) = scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead) {
        if let ScheduledLibraryWork::ContentRead(ContentReadRequest::Prompt {
            command: PromptCommand::ReadPage(request),
            ..
        }) = work
        {
            pages.push(request.query);
        }
    }
    assert_eq!(pages, ["latest"]);
}

#[test]
fn full_reconciliation_subsumes_queued_resource_requests() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_harness_reconciliation_request(
        HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
            "changed"
        ))
    ));
    assert!(scheduler.enqueue_all_harness_reconciliation());
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::HarnessReconciliation(request))
            if request.subsumes(&HarnessReconciliationRequest::all_active())
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
}

#[test]
fn selected_resources_are_bounded_to_the_selection_and_not_conflated() -> TestResult {
    let first = test_id::<domain::identifiers::ResourceId>("a");
    let second = test_id::<domain::identifiers::ResourceId>("b");
    assert!(HarnessReconciliationRequest::resources(Vec::new()).is_none());
    let request =
        HarnessReconciliationRequest::resources(vec![second.clone(), first.clone(), first.clone()])
            .ok_or("selected resources missing")?;
    assert_eq!(
        request.scope,
        HarnessReconciliationScope::SelectedResources(vec![first.clone(), second.clone()].into())
    );
    assert!(request.pending_resource_ids.is_empty());
    let continued = request
        .next_resource(first.clone())
        .ok_or("second resource missing")?;
    assert_eq!(continued.after_resource_id, Some(first));
    let different = HarnessReconciliationRequest::resources(vec![test_id::<
        domain::identifiers::ResourceId,
    >("c")])
    .ok_or("selection missing")?;
    assert!(!request.subsumes(&different));
    assert!(HarnessReconciliationRequest::all_active().subsumes(&request));
    let mut merged = request.clone();
    assert!(merged.merge_selected_resources(&different));
    assert!(merged.merge_selected_resources(&request));
    assert_eq!(
        merged.scope,
        HarnessReconciliationScope::SelectedResources(
            vec![
                test_id::<domain::identifiers::ResourceId>("a"),
                second,
                test_id::<domain::identifiers::ResourceId>("c")
            ]
            .into()
        )
    );
    let mut continued = continued;
    assert!(!continued.merge_selected_resources(&request));
    Ok(())
}

#[test]
fn selected_reconciliation_subsumes_single_resource_in_either_admission_order() -> TestResult {
    let selected = HarnessReconciliationRequest::resources(vec![
        test_id::<domain::identifiers::ResourceId>("a"),
        test_id::<domain::identifiers::ResourceId>("b"),
    ])
    .ok_or("selection missing")?;
    let single =
        HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>("a"));
    assert!(selected.subsumes(&single));
    assert!(!single.subsumes(&selected));
    assert!(
        !selected.subsumes(&HarnessReconciliationRequest::resource(test_id::<
            domain::identifiers::ResourceId,
        >("outside")))
    );
    let continued = selected
        .next_resource(test_id::<domain::identifiers::ResourceId>("a"))
        .ok_or("continuation missing")?;
    assert!(!continued.subsumes(&single));
    for requests in [
        [selected.clone(), single.clone()],
        [single, selected.clone()],
    ] {
        let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
        for request in requests {
            assert!(scheduler.enqueue_harness_reconciliation_request(request));
        }
        assert!(
            matches!(scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
            Some(ScheduledLibraryWork::HarnessReconciliation(request)) if request.scope == selected.scope)
        );
        assert!(
            scheduler
                .take_next_scheduled(LibraryExecutionClass::Maintenance)
                .is_none()
        );
    }
    Ok(())
}

#[test]
fn fresh_full_reconciliation_replaces_stale_inflight_continuation() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_all_harness_reconciliation());
    let Some(ScheduledLibraryWork::HarnessReconciliation(mut running)) =
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
    else {
        panic!("expected reconciliation");
    };
    // An invalidation during execution must survive, but the superseded scan
    // must not continue alongside its replacement.
    assert!(scheduler.enqueue_all_harness_reconciliation());
    running.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>(
        "already-visited",
    ));
    assert!(scheduler.enqueue_harness_reconciliation_request(running));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::HarnessReconciliation(request))
            if request.subsumes(&HarnessReconciliationRequest::all_active())
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
}

#[test]
fn replacement_full_scan_rejects_late_write_continuation() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_all_harness_reconciliation());
    let Some(ScheduledLibraryWork::HarnessReconciliation(mut old)) =
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
    else {
        panic!("expected original reconciliation");
    };
    old.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>("visited"));
    assert!(scheduler.enqueue_all_harness_reconciliation());
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some()
    );
    assert!(scheduler.enqueue_harness_reconciliation_request(old));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
    assert!(scheduler.enqueue_harness_reconciliation_request(
        HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
            "visited"
        ))
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some()
    );
}

#[test]
fn continued_full_scan_preserves_changes_to_already_visited_resources() {
    let (scheduler, _read, _write, _maintenance) = LibraryScheduler::new();
    assert!(scheduler.enqueue_all_harness_reconciliation());
    let Some(ScheduledLibraryWork::HarnessReconciliation(mut running)) =
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance)
    else {
        panic!("expected reconciliation");
    };
    running.after_resource_id = Some(test_id::<domain::identifiers::ResourceId>("visited"));
    assert!(scheduler.enqueue_harness_reconciliation_request(running));
    let changed = HarnessReconciliationRequest::resource(
        test_id::<domain::identifiers::ResourceId>("visited"),
    );
    assert!(scheduler.enqueue_harness_reconciliation_request(changed.clone()));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_some()
    );
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::HarnessReconciliation(actual)) if actual.subsumes(&changed)
    ));
}

#[test]
fn harness_reconciliation_requests_are_deduplicated() {
    let (scheduler, _interactive_receiver, _write_receiver, wake_receiver) =
        LibraryScheduler::new();
    let request = HarnessReconciliationRequest::harness(domain::harness::HarnessId::Codex);

    assert!(scheduler.enqueue_harness_reconciliation_request(request.clone()));
    assert!(scheduler.enqueue_harness_reconciliation_request(request.clone()));
    assert_eq!(wake_receiver.try_recv(), Ok(()));
    assert_eq!(
        wake_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance),
        Some(ScheduledLibraryWork::HarnessReconciliation(actual)) if actual.subsumes(&request)
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
}

#[test]
fn resource_prompt_and_context_mutations_share_one_fifo_lane() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    let (library_sender, _library_receiver) = async_channel::bounded(1);
    let (prompt_sender, _prompt_receiver) = engine::responder::channel();
    let (context_sender, _context_receiver) = engine::responder::channel();
    assert!(scheduler.enqueue_mutation(MutationRequest::Library {
        mutation: LibraryMutation::ExportPortablePackage {
            destination: "library".into(),
        },
        result_sender: library_sender,
        journal_id: None,
    }));
    assert!(scheduler.enqueue_mutation(MutationRequest::Prompt {
        mutation: PromptMutation::Create {
            input: domain::inputs::CreatePromptInput {
                name: "Prompt".into(),
                description: String::new(),
                content: "Body".into(),
                content_format: domain::prompt_context::ContentFormat::Markdown,
            },
        },
        actor: Actor::app(),
        result_sender: prompt_sender,
    }));
    assert!(scheduler.enqueue_mutation(MutationRequest::Context {
        mutation: ContextMutation::CreateCollection {
            title: "Context".into(),
            description: String::new(),
            project_id: None,
        },
        actor: Actor::app(),
        result_sender: context_sender,
    }));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::SerializedWrite(
            SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
        ))
    ));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::SerializedWrite(
            SerializedLibraryWrite::Mutation(MutationRequest::Prompt { .. })
        ))
    ));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::SerializedWrite(
            SerializedLibraryWrite::Mutation(MutationRequest::Context { .. })
        ))
    ));
}

#[test]
fn user_writes_overtake_queued_automatic_mutations() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    let automatic = LibraryMutation::ExportPortablePackage {
        destination: "automatic".into(),
    };
    assert!(scheduler.enqueue_automatic_harness_mutation(
        automatic,
        HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
            "resource"
        )),
        "target".to_owned(),
    ));
    let (result_sender, _result_receiver) = async_channel::bounded(1);
    assert!(scheduler.enqueue_mutation(MutationRequest::Library {
        mutation: LibraryMutation::ExportPortablePackage {
            destination: "user".into(),
        },
        result_sender,
        journal_id: None,
    }));

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::SerializedWrite(
            SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
        ))
    ));
    let Some(ScheduledLibraryWork::AutomaticHarnessMutation(request)) =
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite)
    else {
        panic!("automatic Harness mutation was not retained");
    };
    assert_eq!(request.target_id, "target");
}

#[test]
fn automatic_mutation_is_served_during_continuously_replenished_primary_writes() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    assert!(scheduler.enqueue_automatic_harness_mutation(
        LibraryMutation::ExportPortablePackage {
            destination: "automatic".into(),
        },
        HarnessReconciliationRequest::resource(test_id::<domain::identifiers::ResourceId>(
            "resource"
        )),
        "target".to_owned(),
    ));
    let (result_sender, _result_receiver) = async_channel::bounded(16);
    for index in 0..pending::MAX_CONSECUTIVE_PRIMARY_TURNS {
        assert!(scheduler.enqueue_mutation(MutationRequest::Library {
            mutation: LibraryMutation::ExportPortablePackage {
                destination: format!("primary-{index}").into(),
            },
            result_sender: result_sender.clone(),
            journal_id: None,
        }));
    }

    for index in 0..pending::MAX_CONSECUTIVE_PRIMARY_TURNS {
        assert!(matches!(
            scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
            Some(ScheduledLibraryWork::SerializedWrite(
                SerializedLibraryWrite::Mutation(MutationRequest::Library { .. })
            ))
        ));
        assert!(scheduler.enqueue_mutation(MutationRequest::Library {
            mutation: LibraryMutation::ExportPortablePackage {
                destination: format!("replacement-{index}").into(),
            },
            result_sender: result_sender.clone(),
            journal_id: None,
        }));
    }

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::SerializedWrite),
        Some(ScheduledLibraryWork::AutomaticHarnessMutation(_))
    ));
}

#[test]
fn refresh_reconcile_and_page_admission_use_independent_lanes() {
    let (scheduler, page_receiver, write_receiver, wake_receiver) = LibraryScheduler::new();
    let first_page = ResourcePageRequest::new(0, 10, "first", None);
    let latest_page = ResourcePageRequest::new(10, 10, "latest", None);

    assert!(scheduler.enqueue_page(first_page.clone()));
    assert!(scheduler.enqueue_page(latest_page.clone()));
    assert!(
        scheduler.enqueue_reconcile(engine::library_runtime::ReconcileRequest {
            refresh: false,
            sources: None,
            plugins: false,
        })
    );
    assert!(scheduler.enqueue_reconcile(
        engine::library_runtime::ReconcileRequest::refresh_and_sources(
            SourceRefreshRequest::full_scan(),
        ),
    ));

    assert_eq!(wake_receiver.try_recv(), Ok(()));
    assert_eq!(
        wake_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert_eq!(page_receiver.try_recv(), Ok(()));
    assert_eq!(
        page_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert_eq!(
        write_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );

    match scheduler.take_next_scheduled(LibraryExecutionClass::Maintenance) {
        Some(ScheduledLibraryWork::Maintenance(BackgroundLibraryMaintenance::Reconcile(
            reconcile,
        ))) => {
            assert!(reconcile.refresh);
            assert!(reconcile.sources.is_some());
        }
        Some(_) => panic!("unexpected work was admitted before reconcile"),
        None => panic!("reconcile work was not admitted"),
    }
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::Maintenance)
            .is_none()
    );
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(page)))
            if page == first_page
    ));
    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(page)))
            if page == latest_page
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
            .is_none()
    );
}

#[test]
fn page_admission_does_not_enter_the_serialized_observation_lane() {
    let (scheduler, page_receiver, write_receiver, wake_receiver) = LibraryScheduler::new();
    let page = ResourcePageRequest::new(0, 10, "first", None);

    assert!(scheduler.enqueue_page(page.clone()));
    assert!(
        scheduler.enqueue_reconcile_sources(SourceRefreshRequest::dirty_roots([
            "/library/.cursor".into()
        ]),)
    );

    assert_eq!(wake_receiver.try_recv(), Ok(()));
    assert_eq!(
        wake_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert_eq!(page_receiver.try_recv(), Ok(()));
    assert_eq!(
        page_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );
    assert_eq!(
        write_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(actual)))
            if actual == page
    ));
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Reconcile(reconcile))
            if !reconcile.refresh && reconcile.sources.is_some()
    ));
    assert!(scheduler.take_next_maintenance().is_none());
}

#[test]
fn closed_wake_signal_reports_teardown_without_draining_admitted_work() {
    let (scheduler, page_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    drop(page_receiver);

    let request = ResourcePageRequest::new(0, 10, "teardown", None);
    assert!(!scheduler.enqueue_page(request.clone()));

    assert!(matches!(
        scheduler.take_next_scheduled(LibraryExecutionClass::InteractiveRead),
        Some(ScheduledLibraryWork::InteractiveRead(InteractiveLibraryRead::Page(actual)))
            if actual == request
    ));
    assert!(
        scheduler
            .take_next_scheduled(LibraryExecutionClass::InteractiveRead)
            .is_none()
    );
}

#[test]
fn initial_observation_is_state_owned_and_admitted_once_after_indexing() {
    let (scheduler, _read_receiver, _write_receiver, wake_receiver) = LibraryScheduler::new();
    assert_eq!(
        scheduler.initial_observation_state(),
        InitialObservationState::Pending
    );
    assert!(!scheduler.admit_initial_observation(false));
    assert_eq!(
        wake_receiver.try_recv(),
        Err(async_channel::TryRecvError::Empty)
    );

    scheduler.mark_initial_indexed_ready();
    assert_eq!(
        scheduler.initial_observation_state(),
        InitialObservationState::IndexedReady
    );
    assert!(scheduler.admit_initial_observation(false));
    assert_eq!(wake_receiver.try_recv(), Ok(()));
    assert_eq!(
        scheduler.initial_observation_state(),
        InitialObservationState::Complete
    );
    assert!(!scheduler.admit_initial_observation(false));
    assert!(scheduler.take_next_maintenance().is_none());
    assert!(scheduler.admit_initial_background_work());
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
    ));
    assert!(!scheduler.admit_initial_background_work());
}

#[test]
fn usage_history_is_settled_only_after_the_startup_scan_with_nothing_waiting() {
    let (scheduler, _reads, _writes, _maintenance) = LibraryScheduler::new();
    assert!(!scheduler.usage_history_settled(), "nothing read yet");

    // A watcher pass can run before the startup scan is even queued.
    let _ = scheduler.enqueue_automatic_observation(
        false,
        None,
        Some(ActivityScanRequest::dirty_harnesses([
            domain::harness::HarnessId::ClaudeCode,
        ])),
    );
    scheduler.mark_initial_indexed_ready();
    assert!(scheduler.admit_initial_observation(false));
    assert!(scheduler.take_next_maintenance().is_some());
    assert!(
        !scheduler.usage_history_settled(),
        "the startup scan hasn't been queued"
    );

    assert!(scheduler.admit_initial_background_work());
    assert!(!scheduler.usage_history_settled(), "the startup scan waits");
    assert!(scheduler.take_next_maintenance().is_some());
    assert!(scheduler.usage_history_settled(), "nothing waits after it");

    // A follow-up over sources still to read keeps it unsettled until it runs.
    let _ = scheduler.enqueue_automatic_observation(
        false,
        None,
        Some(ActivityScanRequest::full_scan()),
    );
    assert!(!scheduler.usage_history_settled());
}

#[test]
fn background_work_asked_for_before_the_initial_observation_runs_with_it() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    assert!(!scheduler.admit_initial_background_work());
    assert!(scheduler.take_next_maintenance().is_none());

    scheduler.mark_initial_indexed_ready();
    assert!(scheduler.admit_initial_observation(false));
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
    ));
    assert!(!scheduler.admit_initial_background_work());
    assert!(scheduler.take_next_maintenance().is_none());
}

#[test]
fn initial_observation_keeps_source_and_usage_work_in_separate_lanes() {
    let (scheduler, _read_receiver, _write_receiver, _maintenance_receiver) =
        LibraryScheduler::new();
    scheduler.mark_initial_indexed_ready();
    assert!(scheduler.admit_initial_observation(true));
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Reconcile(request))
            if request.sources.as_ref().is_some_and(|sources| sources.full_scan)
    ));
    assert!(scheduler.take_next_maintenance().is_none());
    assert!(scheduler.admit_initial_background_work());
    assert!(matches!(
        scheduler.take_next_maintenance(),
        Some(BackgroundLibraryMaintenance::Activity(request)) if request.is_full_scan()
    ));
}
