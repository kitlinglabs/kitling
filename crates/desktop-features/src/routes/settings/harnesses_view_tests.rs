use super::*;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{mount, settle};
use desktop_app::navigation::Route;
use desktop_ui::rendered_node;
use gpui::{StyleRefinement, TestAppContext, VisualTestContext};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Page {
    harnesses: Entity<HarnessesView>,
}

impl Page {
    fn new(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
        let route = shell.read(cx).library_route.clone();
        crate::routes::library::library_route::LibraryRoute::mutate(&route, cx, |route| {
            route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                engine::ids::LibraryId::from_u128(1),
            ));
        });
        Self::before_status(shell, cx)
    }

    fn before_status(shell: &Entity<KitlingDesktop>, cx: &mut Context<Self>) -> Self {
        let (library, settings_route) = {
            let shell = shell.read(cx);
            (shell.library.clone(), shell.settings_route.clone())
        };
        let plugins = shell
            .read(cx)
            .library
            .read(cx)
            .install()
            .read(cx)
            .harness_plugins()
            .clone();
        let catalog = std::sync::Arc::new(runtime::harness_catalog::current());
        let harnesses =
            cx.new(|cx| HarnessesView::new(&library, settings_route, plugins, catalog, cx));
        Self { harnesses }
    }
}

impl gpui::Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            self.harnesses
                .clone()
                .cached(StyleRefinement::default().size_full()),
        )
    }
}

#[gpui::test]
fn a_status_that_fails_to_load_offers_a_retry(cx: &mut TestAppContext) {
    cx.update(ApplicationSupervisor::install_for_test);
    cx.run_until_parked();
    let (shell, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| {
        Page::before_status(&shell, cx)
    });
    settle(cx);
    shell.update(cx, |shell, cx| {
        shell.library.update(cx, |library, cx| {
            library.set_status(
                desktop_app::library_session::LibraryWatchStatus::Error(
                    desktop_app::library_session::LibraryWatchStatusError::RefreshFailed,
                ),
                cx,
            );
        });
    });
    settle(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(
            !gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| {
                    node.path().last() == Some(&gpui::ElementId::from("harness-settings-loading"))
                }),
            "no endless spinner"
        );
        let error = rendered_node(window, "harness-settings-load-error");
        assert_eq!(error.role(), Some(Role::Alert));
        assert_eq!(
            error.label(),
            Some("Couldn’t check your harnesses. Nothing in your Library changed.")
        );
        let retry = rendered_node(window, "harness-settings-retry");
        assert_eq!(retry.role(), Some(Role::Button));
        assert_eq!(retry.label(), Some(crate::presenters::TRY_AGAIN));
    });
}

