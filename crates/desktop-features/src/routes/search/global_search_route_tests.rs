use engine::{
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::ResourcePageRequest,
};

fn resource_target(id: &str) -> super::GlobalSearchTarget {
    super::GlobalSearchTarget::LibraryResource(desktop_app::test_id(id))
}

fn prompt_target(id: &str) -> super::GlobalSearchTarget {
    super::GlobalSearchTarget::Prompt(
        domain::identifiers::PromptId::try_new(id).unwrap_or_else(|error| panic!("{error}")),
    )
}

fn targets(route: &super::GlobalSearchRoute) -> Vec<super::GlobalSearchTarget> {
    route
        .results()
        .iter()
        .map(|entry| entry.target.clone())
        .collect()
}

fn type_query(
    route: &gpui::Entity<super::GlobalSearchRoute>,
    query: &str,
    cx: &mut gpui::VisualTestContext,
) {
    cx.update(|window, cx| {
        let command = route.update(cx, |route, cx| route.command(window, cx));
        command.update(cx, |state, cx| {
            state.set_query(query.to_owned(), window, cx);
        });
        route.update(cx, super::GlobalSearchRoute::query_changed);
    });
}

#[gpui::test]
fn search_answers_for_a_changed_query_are_not_shown(cx: &mut gpui::TestAppContext) {
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    for name in ["Alpha one", "Alpha two"] {
        library
            .create_skill(name, "# Skill")
            .unwrap_or_else(|error| panic!("skill: {error}"));
    }
    library
        .create_prompt("Alpha prompt", "Prompt")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    let (shell, cx) = open_library(cx, &library);
    shell.update_in(cx, |shell, window, cx| shell.open_global_search(window, cx));
    settle_library(cx);
    let (route, controller) = shell.read_with(cx, |shell, _| {
        (shell.global_search_route.clone(), shell.library.clone())
    });
    // Both sources are asked for "Alpha", and the query changes before either answers.
    type_query(&route, "Alpha", cx);
    controller.update(cx, |controller, cx| {
        controller.request_global_search_page(cx);
    });
    type_query(&route, "Alpha two", cx);
    settle_library(cx);
    let names = |cx: &mut gpui::VisualTestContext| {
        route.read_with(cx, |route, _| {
            route
                .results()
                .iter()
                .map(|entry| entry.name.to_string())
                .collect::<Vec<_>>()
        })
    };
    assert!(
        names(cx).is_empty(),
        "the old query's answers showed: {:?}",
        names(cx)
    );
    assert!(route.read_with(cx, super::GlobalSearchRoute::searching));

    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    settle_library(cx);
    assert_eq!(names(cx), ["Alpha two"]);
    assert!(!route.read_with(cx, super::GlobalSearchRoute::searching));
}

fn search_alpha_with_faults<'a>(
    cx: &'a mut gpui::TestAppContext,
    library: &crate::test_harness::TempLibrary,
    faults: &[desktop_app::verify_faults::ReadFault],
) -> (
    gpui::Entity<super::GlobalSearchRoute>,
    &'a mut gpui::VisualTestContext,
) {
    use crate::test_harness::{open_library, settle_library};
    let (shell, cx) = open_library(cx, library);
    shell.update_in(cx, |shell, window, cx| shell.open_global_search(window, cx));
    settle_library(cx);
    let route = shell.read_with(cx, |shell, _| shell.global_search_route.clone());
    cx.update(|_, cx| desktop_app::verify_faults::VerifyFaults::install(cx, faults));
    type_query(&route, "Alpha", cx);
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    settle_library(cx);
    (route, cx)
}

fn alpha_library() -> crate::test_harness::TempLibrary {
    let library =
        crate::test_harness::TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_skill("Alpha skill", "# Skill")
        .unwrap_or_else(|error| panic!("skill: {error}"));
    library
        .create_prompt("Alpha prompt", "Prompt")
        .unwrap_or_else(|error| panic!("prompt: {error}"));
    library
}

