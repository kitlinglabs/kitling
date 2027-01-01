use crate::routes::discover::sources::source_folder::FolderPhase;
use crate::routes::discover::sources::source_folder::SourceTarget;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{TempLibrary, dialog_layers, open_library, settle_library};
use domain::identifiers::ResourceId;
use futures::FutureExt as _;
use gpui::{AppContext as _, Entity, VisualTestContext};

#[gpui::test]
fn add_from_gits_fields_have_the_caret_in_the_sheet(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
        });
    });
    settle_library(cx);
    let fields = view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .discover()
            .read(cx)
            .add_from_git_view
            .clone()
            .unwrap_or_else(|| panic!("Add from Git did not open"))
    });
    let url = fields.read_with(cx, |fields, _| fields.url_input().clone());
    let sheet = crate::test_harness::topmost_sheet(cx)
        .unwrap_or_else(|| panic!("the Add from Git sheet is open"));
    let focus = |handle: gpui::FocusHandle, cx: &mut VisualTestContext| {
        cx.cx
            .update_window(sheet, |_, window, cx| handle.focus(window, cx))
            .unwrap_or_else(|error| panic!("move focus in the sheet: {error}"));
        crate::test_harness::settle(cx);
    };
    // Away from the field, then back into it, as Tab does.
    focus(fields.read_with(cx, gpui::Focusable::focus_handle), cx);
    let focused = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = std::rc::Rc::clone(&focused);
    cx.update(|_, cx| {
        cx.subscribe(&url, move |_, event, _| {
            if matches!(event, gpui_component::input::InputEvent::Focus) {
                seen.set(true);
            }
        })
        .detach();
    });
    focus(url.read_with(cx, gpui::Focusable::focus_handle), cx);
    assert!(
        focused.get(),
        "the repository field never took focus in the sheet"
    );
}

#[gpui::test]
fn a_fetch_answered_after_a_switch_does_not_reach_the_reopened_sheet(
    cx: &mut gpui::TestAppContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
            let fields = library
                .discover()
                .read(cx)
                .add_from_git_view
                .clone()
                .unwrap_or_else(|| panic!("Add from Git did not open"));
            // A host that never resolves; the switch cancels the fetch before it runs anyway.
            fields.update(cx, |fields, cx| {
                fields.set_url("https://kitling.invalid/acme/skills", window, cx);
            });
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.continue_add_from_git(window, cx));
            assert!(
                library
                    .discover()
                    .clone()
                    .update(cx, |flow, cx| flow.add_from_git.entity(cx))
                    .read(cx)
                    .is_fetching(),
                "no fetch"
            );
        });
        view.switch_to_library(other.path(), window, cx);
        view.library.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
            // The new Library's own fetch, begun without reaching git.
            let begun = library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.add_from_git.entity(cx))
                .update(cx, |sheet, cx| {
                    sheet.begin("https://github.com/acme/skills", "", "", cx)
                });
            assert!(begun.is_some(), "the reopened sheet did not fetch");
        });
    });
    settle_library(cx);

    let (fetching, error) = view.read_with(cx, |view, cx| {
        let sheet = view
            .library
            .read(cx)
            .discover()
            .read(cx)
            .add_from_git
            .existing()
            .unwrap_or_else(|| panic!("add from git sheet was never opened"))
            .read(cx);
        (
            sheet.is_fetching(),
            sheet.error().map(|error| error.message.clone()),
        )
    });
    assert_eq!(
        error, None,
        "the old fetch's answer showed on the new sheet"
    );
    assert!(fetching, "the old fetch's answer ended the new one");
}

#[gpui::test]
fn a_check_running_at_a_reopen_keeps_running_and_its_answer_applies(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let sources = view.read_with(cx, |view, cx| view.library.read(cx).sources().clone());
    // A check in flight whose answer has not come.
    let run = sources.update(cx, |sources, cx| {
        sources
            .begin_check(None, cx)
            .unwrap_or_else(|| panic!("the check did not start"))
    });
    view.update_in(cx, |view, window, cx| {
        view.library
            .update(cx, |library, cx| library.open_library(window, cx));
    });
    settle_library(cx);
    sources.update(cx, |sources, cx| {
        assert!(
            sources.is_checking_all(),
            "the re-open forgot the running check"
        );
        assert!(
            sources.begin_check(None, cx).is_none(),
            "a second check started beside it"
        );
        sources.finish_check(run, None, Err("offline".into()), cx);
        assert!(!sources.is_checking_all(), "its answer did not end it");
        assert!(sources.check_failed(), "its answer did not apply");
        sources
            .begin_check(None, cx)
            .unwrap_or_else(|| panic!("the next check did not start"));
    });
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    assert!(
        !sources.read_with(cx, |sources, _| sources.is_checking_all()),
        "the old Library's check outlived the switch"
    );
    settle_library(cx);
}