#[gpui::test]
fn harness_rows_follow_each_detection_pass(cx: &mut TestAppContext) {
    let detected = Arc::new(AtomicBool::new(false));
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    let probe = Arc::clone(&detected);
    handle.set_harness_detector_for_test(move |host| {
        let found = probe.load(Ordering::SeqCst);
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![DeviceHarnessState {
                harness: HarnessId::Codex,
                detected: found,
                enabled: found,
                active: found,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    let switch = "enable-harness-Codex";

    assert!(cx.update(|_, app| handle.configure_harnesses(app, false, [])));
    settle(cx);
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::find(window, &[], &switch.into()).is_none(),
            "a harness that is not installed has no switch"
        );
        let note = rendered_node(window, "harness-install-note");
        assert_eq!(note.label(), Some(NONE_FOUND_NOTE));
        let link = rendered_node(window, "settings-install-codex");
        assert_eq!(
            link.label(),
            Some("Get Codex, opens in your browser"),
            "it offers its maker's install page instead"
        );
    });

    // A detection pass finds Codex; the page shows it without anything else notifying.
    detected.store(true, Ordering::SeqCst);
    assert!(cx.update(|_, app| handle.configure_harnesses(app, true, [HarnessId::Codex])));
    settle(cx);
    cx.update(|window, _| {
        let node = rendered_node(window, switch);
        assert_eq!(node.checked(), Some(true), "{node:?}");
        assert!(
            gpui_base::test_support::find(window, &[], &"settings-install-codex".into()).is_none(),
            "a harness on this Mac is not offered for install"
        );
    });
}

#[gpui::test]
fn a_turned_off_reader_of_codexs_folder_says_it_still_gets_skills(cx: &mut TestAppContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    let read_model = HarnessConfigurationReadModel {
        confirmed: true,
        harnesses: [
            (HarnessId::Codex, true),
            (HarnessId::Cursor, false),
            (HarnessId::DeepSeek, true),
        ]
        .map(|(harness, enabled)| DeviceHarnessState {
            harness,
            detected: true,
            enabled,
            active: enabled,
            folder: None,
            folder_from_env: None,
        })
        .to_vec(),
    };
    let detected = read_model.clone();
    handle.set_harness_detector_for_test(move |_| detected.clone());
    let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    assert!(cx.update(|_, app| handle.configure_harnesses(
        app,
        true,
        [HarnessId::Codex, HarnessId::DeepSeek]
    )));
    settle(cx);
    let expected = crate::presenters::still_gets_skills_line(
        HarnessId::Cursor,
        &runtime::harness_catalog::current(),
        &read_model,
    );
    assert!(expected.is_some());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let line = |harness: &str| {
            gpui_base::test_support::find(
                window,
                &[],
                &format!("harness-still-gets-skills-{harness}").into(),
            )
            .and_then(|node| node.label().map(ToOwned::to_owned))
        };
        assert_eq!(line("cursor"), expected);
        assert_eq!(line("codex"), None);
        assert_eq!(line("deepseek"), None);
    });
}

fn present(window: &Window, id: &str) -> bool {
    gpui_base::test_support::find(window, &[], &SharedString::from(id.to_owned()).into()).is_some()
}

fn click(id: &str, cx: &mut gpui::VisualTestContext) {
    let bounds = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        rendered_node(window, SharedString::from(id.to_owned())).bounds()
    });
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    settle(cx);
}

/// The app showing Settings › Harnesses with Claude Code found on this Mac, enabled as the
/// supervisor's configuration says; the saved Setup choice is `confirmed`.
fn claude_code_found(
    cx: &mut TestAppContext,
    confirmed: bool,
) -> (Entity<KitlingDesktop>, &mut gpui::VisualTestContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(|host| {
        let enabled = host
            .configuration()
            .snapshot()
            .is_enabled_for_detection(HarnessId::ClaudeCode, true);
        HarnessConfigurationReadModel {
            confirmed: host.is_confirmed(),
            harnesses: vec![DeviceHarnessState {
                harness: HarnessId::ClaudeCode,
                detected: true,
                enabled,
                active: enabled,
                folder: None,
                folder_from_env: None,
            }],
        }
    });
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    shell.update_in(cx, |shell, window, cx| {
        crate::routes::library::library_route::LibraryRoute::mutate(
            &shell.library_route,
            cx,
            |route| {
                route.accept_status(engine::read_models::LibraryStatusReadModel::empty(
                    engine::ids::LibraryId::from_u128(1),
                ));
            },
        );
        shell.show_settings(&crate::actions::ShowSettings, window, cx);
        shell.set_settings_page(
            crate::shell::navigation::SettingsPage::Harnesses,
            window,
            cx,
        );
    });
    if confirmed {
        cx.update(|_, cx| {
            drop(desktop_app::preference_writer::change_setup(
                desktop_app::preference_writer::SetupPreferenceChange::Harnesses {
                    confirmed: true,
                    enabled_mask: 0,
                    offered_mask: 0,
                },
                cx,
            ));
        });
    }
    // The supervisor starts confirmed with nothing chosen; a detection pass lands either way.
    cx.update(|_, app| {
        if !handle.configure_harnesses(app, confirmed, []) {
            handle.detect_harnesses_for_test(app);
        }
    });
    settle(cx);
    (shell, cx)
}