fn source_failures(
    route: &gpui::Entity<super::GlobalSearchRoute>,
    cx: &gpui::VisualTestContext,
) -> (Option<String>, Option<String>) {
    route.read_with(cx, |route, _| {
        (
            route.resource_failure().map(ToString::to_string),
            route.prompt_failure().map(ToString::to_string),
        )
    })
}

#[gpui::test]
fn busy_search_sources_are_asked_again_quietly_until_they_answer(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
    use engine::commands::OperationKind;
    let library = alpha_library();
    let (route, cx) = search_alpha_with_faults(
        cx,
        &library,
        &[
            ReadFault::new(OperationKind::ReadResourcePage, FaultAnswer::Busy).times(2),
            ReadFault::content(ContentRead::PromptPage, FaultAnswer::Busy).times(2),
        ],
    );
    assert_eq!(
        source_failures(&route, cx),
        (None, None),
        "the first busy answer"
    );
    for pause in &crate::busy_backoff::BUSY_BACKOFF[..2] {
        cx.executor().advance_clock(*pause);
        crate::test_harness::settle_library(cx);
        assert_eq!(source_failures(&route, cx), (None, None), "after {pause:?}");
    }
    let names = route.read_with(cx, |route, _| {
        route
            .results()
            .iter()
            .map(|entry| entry.name.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["Alpha skill", "Alpha prompt"]);
    assert!(!route.read_with(cx, super::GlobalSearchRoute::searching));
}

#[gpui::test]
fn search_sources_busy_past_every_retry_fail_in_plain_words(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{ContentRead, FaultAnswer, ReadFault};
    use engine::commands::OperationKind;
    let library = alpha_library();
    let (route, cx) = search_alpha_with_faults(
        cx,
        &library,
        &[
            ReadFault::new(OperationKind::ReadResourcePage, FaultAnswer::Busy),
            ReadFault::content(ContentRead::PromptPage, FaultAnswer::Busy),
        ],
    );
    let (last, pauses) = crate::busy_backoff::BUSY_BACKOFF
        .split_last()
        .unwrap_or_else(|| panic!("the backoff has pauses"));
    for pause in pauses {
        cx.executor().advance_clock(*pause);
        crate::test_harness::settle_library(cx);
        assert_eq!(source_failures(&route, cx), (None, None), "after {pause:?}");
    }
    cx.executor().advance_clock(*last);
    crate::test_harness::settle_library(cx);
    assert_eq!(
        source_failures(&route, cx),
        (
            Some(super::RESOURCE_SEARCH_FAILED.to_owned()),
            Some(super::PROMPT_SEARCH_FAILED.to_owned())
        )
    );
    assert!(!route.read_with(cx, super::GlobalSearchRoute::searching));
}

#[test]
fn a_source_answers_under_its_own_key_in_one_state() {
    use desktop_app::library_queries::LibraryQueryStore;
    let key = |query: &str| {
        LibraryQueryStore::prompt_key(&engine::content::ContentPageRequest::new(0, 10, query))
    };
    let mut source = super::Source::<engine::prompts::PromptPage>::default();
    assert!(!source.answered_by(&key("old")));
    source.ask(key("new"), None);
    assert!(source.is_loading() && source.failure().is_none());
    assert!(!source.answered_by(&key("old")));
    assert!(source.answered_by(&key("new")));
    source.fail("busy".into());
    assert!(!source.is_loading() && source.failure().is_some());
    source.ask(key("new"), None);
    assert!(
        source.failure().is_none(),
        "asking again forgets the failure"
    );
}

#[gpui::test]
fn empty_query_suggestions_do_not_present_as_searching(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        route.resources.status = super::SourceStatus::Loading;
        route.prompts.status = super::SourceStatus::Loading;
        assert!(!route.searching(cx));
        route.accept_page(resource_page("cached-suggestion"));
        assert!(!route.searching(cx));
    });
}