#[gpui::test(iterations = 20)]
fn a_quick_check_of_every_source_leaves_no_count_in_the_file_menu(cx: &mut gpui::TestAppContext) {
    use crate::shell::app_menu::source_checks_running;
    let check = |view: &Entity<KitlingDesktop>, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.library.update(cx, |library, cx| {
                library
                    .discover()
                    .clone()
                    .update(cx, |flow, cx| flow.check_sources(None, cx));
            });
        });
    };
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    check(&view, cx);
    settle_library(cx);
    assert_eq!(cx.update(|_, cx| source_checks_running(cx)), 0);
    // The first check ended. Its 300 ms pass with nothing run, so its timer fires once the
    // second check started, before or after that check ends.
    cx.executor()
        .dispatcher()
        .as_test()
        .unwrap_or_else(|| panic!("a test dispatcher"))
        .scheduler()
        .clock()
        .advance(super::SPINNER_DELAY);
    check(&view, cx);
    settle_library(cx);
    cx.executor().advance_clock(super::SPINNER_DELAY);
    settle_library(cx);

    assert!(
        !view.read_with(cx, |view, cx| {
            view.library.read(cx).sources().read(cx).is_checking_all()
        }),
        "the second check did not end"
    );
    assert_eq!(
        cx.update(|_, cx| source_checks_running(cx)),
        0,
        "the File menu still counts a check of every source"
    );
}

#[gpui::test]
fn a_switch_closes_a_sheet_under_another_dialog_by_identity(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.open_add_from_git(window, cx));
        });
    });
    settle_library(cx);
    cx.update(|window, cx| {
        use gpui::{InteractiveElement as _, ParentElement as _};
        gpui_component::WindowExt::open_dialog(window, cx, |dialog, _, _| {
            dialog
                .title("Other")
                .child(gpui::div().debug_selector(|| "other-dialog".into()))
        });
    });
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 2, "the two dialogs did not open");
    view.update_in(cx, |view, window, cx| {
        view.switch_to_library(other.path(), window, cx);
    });
    settle_library(cx);
    assert!(
        cx.debug_bounds("other-dialog").is_some(),
        "the switch closed the dialog on top, not Add from Git's"
    );
    assert_eq!(dialog_layers(cx), 1, "Add from Git's dialog stayed");
    cx.update(gpui_component::WindowExt::close_dialog);
    settle_library(cx);
    assert_eq!(dialog_layers(cx), 0);
}

fn folder_target(source: &str) -> SourceTarget {
    SourceTarget {
        resource_id: desktop_app::test_id("resource"),
        source_id: desktop_app::test_id(source),
        folder: None,
        name: "notes".into(),
    }
}

fn folder_phase(view: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> FolderPhase {
    view.read_with(cx, |view, cx| {
        view.library
            .read(cx)
            .discover()
            .read(cx)
            .source_folder
            .existing()
            .map_or(FolderPhase::Closed, |sheet| sheet.read(cx).phase())
    })
}

#[gpui::test]
fn a_folder_list_answered_after_a_switch_does_not_fill_the_reopened_sheet(
    cx: &mut gpui::TestAppContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let other = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let cache = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    cx.update(|_, cx| {
        desktop_app::supervisor::sources::GitService::install(Some(cache.path()), cx);
    });
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.discover().clone().update(cx, |flow, cx| {
                flow.open_change_source_folder(folder_target("old-source"), window, cx);
            });
        });
        view.switch_to_library(other.path(), window, cx);
        // The new Library's sheet, loading another source, before its own read is asked.
        view.library.update(cx, |library, cx| {
            library
                .discover()
                .clone()
                .update(cx, |flow, cx| flow.source_folder.entity(cx))
                .update(cx, |sheet, cx| sheet.open(folder_target("new-source"), cx));
        });
    });
    settle_library(cx);

    assert_eq!(
        folder_phase(&view, cx),
        FolderPhase::Loading,
        "the old source's folders filled the new sheet"
    );
}

#[gpui::test]
fn without_git_the_folder_list_fails_rather_than_loading(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    view.update_in(cx, |view, window, cx| {
        view.library.update(cx, |library, cx| {
            library.discover().clone().update(cx, |flow, cx| {
                flow.open_change_source_folder(folder_target("source"), window, cx);
            });
        });
    });
    settle_library(cx);

    assert_eq!(folder_phase(&view, cx), FolderPhase::Failed);
}