#[gpui::test]
fn until_setup_is_confirmed_the_page_offers_to_finish_it(cx: &mut TestAppContext) {
    let (shell, cx) = claude_code_found(cx, false);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let notice = rendered_node(window, "harness-setup-notice");
        assert_eq!(notice.role(), Some(Role::Status));
        assert_eq!(notice.label(), Some(copy::NO_HARNESSES_CHOSEN));
        assert_eq!(
            rendered_node(window, "harness-finish-setup").label(),
            Some(copy::FINISH_SETUP)
        );
        assert!(
            !present(window, "open-harness-instructions-claude-code"),
            "an off harness has no instructions link"
        );
    });
    click("harness-finish-setup", cx);
    assert_eq!(shell.read_with(cx, KitlingDesktop::route), Route::Setup);
}

#[gpui::test]
fn once_setup_is_confirmed_the_page_does_not_offer_it(cx: &mut TestAppContext) {
    let (_, cx) = claude_code_found(cx, true);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(!present(window, "harness-setup-notice"));
        assert!(!present(window, "harness-finish-setup"));
    });
}

/// The saved lifecycle and the Setup session after turning Claude Code on from a skipped
/// Setup, with the harness choice saved `confirmed` before.
fn turn_claude_code_on_after_a_skip(
    cx: &mut TestAppContext,
    confirmed: bool,
) -> (bool, bool, desktop_app::setup::SetupState) {
    let (shell, cx) = claude_code_found(cx, confirmed);
    shell.update(cx, |shell, cx| {
        shell.setup_route.update(cx, |route, cx| {
            route.update_session(
                |session| {
                    // A confirmed choice no longer waits; an unconfirmed first run still does.
                    if confirmed {
                        session.confirm_choices();
                    }
                    session.skip();
                },
                cx,
            );
        });
    });
    click("enable-harness-ClaudeCode", cx);
    let saved = cx.update(|_, cx| desktop_app::preference_writer::load_setup(cx).0);
    assert!(saved.harness_configuration_confirmed);
    assert_eq!(
        engine::harness_catalog::harnesses_from_mask(saved.enabled_harnesses_mask),
        [HarnessId::ClaudeCode]
    );
    let (awaiting, state) = shell.read_with(cx, |shell, cx| {
        let session = shell.setup_route.read(cx).session();
        (session.awaiting_choices(), session.state())
    });
    (saved.is_completed(), awaiting, state)
}

#[gpui::test]
fn turning_a_harness_on_before_setup_finishes_it(cx: &mut TestAppContext) {
    let (completed, awaiting, state) = turn_claude_code_on_after_a_skip(cx, false);
    assert!(completed);
    assert!(!awaiting);
    assert_ne!(state, desktop_app::setup::SetupState::Skipped);
}

#[gpui::test]
fn turning_a_harness_on_after_setup_leaves_setup_alone(cx: &mut TestAppContext) {
    let (completed, awaiting, state) = turn_claude_code_on_after_a_skip(cx, true);
    assert!(!completed);
    assert!(!awaiting);
    assert_eq!(state, desktop_app::setup::SetupState::Skipped);
}