#[gpui::test]
fn a_typed_query_searches_until_both_sources_settle_and_a_cleared_query_does_not(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| route.open(cx));
    type_query(&route, "query", cx);
    // Waiting out the debounce already presents as searching, so no empty result shows.
    route.read_with(cx, |route, cx| assert!(route.searching(cx)));
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    cx.executor().run_until_parked();
    route.update(cx, |route, cx| {
        assert!(!route.searching(cx), "no source was asked");
        route.resources.status = super::SourceStatus::Loading;
        route.prompts.status = super::SourceStatus::Loading;
        assert!(route.searching(cx));
        route.accept_page(resource_page("cached"));
        assert!(route.searching(cx), "Prompt search is still pending");
        route.prompts.status = super::SourceStatus::Ready;
        assert!(!route.searching(cx));
        assert_eq!(route.result_count(), Some(1));
    });
    type_query(&route, "", cx);
    route.update(cx, |route, cx| {
        route.resources.status = super::SourceStatus::Loading;
        assert!(!route.searching(cx));
    });
}

#[gpui::test]
fn return_opens_a_late_result_only_for_the_query_it_was_pressed_on(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    let opened = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let _events = cx.update({
        let opened = opened.clone();
        |_, cx| {
            cx.subscribe(&route, move |_, event, _| {
                if let super::GlobalSearchRouteEvent::OpenTarget(target) = event {
                    opened.borrow_mut().push(target.clone());
                }
            })
        }
    });
    let answer = |id: &str, cx: &mut gpui::VisualTestContext| {
        cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
        cx.run_until_parked();
        route.update(cx, |route, cx| {
            route.accept_page(resource_page(id));
            route.open_pending(cx);
        });
    };
    route.update(cx, |route, cx| route.open(cx));

    type_query(&route, "rev", cx);
    assert!(route.update(cx, |route, cx| route.confirm_before_results(cx)));
    type_query(&route, "review-old", cx);
    answer("review-old", cx);
    assert!(opened.borrow().is_empty());

    type_query(&route, "deploy", cx);
    assert!(route.update(cx, |route, cx| route.confirm_before_results(cx)));
    answer("deploy", cx);
    assert_eq!(*opened.borrow(), [resource_target("deploy")]);
}

fn resource_page(id: &str) -> engine::read_models::ResourcePage {
    use desktop_app::resource_test_support::{test_list_entry, test_resource_page};
    let request = ResourcePageRequest::new(0, 128, "", None);
    test_resource_page(
        &request,
        vec![engine::read_models::ResourceListEntry {
            name: format!("Resource {id}"),
            ..test_list_entry(id)
        }],
    )
}

fn prompt_page(id: &str) -> engine::prompts::PromptPage {
    let Ok(id) = domain::identifiers::PromptId::try_new(id) else {
        panic!("Invalid test Prompt ID");
    };
    engine::prompts::PromptPage {
        offset: 0,
        limit: 128,
        query: String::new(),
        total_count: 1,
        entries: vec![domain::prompt_context::PromptSummary {
            id: id.clone(),
            name: format!("Prompt {}", id.as_str()),
            slug: format!("prompt-{}", id.as_str()),
            description: String::new(),
            content_format: domain::prompt_context::ContentFormat::Markdown,
            digest: String::new(),
            updated_at: String::new(),
        }],
    }
}

fn new_route(cx: &mut gpui::VisualTestContext) -> gpui::Entity<super::GlobalSearchRoute> {
    use super::GlobalSearchRoute;
    use gpui::AppContext as _;

    cx.update(|_, cx| {
        crate::verify::mount::init(cx);
        cx.new(|_| GlobalSearchRoute::default())
    })
}

#[gpui::test]
fn healthy_resource_results_remain_available_while_prompt_search_is_pending_or_failed(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        route.accept_page(resource_page("resource"));
        route.prompts.status = super::SourceStatus::Loading;

        assert_eq!(route.result_count(), Some(1));
        assert_eq!(
            targets(route),
            [resource_target("resource")],
            "Prompt search is still pending, but the completed Resource source is usable"
        );

        route.prompts.fail("Prompt search failed".into());
        assert_eq!(
            targets(route),
            [resource_target("resource")],
            "a Prompt failure leaves the healthy Resource source usable"
        );
    });
}