fn library_with_source() -> (TempLibrary, [ResourceId; 2]) {
    use crate::routes::discover::install::one_click_install::GitInstall;
    use crate::routes::discover::install::one_click_install::tests::{plugin_with, preview_of};
    use engine::commands::{CommandResult, LibraryCommand};
    use engine::mutations::MutationOutcome;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let skill = |name: &str| format!("---\nname: {name}\ndescription: {name}.\n---\n# {name}\n");
    let (alpha, beta) = (skill("alpha"), skill("beta"));
    let git = preview_of(
        &library,
        plugin_with(
            "pair",
            &[
                ("skills/alpha/SKILL.md", &alpha, false),
                ("skills/beta/SKILL.md", &beta, false),
            ],
        ),
    );
    let Ok((mutation, _)) = GitInstall {
        git,
        request: None,
        plugin: None,
    }
    .read_install()
    .mutation(&engine::one_click::InstallChoices::default()) else {
        panic!("the source has no install");
    };
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let coordinator = engine::coordinator::LibraryCoordinator::new(
        engine::ids::LibraryId::from_u128(1),
        library_backend::SqliteLibraryBackend::new(
            library.path(),
            harnesses::inventory::HarnessEnvironment::for_home(home.path()),
        ),
        engine::config::CoordinatorConfig::default(),
    );
    let generation = coordinator
        .current_generation()
        .unwrap_or_else(|error| panic!("{error}"));
    let Ok(CommandResult::Mutation {
        outcome: MutationOutcome::UpstreamCommitted { .. },
        ..
    }) = coordinator.execute(LibraryCommand::Mutate {
        generation,
        mutation,
    })
    else {
        panic!("the source did not install");
    };
    let mut store = storage::library_store::LibraryStore::open(library.path())
        .unwrap_or_else(|error| panic!("{error}"));
    let resources = store
        .authoritative_snapshot()
        .unwrap_or_else(|error| panic!("{error}"))
        .resources;
    let named = |name: &str| {
        resources
            .iter()
            .find(|resource| resource.name == name)
            .map_or_else(
                || panic!("no member named {name}"),
                |resource| resource.id.clone(),
            )
    };
    let members = [named("alpha"), named("beta")];
    drop(store);
    (library, members)
}

fn window_source(
    view: &Entity<KitlingDesktop>,
    cx: &VisualTestContext,
) -> engine::upstream::UpstreamSourceStatus {
    view.read_with(cx, |view, cx| {
        match view.library.read(cx).sources().read(cx).statuses() {
            [source] => source.clone(),
            other => panic!("the window lists {} sources, not one", other.len()),
        }
    })
}