/// Every harness on this Mac, full or skills-only, is under On this Mac with the same
/// switch: a skills-only one found but never turned on is off until the person turns it on.
/// Every one not installed waits behind Other supported harnesses, with its maker's page.
#[gpui::test]
#[allow(
    clippy::too_many_lines,
    reason = "one page, before and after the disclosure"
)]
fn every_installed_harness_has_a_switch_and_the_rest_are_not_installed(cx: &mut TestAppContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
        confirmed: true,
        harnesses: [
            (HarnessId::Codex, true, true, Some("~/.codex")),
            (HarnessId::Gemini, true, false, None),
            (HarnessId::Kiro, true, true, Some("~/.kiro")),
        ]
        .map(|(harness, detected, enabled, folder)| DeviceHarnessState {
            harness,
            detected,
            enabled,
            active: enabled,
            folder: folder.map(ToOwned::to_owned),
            folder_from_env: None,
        })
        .to_vec(),
    });
    let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    assert!(cx.update(|_, app| handle.configure_harnesses(
        app,
        true,
        [HarnessId::Codex, HarnessId::Kiro]
    )));
    settle(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let gemini = rendered_node(window, "enable-harness-Gemini");
        assert_eq!(
            gemini.checked(),
            Some(false),
            "found, but never on by itself"
        );
        assert!(
            !present(window, "turn-on-harness-gemini"),
            "no Turn on button"
        );
        assert_eq!(
            rendered_node(window, "enable-harness-Kiro").checked(),
            Some(true)
        );
        let description = |harness: &str| {
            rendered_node(
                window,
                SharedString::from(format!("harness-settings-row-{harness}")),
            )
        };
        assert_eq!(
            description("codex").description(),
            Some("~/.codex (default)")
        );
        assert_eq!(
            description("gemini").description(),
            Some("Found on this Mac, skills only"),
            "off, it says only that it was found"
        );
        assert_eq!(
            description("kiro").description(),
            Some("~/.kiro (default), skills only")
        );
        assert!(present(window, "open-harness-instructions-codex"));
        assert!(
            !present(window, "open-harness-instructions-gemini"),
            "skills-only harnesses have no instructions"
        );
        assert!(
            !present(window, "harness-settings-row-cursor"),
            "the ones not installed wait behind the disclosure"
        );
        assert_eq!(
            rendered_node(window, "harness-others-disclosure").label(),
            Some("Other supported harnesses (10)")
        );
        assert_eq!(
            rendered_node(window, "harness-install-note").label(),
            Some(copy::ON_THIS_MAC_DETAIL)
        );
        assert_eq!(
            rendered_node(window, "harness-add").label(),
            Some(crate::routes::settings::harness_presenters::ADD_HARNESS)
        );
    });
    let disclosure = cx.update(|window, _| {
        rendered_node(window, "harness-others-disclosure")
            .bounds()
            .center()
    });
    cx.simulate_click(disclosure, gpui::Modifiers::none());
    settle(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let description = |harness: &str| {
            rendered_node(
                window,
                SharedString::from(format!("harness-settings-row-{harness}")),
            )
        };
        assert_eq!(
            description("copilot").description(),
            Some(crate::routes::settings::harness_presenters::SKILLS_ONLY),
            "not installed, but says what it gets"
        );
        assert_eq!(description("cursor").description(), None, "not installed");
        for harness in ["claude-code", "cursor", "copilot", "cline", "amp"] {
            assert!(
                present(window, &format!("settings-install-{harness}")),
                "{harness} offers its maker's page"
            );
        }
        assert!(!present(window, "settings-install-gemini"));
    });
}

#[gpui::test]
fn a_missing_harness_that_is_still_on_offers_turn_off(cx: &mut TestAppContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
        confirmed: true,
        harnesses: [
            (HarnessId::Codex, true, true),
            (HarnessId::Gemini, false, true),
        ]
        .map(|(harness, detected, enabled)| DeviceHarnessState {
            harness,
            detected,
            enabled,
            active: detected && enabled,
            folder: None,
            folder_from_env: None,
        })
        .to_vec(),
    });
    let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    assert!(cx.update(|_, app| handle.configure_harnesses(
        app,
        true,
        [HarnessId::Codex, HarnessId::Gemini]
    )));
    settle(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(
            rendered_node(window, "harness-missing-gemini").label(),
            Some("Not found on this Mac, still enabled. Skills only")
        );
        assert_eq!(
            rendered_node(window, "turn-off-harness-gemini").label(),
            Some("Turn off Gemini CLI")
        );
        assert!(!present(window, "enable-harness-Gemini"), "no switch");
        let codex = rendered_node(window, "harness-settings-row-codex").bounds();
        let gemini = rendered_node(window, "harness-settings-row-gemini").bounds();
        assert!(gemini.top() > codex.top(), "the missing one is last");
    });
}