#[gpui::test]
fn healthy_prompt_results_survive_resource_failure_and_resources_list_first(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        route.set_prompt_page(Some(prompt_page("prompt")));
        route.resources.status = super::SourceStatus::Loading;

        assert_eq!(
            targets(route),
            [prompt_target("prompt")],
            "Prompt results are usable while the Resource source is still pending"
        );

        route.resources.fail("Resource search failed".into());
        assert_eq!(
            targets(route),
            [prompt_target("prompt")],
            "a failed Resource source preserves the healthy Prompt source"
        );

        // Resource results arrive ahead of Prompt results. The palette tracks its highlight
        // by position, so a highlighted Prompt at row 0 becomes the Resource at row 0.
        route.accept_page(resource_page("resource"));
        assert_eq!(
            targets(route),
            [resource_target("resource"), prompt_target("prompt")]
        );
        assert_eq!(
            route.entry(0).map(|entry| entry.target.clone()),
            Some(resource_target("resource"))
        );
    });
}

#[gpui::test]
fn query_changes_are_debounced_into_one_search_request(cx: &mut gpui::TestAppContext) {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| route.open(cx));
    let requests = Rc::new(Cell::new(0_usize));
    let _subscription = cx.update(|_, cx| {
        let requests = Rc::clone(&requests);
        cx.subscribe(&route, move |_, event: &GlobalSearchRouteEvent, _| {
            if *event == GlobalSearchRouteEvent::QueryChanged {
                requests.set(requests.get() + 1);
            }
        })
    });
    for query in ["q", "qu", "que"] {
        type_query(&route, query, cx);
        cx.executor().run_until_parked();
    }
    assert_eq!(
        requests.get(),
        1,
        "the first keystroke requests; the rest of the burst waits"
    );
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    cx.executor().run_until_parked();
    assert_eq!(requests.get(), 2, "the settled query requests once more");
}

#[gpui::test]
fn only_a_changed_query_on_an_open_route_requests(cx: &mut gpui::TestAppContext) {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    let cx = cx.add_empty_window();
    let route = new_route(cx);
    let requests = Rc::new(Cell::new(0_usize));
    let _subscription = cx.update(|_, cx| {
        let requests = Rc::clone(&requests);
        cx.subscribe(&route, move |_, _: &GlobalSearchRouteEvent, _| {
            requests.set(requests.get() + 1);
        })
    });
    let settle = |cx: &mut gpui::VisualTestContext| {
        cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
        cx.executor().run_until_parked();
    };

    // A closed palette's query reports nothing.
    type_query(&route, "closed", cx);
    settle(cx);
    assert_eq!(requests.get(), 0);

    // Opening resets to the empty query, so the palette's report of its reset is no change.
    type_query(&route, "", cx);
    route.update(cx, |route, cx| route.open(cx));
    route.update(cx, GlobalSearchRoute::query_changed);
    settle(cx);
    assert_eq!(requests.get(), 0);

    type_query(&route, "skill", cx);
    route.update(cx, GlobalSearchRoute::query_changed);
    settle(cx);
    assert_eq!(
        requests.get(),
        1,
        "a repeated report of one query is one request"
    );

    // Closing drops a request still waiting out the debounce.
    type_query(&route, "skills", cx);
    route.update(cx, |route, _| route.close());
    settle(cx);
    assert_eq!(requests.get(), 1);
}

#[gpui::test]
fn query_change_discards_partial_results_before_new_source_responses(
    cx: &mut gpui::TestAppContext,
) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        route.accept_page(resource_page("old-resource"));
        route.set_prompt_page(Some(prompt_page("old-prompt")));
        route.prompts.fail("old prompt failure".into());
        route.resources.fail("old resource failure".into());
    });

    type_query(&route, "new query", cx);

    route.read_with(cx, |route, _| {
        assert!(route.is_active());
        assert!(route.resources.page.is_none());
        assert!(route.prompts.page.is_none());
        assert!(route.resource_failure().is_none());
        assert!(route.prompt_failure().is_none());
        assert_eq!(route.result_count(), None);
        assert!(route.entry(0).is_none());
    });
}