fn member_names(source: &engine::upstream::UpstreamSourceStatus) -> Vec<String> {
    let mut names = source
        .members
        .iter()
        .map(|member| member.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn submit_from_window(
    view: &Entity<KitlingDesktop>,
    mutation: engine::mutations::LibraryMutation,
    cx: &mut VisualTestContext,
) {
    let library = view.read_with(cx, |view, _| view.library.clone());
    let operation = cx
        .update(|_, cx| {
            crate::routes::resource_editor::controller::submit_resource_mutation(
                &library, mutation, cx,
            )
        })
        .unwrap_or_else(|error| panic!("the mutation was not submitted: {error:?}"));
    let answer = cx.spawn(async move |_| operation.answer().await);
    settle_library(cx);
    let answer = answer
        .now_or_never()
        .unwrap_or_else(|| panic!("the mutation did not end"));
    let result = library.read_with(cx, |library, cx| library.session().read(cx).accept(answer));
    assert!(
        matches!(
            result,
            Some(Ok(
                runtime::outcomes::LibraryMutationUpdate::Completed { .. }
            ))
        ),
        "the mutation did not commit"
    );
    settle_library(cx);
}

#[gpui::test]
fn a_member_the_command_line_deletes_leaves_the_windows_source(cx: &mut gpui::TestAppContext) {
    use protocol::request::{Request, RequestEnvelope};
    let (library, [alpha, _]) = library_with_source();
    let (view, cx) = open_library(cx, &library);
    assert_eq!(member_names(&window_source(&view, cx)), ["alpha", "beta"]);

    let host = cx.update(|_, cx| {
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .command_line_host_for_test()
    });
    let (answered, answer) = async_channel::bounded(1);
    // The command runs on its own thread, through the app's write lane, as the socket runs it.
    std::thread::spawn(move || {
        let as_cli = |request| RequestEnvelope {
            actor: Some("cli:test".to_owned()),
            ..RequestEnvelope::new(request)
        };
        let app = engine::operation::Actor::app();
        let read = host.handle_as(
            as_cli(Request::ResourceGet {
                kind: domain::resource::ResourceKind::Skill,
                selector: alpha.as_str().to_owned(),
            }),
            &app,
        );
        let deleted = read.etag.map(|if_match| {
            host.handle_as(
                as_cli(Request::ResourceDelete {
                    kind: domain::resource::ResourceKind::Skill,
                    selector: alpha.as_str().to_owned(),
                    if_match,
                }),
                &app,
            )
        });
        let _ = answered.send_blocking(deleted);
    });
    cx.executor().allow_parking();
    let deleted = cx
        .foreground_executor()
        .block_test(answer.recv())
        .unwrap_or_else(|_| panic!("the command thread exited without answering"))
        .unwrap_or_else(|| panic!("the member's read gave no etag"));
    assert!(deleted.ok, "{deleted:?}");
    settle_library(cx);

    assert_eq!(member_names(&window_source(&view, cx)), ["beta"]);
}

#[gpui::test]
fn a_check_holding_a_members_updates_shows_in_its_source(cx: &mut gpui::TestAppContext) {
    let (library, [alpha, _]) = library_with_source();
    let (view, cx) = open_library(cx, &library);
    assert_eq!(
        window_source(&view, cx).updates_of(&alpha),
        Some(engine::upstream::FollowState::Following)
    );

    submit_from_window(
        &view,
        engine::mutations::LibraryMutation::SetUpstreamUpdates {
            resource_id: alpha.clone(),
            updates: engine::upstream::FollowUpdates::HeldForCheck,
        },
        cx,
    );

    assert!(
        matches!(
            window_source(&view, cx).updates_of(&alpha),
            Some(engine::upstream::FollowState::Paused(_))
        ),
        "the source still says the member follows"
    );
}

#[gpui::test]
fn a_renamed_member_shows_its_new_name_in_its_source(cx: &mut gpui::TestAppContext) {
    let (library, [alpha, _]) = library_with_source();
    let head = library
        .head(&alpha)
        .unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    assert_eq!(member_names(&window_source(&view, cx)), ["alpha", "beta"]);

    submit_from_window(
        &view,
        engine::mutations::LibraryMutation::UpdateResource {
            input: domain::inputs::UpdateResourceInput {
                id: alpha,
                name: "gamma".into(),
                description: "alpha.".into(),
                content: "# alpha\n".into(),
                tags: Vec::new(),
                invocation_policy: domain::resource::InvocationPolicy::default(),
            },
            precondition: domain::lineage::Precondition::Head(head),
        },
        cx,
    );

    assert_eq!(member_names(&window_source(&view, cx)), ["beta", "gamma"]);
}

#[gpui::test]
fn a_marketplace_is_followed_until_its_deletion_is_confirmed(cx: &mut gpui::TestAppContext) {
    use super::super::sources_state::tests::status;
    use super::OnConfirmed;
    use domain::upstream::{ProposedSource, UpstreamName, UpstreamSourceKind};
    use engine::marketplace_follow::MarketplaceFollowWrite;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let flow = view.read_with(cx, |view, cx| view.library.read(cx).services().discover);
    let catalog = ProposedSource::parse("https://github.com/acme/plugins", None, None)
        .unwrap_or_else(|error| panic!("{error}"));
    let handle = cx.update(|_, cx| {
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
    });
    let library_id = flow
        .read_with(cx, |flow, cx| flow.link.library_id(cx))
        .unwrap_or_else(|| panic!("the Library is open"));
    let follow = MarketplaceFollowWrite::Follow {
        catalog: catalog.clone(),
        at_ms: 1,
        read: None,
    };
    cx.update(|_, cx| handle.record_marketplace_follow(&library_id, follow, cx))
        .detach();
    settle_library(cx);
    let followed = |cx: &mut VisualTestContext| {
        settle_library(cx);
        let read = cx.update(|_, cx| handle.followed_marketplaces(&library_id, cx));
        cx.foreground_executor()
            .block_test(read)
            .unwrap_or_else(|error| panic!("{error}"))
            .len()
    };
    assert_eq!(followed(cx), 1);

    let mut plugin = status(None);
    plugin.source.kind = UpstreamSourceKind::Marketplace {
        location: catalog.clone(),
        catalog: catalog.clone(),
        plugin: UpstreamName::parse("release-tools").unwrap_or_else(|error| panic!("{error}")),
        definition: None,
    };
    let confirmed = std::rc::Rc::new(std::cell::Cell::new(None::<OnConfirmed>));
    let asked = confirmed.clone();
    flow.update_in(cx, |flow, window, cx| {
        flow.sources
            .update(cx, |sources, cx| sources.receive(Ok(vec![plugin]), cx));
        flow.confirm_remove_marketplace(
            catalog,
            move |_, on_confirmed, _, _| asked.set(Some(on_confirmed)),
            window,
            cx,
        );
    });
    cx.simulate_prompt_answer(&super::delete_members_label(1));
    assert_eq!(followed(cx), 1, "the Delete sheet has only opened");

    let confirmed = confirmed
        .take()
        .unwrap_or_else(|| panic!("the Delete sheet opens"));
    cx.update(|_, cx| confirmed(cx));
    assert_eq!(followed(cx), 1, "its plugin is still there");
    // The Library lists no source of it any more.
    flow.update(cx, super::DiscoverFlow::show_sources);
    assert_eq!(followed(cx), 0);
}

#[gpui::test]
fn a_follow_read_that_keeps_failing_ends(cx: &mut gpui::TestAppContext) {
    use crate::routes::discover::discover_picks::{DiscoverPicks, tests::marketplace};
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    // Every read from here on is refused.
    cx.update(|_, cx| {
        cx.global::<desktop_app::supervisor::ApplicationSupervisor>()
            .handle()
            .shutdown();
    });
    let picks = view.read_with(cx, |view, _| view.services.discover_picks.clone());
    let (changes, _observed) = crate::test_harness::notification_counter(&picks, cx);
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(marketplace(1), Vec::new(), cx);
    });
    crate::test_harness::advance_past_every_retry(cx);
    assert_eq!(
        changes.get(),
        1,
        "a failed read changes nothing on the page"
    );
    let reads_again =
        |cx: &mut VisualTestContext| picks.update(cx, |picks, _| picks.begin_follow_read());
    assert!(reads_again(cx).is_none(), "it has given up");
    picks.update(cx, |picks: &mut DiscoverPicks, cx| {
        picks.show_marketplace(marketplace(1), Vec::new(), cx);
        assert!(picks.begin_follow_read().is_some(), "opened again");
    });
}