#[gpui::test]
fn a_harness_the_person_added_waits_for_a_restart(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    let specs = home.path().join("harnesses");
    let draft = custom_harness::HarnessDraft {
        name: "Hermes".to_owned(),
        skills_folder: "~/.hermes/skills".to_owned(),
        project_folder: String::new(),
    };
    custom_harness::save(&specs, home.path(), &draft, None, &[])
        .unwrap_or_else(|error| panic!("{error}"));
    cx.update(|app| {
        desktop_app::host::Host {
            harness_specs: Some(specs.clone()),
            ..desktop_app::host::Host::inert()
        }
        .install(app);
        ApplicationSupervisor::install_for_test(app);
    });
    cx.run_until_parked();
    let (_, _, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "harness-more-custom:hermes").label(),
            Some("More actions for Hermes")
        );
        assert_eq!(
            rendered_node(window, "harness-restart-custom:hermes").label(),
            Some(crate::routes::settings::harness_presenters::RESTART_NOW)
        );
    });
}

/// The file is written off the main thread. A sheet closed before that ends would leave a
/// saved harness the page doesn't list.
#[gpui::test]
fn the_harness_sheet_stays_open_until_its_save_ends(cx: &mut TestAppContext) {
    let home = tempfile::tempdir().unwrap_or_else(|error| panic!("{error}"));
    cx.update(|app| {
        desktop_app::host::Host {
            harness_specs: Some(home.path().join("harnesses")),
            ..desktop_app::host::Host::inert()
        }
        .install(app);
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>()
            .handle()
            .use_scratch_home_for_test(home.path());
    });
    cx.run_until_parked();
    // Saving ends in a notification, which needs the window's own root.
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let page = cx.update(|_, cx| cx.new(|cx| Page::new(&shell, cx)));
    settle(cx);
    page.update_in(cx, |page, window, cx| {
        page.harnesses
            .update(cx, |view, cx| view.open_sheet(None, window, cx));
    });
    settle(cx);
    let window =
        crate::test_harness::topmost_sheet(cx).unwrap_or_else(|| panic!("the sheet is open"));
    let mut sheet = VisualTestContext::from_window(window, &cx.cx);
    sheet.simulate_input("Hermes");
    sheet.simulate_keystrokes("tab");
    sheet.simulate_input("~/.hermes/skills");
    let open = page
        .read_with(cx, |page, cx| {
            let sheet = page.harnesses.read(cx).sheet.as_ref();
            sheet.map(|(sheet, _)| sheet.clone())
        })
        .unwrap_or_else(|| panic!("the page holds the sheet"));
    // In one step, so the save's answer can't come first.
    cx.cx
        .update_window(window, |_, window, cx| {
            open.update(cx, AddHarnessSheet::save);
            window.dispatch_action(Box::new(gpui_component::dialog::Cancel), cx);
        })
        .unwrap_or_else(|error| panic!("{error}"));
    assert!(
        crate::test_harness::topmost_sheet(cx).is_some(),
        "Cancel waits for the save"
    );
    settle(cx);
    assert!(crate::test_harness::topmost_sheet(cx).is_none(), "saved");
    let listed = page.read_with(cx, |page, cx| {
        let custom = &page.harnesses.read(cx).custom;
        custom
            .iter()
            .map(|harness| harness.draft.name.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(listed, ["Hermes"]);
}

fn mixed_codex_plugins_read() -> Arc<desktop_app::library_queries::HarnessPluginsRead> {
    use engine::plugin_provision::{
        HarnessPluginSummary, HarnessPluginsReport, UnfollowablePlugin,
    };
    let item = |plugin: &str, marketplace: &str, reason| UnfollowablePlugin {
        plugin: plugin.to_owned(),
        marketplace: marketplace.to_owned(),
        reason,
    };
    Arc::new(desktop_app::library_queries::HarnessPluginsRead {
        report: HarnessPluginsReport {
            harnesses: vec![(
                HarnessId::Codex,
                HarnessPluginSummary {
                    in_library: 1,
                    unfollowable: vec![
                        item("pg", "aiguide", UnfollowableReason::NoCommit),
                        item("sql", "aiguide", UnfollowableReason::NoCommit),
                        item("scratchpad", "my-tools", UnfollowableReason::NoRepository),
                    ],
                },
            )],
            ..Default::default()
        },
        sources: Vec::new(),
    })
}

#[gpui::test]
fn plugin_details_group_by_reason_and_turn_on_automatic_checks(cx: &mut TestAppContext) {
    let handle = cx.update(|app| {
        ApplicationSupervisor::install_for_test(app);
        app.global::<ApplicationSupervisor>().handle()
    });
    cx.run_until_parked();
    handle.set_harness_detector_for_test(move |_| HarnessConfigurationReadModel {
        confirmed: true,
        harnesses: vec![DeviceHarnessState {
            harness: HarnessId::Codex,
            detected: true,
            enabled: true,
            active: true,
            folder: Some("~/.codex".to_owned()),
            folder_from_env: None,
        }],
    });
    let (shell, view, cx) = mount(cx, Route::Settings, 0, |shell, cx| Page::new(&shell, cx));
    assert!(cx.update(|_, app| handle.configure_harnesses(app, true, [HarnessId::Codex])));
    shell.update(cx, |shell, cx| {
        drop(shell.settings_route.update(cx, |settings, cx| {
            settings.change_setup(
                desktop_app::preference_writer::SetupPreferenceChange::AutomaticSourceChecks(false),
                cx,
            )
        }));
        shell
            .library
            .read(cx)
            .install()
            .read(cx)
            .harness_plugins()
            .clone()
            .update(cx, |plugins, cx| {
                plugins.receive(mixed_codex_plugins_read(), cx);
            });
    });
    settle(cx);

    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let disclosure = rendered_node(window, "harness-plugins-details-codex");
        assert_eq!(
            disclosure.label(),
            Some("1 plugin in your Library, 2 waiting for automatic checks, 1 stays in Codex")
        );
        assert!(!present(window, "harness-plugins-waiting-codex-0"));
    });

    view.update(cx, |page, cx| {
        page.harnesses.update(cx, |harnesses, cx| {
            harnesses.plugin_details_open.push(HarnessId::Codex);
            cx.notify();
        });
    });
    settle(cx);
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(
            rendered_node(window, "harness-plugins-waiting-note-codex").label(),
            Some(copy::WAITING_FOR_CHECKS_NOTE)
        );
        assert_eq!(
            rendered_node(window, "harness-plugins-waiting-codex-0").label(),
            Some("aiguide: pg, sql")
        );
        assert_eq!(
            rendered_node(window, "harness-plugins-staying-note-codex").label(),
            Some(copy::LOCAL_MARKETPLACE_NOTE)
        );
        assert_eq!(
            rendered_node(window, "harness-plugins-staying-codex-0").label(),
            Some("my-tools: scratchpad")
        );
        assert_eq!(
            rendered_node(window, "harness-plugins-enable-checks-codex").label(),
            Some(copy::TURN_ON_CHECK_AUTOMATICALLY)
        );
    });

    view.update(cx, |page, cx| {
        page.harnesses.update(cx, |harnesses, cx| {
            harnesses.enable_automatic_checks(cx);
        });
    });
    settle(cx);
    assert!(shell.read_with(cx, |shell, cx| {
        shell
            .settings_route
            .read(cx)
            .preferences()
            .setup
            .automatic_source_checks
    }));
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert!(!present(window, "harness-plugins-enable-checks-codex"));
        assert_eq!(
            rendered_node(window, "harness-plugins-waiting-note-codex").label(),
            Some(copy::WAITING_FOR_NEXT_CHECK_NOTE)
        );
    });
}