#[gpui::test]
fn results_carry_their_display_strings_and_targets(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        let mut resources = resource_page("described");
        if let Some(entry) = resources.entries.first_mut() {
            entry.description = "Reviews pull requests".into();
        }
        route.accept_page(resources);
        route.set_prompt_page(Some(prompt_page("prompt")));
        let results = route.results();
        let [resource, prompt] = &results[..] else {
            panic!("one Resource and one Prompt result");
        };
        assert_eq!(resource.target, resource_target("described"));
        assert_eq!(resource.name.as_ref(), "Resource described");
        assert_eq!(resource.detail.as_ref(), "Reviews pull requests");
        assert_eq!(resource.kind, Some(domain::resource::ResourceKind::Skill));
        // Without a description, the detail line names the result's kind.
        assert_eq!(prompt.target, prompt_target("prompt"));
        assert_eq!(prompt.detail.as_ref(), "Prompt");
        assert_eq!(prompt.kind, None);
    });
}

#[test]
fn empty_query_uses_recent_order_and_search_uses_name_order() {
    let query = ResourcePageRequest::new(0, 10, "", None)
        .with_activity_window(ActivityWindow::Days30)
        .with_sort(ResourceSort::LastObservedNewest);
    let search = ResourcePageRequest::new(0, 10, "security", None)
        .with_activity_window(ActivityWindow::Days30)
        .with_sort(ResourceSort::Name);
    assert_eq!(query.sort, ResourceSort::LastObservedNewest);
    assert_eq!(search.sort, ResourceSort::Name);
}

#[gpui::test]
fn failed_prompt_observation_keeps_the_error_without_restarting_the_request(
    cx: &mut gpui::TestAppContext,
) {
    use crate::routes::library::library_route::RESOURCE_PAGE_SIZE;
    use desktop_app::library_queries::LibraryQueryStore;
    use desktop_app::supervisor::ApplicationSupervisor;
    use std::{fs, io::Write as _};
    use tempfile::tempdir;

    let root = tempdir().unwrap_or_else(|error| panic!("temporary library: {error}"));

    let cx = cx.add_empty_window();
    let route = new_route(cx);
    let subscription = cx
        .update(|_, app| {
            ApplicationSupervisor::install_for_test(app);
            let handle = app.global::<ApplicationSupervisor>().handle();
            handle.register_library_blocking(app, root.path())
        })
        .unwrap_or_else(|error| panic!("library registration: {error}"));
    // Corrupt the database after its identity was resolved so the Prompt read fails.
    let mut database = fs::File::create(root.path().join("workspace.db"))
        .unwrap_or_else(|error| panic!("temporary database: {error}"));
    database
        .write_all(b"not a sqlite database")
        .unwrap_or_else(|error| panic!("temporary database contents: {error}"));
    let handle = subscription.request_handle();
    let request = engine::content::ContentPageRequest::new(0, RESOURCE_PAGE_SIZE, "");
    let key = LibraryQueryStore::prompt_key(&request);

    route.update(cx, |route, cx| {
        route.open(cx);
        route.request_prompts(&handle, cx);
    });
    let mailbox = subscription.mailbox();
    let mut terminal = false;
    for _ in 0..32 {
        cx.run_until_parked();
        cx.executor().run_until_parked();
        while let Some(delivery) = mailbox.try_recv() {
            if !delivery.queries.contains(&key) {
                continue;
            }
            route.update(cx, |route, cx| {
                route.receive_query_update(&key, &handle, cx);
            });
            terminal = route.read_with(cx, |route, _| {
                route.prompt_failure().is_some() && !route.prompts.is_loading()
            });
            if terminal {
                break;
            }
        }
        if terminal {
            break;
        }
    }
    assert!(terminal, "failed prompt query did not settle");
    subscription.unregister();
}

#[test]
fn names_that_answer_the_query_rank_first() {
    let rank = |name: &str| super::name_match_rank(name, "rust");
    assert!(rank("rust") < rank("rust-router"));
    assert!(rank("rust-router") < rank("unsafe-rust-checker"));
    assert!(rank("unsafe-rust-checker") < rank("trusty"));
    assert!(rank("trusty") < rank("coding-guidelines"));
    assert_eq!(super::name_match_rank("anything", ""), 0);
}