#[gpui::test]
fn removing_a_source_names_the_skills_it_leaves_and_offers_to_delete_them(
    cx: &mut gpui::TestAppContext,
) {
    use super::super::sources_state::tests::status;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (view, cx) = open_library(cx, &library);
    let flow = view.read_with(cx, |view, cx| view.library.read(cx).services().discover);
    let mut plugin = status(None);
    let own = domain::identifiers::ResourceId::try_new("my-own-copy")
        .unwrap_or_else(|error| panic!("{error}"));
    plugin.same_named = vec![engine::upstream::LibrarySkill {
        resource_id: own.clone(),
        name: "cf-cli".to_owned(),
        slug: "cf-cli".to_owned(),
    }];
    let source_id = plugin.source.id.clone();
    let members = plugin
        .members
        .iter()
        .map(|member| member.resource_id.clone())
        .collect::<Vec<_>>();
    assert_eq!(members.len(), 1);
    let deleted = std::rc::Rc::new(std::cell::RefCell::new(None));
    let ask = |answer: &str, cx: &mut VisualTestContext| {
        let asked = deleted.clone();
        flow.update_in(cx, |flow, window, cx| {
            flow.sources.update(cx, |sources, cx| {
                sources.receive(Ok(vec![plugin.clone()]), cx);
            });
            flow.confirm_remove_source(
                &source_id,
                move |targets, _, _| {
                    *asked.borrow_mut() = Some(
                        targets
                            .into_iter()
                            .map(|target| target.resource_id)
                            .collect::<Vec<_>>(),
                    );
                },
                window,
                cx,
            );
        });
        let (_, detail) = cx.pending_prompt().unwrap_or_else(|| panic!("it asks"));
        assert!(detail.contains("cf-cli"), "{detail}");
        cx.simulate_prompt_answer(answer);
        settle_library(cx);
        deleted.borrow_mut().take()
    };
    assert_eq!(
        ask(&super::delete_members_label(1), cx),
        Some(members.clone()),
        "only what it brought"
    );
    assert_eq!(
        ask(&super::delete_same_named_label(1, 1), cx),
        Some([members, vec![own]].concat())
    );
}