#[gpui::test]
fn contexts_list_last_and_name_their_kind(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    route.update(cx, |route, cx| {
        route.open(cx);
        let id = domain::identifiers::ContextCollectionId::try_new("work")
            .unwrap_or_else(|error| panic!("{error}"));
        route.contexts.page = Some(std::sync::Arc::new(
            engine::contexts::ContextCollectionPage {
                offset: 0,
                limit: 128,
                query: String::new(),
                total_count: 1,
                entries: vec![domain::prompt_context::ContextCollectionSummary {
                    id: id.clone(),
                    title: "Work".into(),
                    slug: "work".into(),
                    description: String::new(),
                    project_id: None,
                    document_count: 0,
                    file_count: 0,
                    token_count: 0,
                    created_at: String::new(),
                    updated_at: String::new(),
                }],
            },
        ));
        route.accept_page(resource_page("resource"));
        route.set_prompt_page(Some(prompt_page("prompt")));
        let context = super::GlobalSearchTarget::Context(id);
        assert_eq!(
            targets(route),
            [
                resource_target("resource"),
                prompt_target("prompt"),
                context
            ]
        );
        let results = route.results();
        let last = results.last().unwrap_or_else(|| panic!("a Context result"));
        assert_eq!(last.name.as_ref(), "Work");
        assert_eq!(last.detail.as_ref(), "Context");
    });
}

#[gpui::test]
fn search_leaves_out_global_instructions_as_the_library_list_does(cx: &mut gpui::TestAppContext) {
    let cx = cx.add_empty_window();
    let route = new_route(cx);
    let filter = cx.update(|_, cx| route.read(cx).page_request(cx).instruction_filter);
    assert_eq!(
        filter,
        crate::routes::library::library_projection::LIBRARY_RESOURCE_INSTRUCTION_FILTER
    );
}

#[gpui::test]
fn pages_and_settings_are_found_and_open(cx: &mut gpui::TestAppContext) {
    use super::GlobalSearchTarget::{Page, Settings};
    use crate::shell::navigation::SettingsPage;
    use crate::test_harness::{TempLibrary, open_library, settle_library};
    use desktop_app::navigation::Route;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("library: {error}"));
    library
        .create_skill("Usage report", "# Skill")
        .unwrap_or_else(|error| panic!("skill: {error}"));
    let (shell, cx) = open_library(cx, &library);
    let search = |query: &str, cx: &mut gpui::VisualTestContext| {
        shell.update_in(cx, |shell, window, cx| shell.open_global_search(window, cx));
        settle_library(cx);
        let route = shell.read_with(cx, |shell, _| shell.global_search_route.clone());
        type_query(&route, query, cx);
        assert!(
            route.read_with(cx, |route, _| targets(route).is_empty()),
            "a page waits for the Library's answer"
        );
        cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
        settle_library(cx);
        route
    };
    let route = search("usage", cx);
    let names = route.read_with(cx, |route, _| {
        route
            .results()
            .iter()
            .map(|entry| (entry.name.to_string(), entry.detail.to_string()))
            .collect::<Vec<_>>()
    });
    assert_eq!(names[0], ("Usage".to_owned(), "Page".to_owned()));
    assert_eq!(names[1].0, "Usage report");

    let route = search("usa", cx);
    let found = route.read_with(cx, |route, _| targets(route));
    assert_eq!(found.last(), Some(&Page(Route::Usage)), "the skill leads");
    assert_eq!(found.len(), 2);

    let route = search("theme", cx);
    let found = route.read_with(cx, |route, _| targets(route));
    assert_eq!(found, [Settings(SettingsPage::Appearance)]);
    shell.update_in(cx, |shell, window, cx| {
        shell.open_global_search_target(found[0].clone(), window, cx);
    });
    settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), Route::Settings);
        assert_eq!(
            shell.settings_route.read(cx).page(),
            SettingsPage::Appearance
        );
    });
    shell.update_in(cx, |shell, window, cx| {
        shell.open_global_search_target(Page(Route::Usage), window, cx);
    });
    settle_library(cx);
    assert_eq!(
        shell.read_with(cx, crate::shell::desktop_shell::KitlingDesktop::route),
        Route::Usage
    );
}
