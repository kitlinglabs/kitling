use super::super::discover_picks::tests::{catalog, name};
use super::*;
use desktop_app::catalog::RefreshFailure;
use gpui::{TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

pub(crate) type Fixture<'a> = (
    Entity<DiscoverView>,
    Entity<DiscoverPicks>,
    Entity<SourcesState>,
    Rc<RefCell<Vec<DiscoverViewEvent>>>,
    &'a mut VisualTestContext,
);

pub(crate) fn view(
    cx: &mut TestAppContext,
    seed: impl FnOnce(&mut DiscoverPicks, &mut Context<DiscoverPicks>),
) -> Fixture<'_> {
    cx.update(gpui_component::init);
    let picks = cx.new(|cx| {
        let mut picks = DiscoverPicks::default();
        seed(&mut picks, cx);
        picks
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let state = picks.clone();
    let sources = cx.new(|_| SourcesState::default());
    let shown = sources.clone();
    let (view, cx) =
        cx.add_window_view(move |window, cx| DiscoverView::new(state, shown, window, cx));
    let recorded = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &DiscoverViewEvent, _| {
            recorded.borrow_mut().push(event.clone());
        })
        .detach();
    });
    (view, picks, sources, events, cx)
}

pub(crate) fn pick_status(id: &str) -> engine::upstream::UpstreamSourceStatus {
    let mut status = crate::routes::discover::sources::sources_state::tests::status(None);
    status.source.kind = domain::upstream::UpstreamSourceKind::KitlingCatalog { entry: name(id) };
    status
}

pub(crate) fn redraw(view: &Entity<DiscoverView>, cx: &mut VisualTestContext) {
    view.update(cx, |_, cx| cx.notify());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

pub(crate) fn focus(view: &Entity<DiscoverView>, cx: &mut VisualTestContext, id: &'static str) {
    for _ in 0..48 {
        cx.update(Window::focus_next);
        redraw(view, cx);
        if cx.update(|window, _| {
            desktop_ui::rendered_node(window, SharedString::from(id)).focused() == Some(true)
        }) {
            return;
        }
    }
    panic!("{id} is not a Tab stop");
}

pub(crate) fn description_of(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned()))
            .description()
            .map(str::to_owned)
    })
}

pub(crate) fn focused(cx: &mut VisualTestContext, id: &str) -> Option<bool> {
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned())).focused()
    })
}

pub(crate) fn label_of(cx: &mut VisualTestContext, id: &str) -> Option<String> {
    cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(id.to_owned()))
            .label()
            .map(str::to_owned)
    })
}

#[gpui::test]
fn a_card_installs_from_the_keyboard(cx: &mut TestAppContext) {
    let (view, picks, _, events, cx) = view(cx, |_, _| {});
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-loading").as_deref(),
        Some(LOADING_PICKS)
    );
    picks.update(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-pick-notes-install").as_deref(),
        Some("Install Release notes")
    );
    assert_eq!(
        label_of(cx, "discover-pick-notes-open").as_deref(),
        Some("Release notes, Release notes in one line., MIT, reviewed Oct 30, 2026"),
        "the card names where the pick comes from before Install"
    );
    focus(&view, cx, "discover-pick-notes-install");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::Install(entry)] if entry.id == name("notes")
        ),
        "{:?}",
        events.borrow()
    );
}

#[gpui::test]
fn other_installs_wait_for_the_one_that_fetches(cx: &mut TestAppContext) {
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[
                ("notes", "Release notes", CatalogCategory::Writing),
                ("tests", "Test first", CatalogCategory::Writing),
            ]),
            cx,
        );
    });
    let waits = |cx: &mut VisualTestContext| {
        redraw(&view, cx);
        cx.update(|window, _| {
            desktop_ui::rendered_node(window, SharedString::from("discover-pick-tests-install"))
                .disabled()
                == Some(true)
        })
    };
    assert!(!waits(cx));
    let fetch = picks.update(cx, |picks, cx| {
        picks
            .begin_install(&super::super::discover_picks::pick_install_key("notes"), cx)
            .unwrap_or_else(|| panic!("nothing else fetches"))
    });
    assert!(waits(cx));
    crate::test_harness::click("discover-pick-tests-install", cx);
    assert!(events.borrow().is_empty(), "{:?}", events.borrow());
    picks.update(cx, |picks, cx| picks.install_ended(&fetch, cx));
    assert!(!waits(cx));
}

#[gpui::test]
fn offline_failed_empty_and_added_states_each_take_one_line(cx: &mut TestAppContext) {
    let (view, picks, sources, events, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
        assert!(picks.begin_refresh(cx));
        picks.receive_refresh(Err(RefreshFailure::Offline), cx);
    });
    sources.update(cx, |sources, cx| {
        sources.receive(Ok(vec![pick_status("notes")]), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-offline").as_deref(),
        Some(OFFLINE_DETAIL)
    );
    assert_eq!(
        label_of(cx, "discover-pick-notes-added").as_deref(),
        Some(ADDED)
    );

    picks.update(cx, |picks, cx| {
        assert!(picks.begin_refresh(cx));
        picks.receive_refresh(Err(RefreshFailure::Failed), cx);
        picks.select_category(CatalogCategory::Data, cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-refresh-failed").as_deref(),
        Some(COULDNT_REFRESH)
    );
    assert_eq!(
        label_of(cx, "discover-empty").as_deref(),
        Some(NOTHING_HERE)
    );
    focus(&view, cx, "discover-retry");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(events.borrow().as_slice(), [DiscoverViewEvent::Refresh]);
}

#[gpui::test]
fn results_are_kept_until_what_they_come_from_changes(cx: &mut TestAppContext) {
    use crate::routes::discover::discover_search::tests::repository;
    let directory = || {
        vec![
            Arc::new(repository("acme", "alpha", "")),
            Arc::new(repository("acme", "beta", "")),
        ]
    };
    let (view, picks, sources, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(catalog(&[]), cx);
        picks.receive_directory(directory(), cx);
    });
    let results = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        view.update(cx, |view, cx| view.results(cx))
    };
    let names = |results: &[DiscoverResult]| -> Vec<String> {
        results.iter().map(|result| result.name.clone()).collect()
    };
    let popular = results(cx);
    assert_eq!(names(&popular), ["alpha", "beta"]);

    let key = popular[0].key.clone();
    picks.update(cx, |picks, cx| picks.open_detail(key, cx));
    assert!(Rc::ptr_eq(&popular, &results(cx)), "a detail opening");
    picks.update(cx, |picks, cx| {
        picks.close_detail(cx);
        picks.mark_copied("claude plugin install alpha".to_owned(), cx);
    });
    assert!(Rc::ptr_eq(&popular, &results(cx)), "a detail closing");

    picks.update(cx, |picks, cx| {
        picks.select_sort(runtime::discovery::PopularSort::MostStars, cx);
    });
    let sorted = results(cx);
    assert!(!Rc::ptr_eq(&popular, &sorted), "a sort");

    picks.update(cx, |picks, cx| picks.set_query("beta", cx));
    let found = results(cx);
    assert_eq!(names(&found), ["beta"]);

    picks.update(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("beta-notes", "Beta notes", CatalogCategory::Writing)]),
            cx,
        );
    });
    let with_pick = results(cx);
    assert_eq!(names(&with_pick), ["Beta notes", "beta"]);

    picks.update(cx, |picks, cx| {
        picks.receive_directory(vec![Arc::new(repository("acme", "beta-two", ""))], cx);
    });
    let relisted = results(cx);
    assert_eq!(names(&relisted), ["Beta notes", "beta-two"]);

    sources.update(cx, |_, cx| cx.notify());
    assert!(
        Rc::ptr_eq(&relisted, &results(cx)),
        "the sources changing nothing but checks in flight"
    );

    sources.update(cx, |sources, cx| {
        sources.receive(Ok(vec![pick_status("beta-notes")]), cx);
    });
    assert!(!Rc::ptr_eq(&relisted, &results(cx)), "the sources");
}

#[gpui::test]
fn a_detail_takes_focus_and_escape_returns_it_to_its_card(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[
                ("notes", "Release notes", CatalogCategory::Writing),
                ("drafts", "Email drafts", CatalogCategory::Writing),
            ]),
            cx,
        );
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-pick-drafts-open");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| matches!(
        picks.selected(),
        Some(Selected::Pick(entry)) if entry.id == name("drafts")
    )));
    let focused = |cx: &mut VisualTestContext, id: &'static str| {
        cx.update(|window, _| desktop_ui::rendered_node(window, SharedString::from(id)).focused())
    };
    assert_eq!(
        focused(cx, "discover-detail-install"),
        Some(true),
        "its action has focus"
    );

    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| picks.selected().is_none()));
    assert_eq!(
        focused(cx, "discover-pick-drafts-open"),
        Some(true),
        "focus returns to the card that opened the detail"
    );
}

#[gpui::test]
fn an_empty_catalog_shows_no_categories(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(catalog(&[]), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-empty").as_deref(),
        Some(NOTHING_HERE)
    );
    let categories = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &SharedString::from("discover-category-row").into(),
            )
            .is_some()
        })
    };
    assert!(!categories(cx), "no tabs over an empty catalog");

    picks.update(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
        picks.select_category(CatalogCategory::Data, cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-empty").as_deref(),
        Some(NOTHING_HERE)
    );
    assert!(categories(cx), "an empty category keeps its tabs");
}

#[gpui::test]
fn show_more_picks_moves_focus_to_the_first_new_card(cx: &mut TestAppContext) {
    let ids: Vec<String> = (0..=MAX_CARDS)
        .map(|index| format!("pick-{index}"))
        .collect();
    let entries: Vec<(&str, &str, CatalogCategory)> = ids
        .iter()
        .map(|id| (id.as_str(), id.as_str(), CatalogCategory::Writing))
        .collect();
    let (view, _, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(catalog(&entries), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-picks-more");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        focused(cx, &format!("discover-pick-pick-{MAX_CARDS}-open")),
        Some(true)
    );
}

#[gpui::test]
fn copy_command_appears_only_for_a_harness_the_user_has(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(marketplace("acme"), Vec::new(), cx);
    });
    redraw(&view, cx);
    let button = "discover-plugin-from-npm-copy";
    let present = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &SharedString::from(button).into()).is_some()
        })
    };
    assert!(
        !present(cx),
        "no Claude Code here, so no way forward to offer"
    );

    picks.update(cx, |picks, cx| {
        picks.set_harnesses(vec![domain::harness::HarnessId::ClaudeCode], cx);
    });
    redraw(&view, cx);
    assert_eq!(label_of(cx, button).as_deref(), Some(COPY_COMMAND));
    focus(&view, cx, button);
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(label_of(cx, button).as_deref(), Some(COPIED));
    assert_eq!(focused(cx, button), Some(true), "focus stays on it");
    let copied = cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(
        copied.as_deref(),
        Some("claude plugin install from-npm --marketplace https://github.com/acme/plugins")
    );
}

#[gpui::test]
fn an_already_added_pick_shows_added(cx: &mut TestAppContext) {
    let (view, _, sources, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
    });
    sources.update(cx, |sources, cx| {
        sources.receive(Ok(vec![pick_status("notes")]), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-pick-notes-added").as_deref(),
        Some(ADDED)
    );
}

#[gpui::test]
fn the_refresh_control_is_keyboard_reachable(cx: &mut TestAppContext) {
    let (view, _, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
        assert!(picks.begin_refresh(cx));
        picks.receive_refresh(Err(RefreshFailure::Offline), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-refresh");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(events.borrow().as_slice(), [DiscoverViewEvent::Refresh]);
}

#[gpui::test]
fn a_refresh_removing_the_open_pick_releases_its_focus(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[
                ("notes", "Release notes", CatalogCategory::Writing),
                ("drafts", "Email drafts", CatalogCategory::Writing),
            ]),
            cx,
        );
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-pick-drafts-open");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    picks.update(cx, |picks, cx| {
        assert!(picks.begin_refresh(cx));
        picks.receive_refresh(
            Ok(catalog(&[(
                "notes",
                "Release notes",
                CatalogCategory::Writing,
            )])),
            cx,
        );
    });
    redraw(&view, cx);
    view.read_with(cx, |view, _| {
        assert!(view.opened_from.is_none());
        assert!(!view.item_focus.contains_key("drafts"));
    });
}

pub(crate) fn marketplace(name: &str) -> Arc<Marketplace> {
    let catalog = format!(
        r#"{{"name": "{name}", "plugins": [
                {{"name": "release-tools", "source": "./plugins/release-tools",
                  "description": "Release notes and tags"}},
                {{"name": "from-npm", "source": {{"source": "npm", "package": "@acme/x"}}}}]}}"#
    );
    Arc::new(Marketplace {
        source: domain::upstream::ProposedSource::parse(
            "https://github.com/acme/plugins",
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        commit: domain::upstream::CommitId::parse(&"a".repeat(40))
            .unwrap_or_else(|error| panic!("{error}")),
        catalog: harnesses::marketplace::catalog::parse_catalog(
            catalog.as_bytes(),
            "github.com/acme/plugins",
        )
        .unwrap_or_else(|error| panic!("{error}")),
        harness: domain::harness::HarnessId::ClaudeCode,
        anonymous: false,
    })
}

#[gpui::test]
fn a_marketplace_scope_lists_its_plugins(cx: &mut TestAppContext) {
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
        picks.show_marketplace(marketplace("claude-plugins-official"), Vec::new(), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-title").as_deref(),
        Some("acme/plugins")
    );
    assert_eq!(
        label_of(cx, "discover-plugin-release-tools-install").as_deref(),
        Some("Install release-tools")
    );
    assert_eq!(
        label_of(cx, "discover-plugin-from-npm-fit").as_deref(),
        Some("Needs Claude Code"),
        "an npm plugin says what it needs, with no Install"
    );
    assert_eq!(
        description_of(cx, "discover-plugin-from-npm-fit").as_deref(),
        Some("From an npm package"),
        "the reason reaches VoiceOver, not only the tooltip"
    );
    assert_eq!(
        description_of(cx, "discover-marketplace-flag-0-pill").as_deref(),
        Some("Named like claude-plugins-official. Its name claims to be official")
    );
    assert_eq!(
        label_of(cx, "discover-marketplace-flag-0-pill").as_deref(),
        Some(crate::routes::discover::discover_presenters::LOOKALIKE)
    );
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &SharedString::from("discover-marketplace-flag-1-pill").into(),
        )
        .is_none()),
        "a name flagged twice shows one pill"
    );
    focus(&view, cx, "discover-plugin-release-tools-install");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallPlugin(plugin)] if plugin.plugin.as_str() == "release-tools"
        ),
        "{:?}",
        events.borrow()
    );
    picks.update(cx, DiscoverPicks::leave_marketplace);
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-page-heading").as_deref(),
        Some("Discover"),
        "back on Discover itself: its title, not crumbs"
    );
}

#[gpui::test]
fn a_marketplace_from_a_flagged_result_keeps_its_flags(cx: &mut TestAppContext) {
    let owner = CatalogFlag::LookalikeOwner {
        known: "anthropics".into(),
    };
    let shown = marketplace("claude-plugins-official");
    let mut flags = shown.catalog.flags.clone();
    flags.push(owner.clone());
    let (view, _, _, events, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(Arc::clone(&shown), flags, cx);
    });
    redraw(&view, cx);
    assert_eq!(
        description_of(cx, "discover-marketplace-flag-0-pill").as_deref(),
        Some(
            "Named like claude-plugins-official. Its name claims to be official. \
                 Owner looks like anthropics"
        ),
        "each reason once, though the result's flags repeat the catalog's"
    );
    focus(&view, cx, "discover-plugin-release-tools-install");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallPlugin(plugin)] if plugin.flags.contains(&owner)
        ),
        "{:?}",
        events.borrow()
    );
}

#[gpui::test]
fn focus_enters_a_marketplace_and_returns_to_the_picks_on_leaving(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
    });
    redraw(&view, cx);
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(marketplace("acme-tools"), Vec::new(), cx);
    });
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-plugin-release-tools-open"),
        Some(true),
        "focus lands on the first plugin, not a hidden control"
    );
    picks.update(cx, DiscoverPicks::leave_marketplace);
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-page-heading").as_deref(),
        Some("Discover"),
        "back on Discover itself: its title, not crumbs"
    );
    assert_eq!(focused(cx, "discover-pick-notes-open"), Some(true));

    picks.update(cx, |picks, cx| {
        picks.show_marketplace(marketplace("acme-tools"), Vec::new(), cx);
    });
    redraw(&view, cx);
    redraw(&view, cx);
    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_none()));
    assert_eq!(focused(cx, "discover-pick-notes-open"), Some(true));
}

#[gpui::test]
fn plugin_cards_show_a_page_at_a_time(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(
            super::super::discover_picks::tests::marketplace(MAX_CARDS + 2),
            Vec::new(),
            cx,
        );
    });
    redraw(&view, cx);
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.shown().len()),
        MAX_CARDS
    );
    assert_eq!(
        label_of(cx, "discover-plugins-more").as_deref(),
        Some("Show 2 more")
    );
    focus(&view, cx, "discover-plugins-more");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.shown().len()),
        MAX_CARDS + 2
    );
    assert_eq!(
        focused(cx, &format!("discover-plugin-tool-{MAX_CARDS}-open")),
        Some(true)
    );
}

#[gpui::test]
fn a_plugin_added_through_another_catalog_shows_added(cx: &mut TestAppContext) {
    let shown = marketplace("acme-tools");
    let (view, picks, sources, _, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(Arc::clone(&shown), Vec::new(), cx);
    });
    let plugin = shown
        .catalog
        .plugin(&name("release-tools"))
        .unwrap_or_else(|| panic!("listed"));
    let Some(domain::upstream::UpstreamSourceKind::Marketplace {
        plugin: plugin_name,
        location,
        ..
    }) = super::super::discover_presenters::plugin_kind(&shown, plugin)
    else {
        panic!("a fetchable plugin");
    };
    let mut status = crate::routes::discover::sources::sources_state::tests::status(None);
    status.source.kind = domain::upstream::UpstreamSourceKind::Marketplace {
        catalog: domain::upstream::ProposedSource::parse(
            "https://github.com/other/mirror",
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        plugin: plugin_name,
        location,
        definition: None,
    };
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![status]), cx));
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-plugin-release-tools-added").as_deref(),
        Some(ADDED)
    );

    picks.update(cx, |picks, cx| {
        picks.show_marketplace(remote_plugin_marketplace(), Vec::new(), cx);
        picks.open_detail("remote-tool".into(), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-detail-address").as_deref(),
        Some("Open in browser: github.com/other/tools")
    );
}

#[gpui::test]
fn a_moved_plugin_shows_install_not_added(cx: &mut TestAppContext) {
    let shown = marketplace("acme-tools");
    let (view, _, sources, _, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(Arc::clone(&shown), Vec::new(), cx);
    });
    let plugin = shown
        .catalog
        .plugin(&name("release-tools"))
        .unwrap_or_else(|| panic!("listed"));
    let kind = super::super::discover_presenters::plugin_kind(&shown, plugin)
        .unwrap_or_else(|| panic!("a fetchable plugin"));
    let mut moved = crate::routes::discover::sources::sources_state::tests::status(Some(
        crate::routes::discover::sources::sources_state::tests::check(
            None,
            Some(engine::upstream::UpdateCheckErrorKind::Moved),
        ),
    ));
    moved.source.kind = kind;
    let mut followed = moved.clone();
    followed.last_check = None;
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![followed]), cx));
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-plugin-release-tools-added").as_deref(),
        Some(ADDED)
    );
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![moved]), cx));
    redraw(&view, cx);
    assert!(
        cx.update(|window, _| gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from(SharedString::from("discover-plugin-release-tools-added")),
        )
        .is_none()),
        "a moved plugin is not \"Added\""
    );
    assert_eq!(
        label_of(cx, "discover-plugin-release-tools-install").as_deref(),
        Some("Install release-tools")
    );
}

fn remote_plugin_marketplace() -> Arc<Marketplace> {
    let catalog = r#"{"name": "acme", "plugins": [
            {"name": "remote-tool", "description": "Tools",
             "source": {"source": "github", "repo": "other/tools"}}]}"#;
    Arc::new(Marketplace {
        source: domain::upstream::ProposedSource::parse(
            "https://github.com/acme/plugins",
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        commit: domain::upstream::CommitId::parse(&"a".repeat(40))
            .unwrap_or_else(|error| panic!("{error}")),
        catalog: harnesses::marketplace::catalog::parse_catalog(
            catalog.as_bytes(),
            "github.com/acme/plugins",
        )
        .unwrap_or_else(|error| panic!("{error}")),
        harness: domain::harness::HarnessId::ClaudeCode,
        anonymous: false,
    })
}

#[gpui::test]
fn picks_that_could_not_load_offer_retry_instead_of_a_skeleton(cx: &mut TestAppContext) {
    let (view, _, _, events, cx) = view(cx, |picks, cx| {
        assert!(picks.begin_first_load());
        picks.receive_refresh(Err(RefreshFailure::Failed), cx);
    });
    redraw(&view, cx);
    let loading = cx.update(|window, _| {
        gpui_base::test_support::find(window, &[], &SharedString::from("discover-loading").into())
            .is_some()
    });
    assert!(!loading, "no skeleton once the load has failed");
    assert_eq!(
        label_of(cx, "discover-refresh-failed").as_deref(),
        Some(COULDNT_LOAD)
    );
    focus(&view, cx, "discover-retry");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(events.borrow().as_slice(), [DiscoverViewEvent::Refresh]);
}

#[gpui::test]
fn a_search_detail_restored_before_ranking_stays_open(cx: &mut TestAppContext) {
    use crate::routes::discover::discover_search::tests::repository;
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(catalog(&[]), cx);
        picks.receive_directory(
            vec![
                Arc::new(repository("acme", "alpha", "")),
                Arc::new(repository("acme", "beta", "")),
            ],
            cx,
        );
    });
    cx.run_until_parked();
    let beta = view.update(cx, |view, cx| view.results(cx))[1].key.clone();
    picks.update(cx, |picks, cx| {
        picks.set_query("beta", cx);
        picks.open_detail(beta.clone(), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.selected_key().map(str::to_owned)),
        Some(beta.clone())
    );
    cx.run_until_parked();
    redraw(&view, cx);
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.selected_key().map(str::to_owned)),
        Some(beta)
    );
}

#[gpui::test]
fn a_pick_named_like_a_library_skill_is_in_your_library(cx: &mut TestAppContext) {
    use crate::routes::discover::discover_search::tests::library_skills;
    let (view, picks, sources, events, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(
            catalog(&[("notes", "Release notes", CatalogCategory::Writing)]),
            cx,
        );
    });
    let present = |cx: &mut VisualTestContext, id: &'static str| {
        cx.update(|window, _| {
            gpui_base::test_support::find(window, &[], &SharedString::from(id).into()).is_some()
        })
    };
    redraw(&view, cx);
    assert!(present(cx, "discover-pick-notes-install"));
    sources.update(cx, |sources, cx| {
        sources.show_skills(
            std::sync::Arc::new(library_skills(&[(
                "resource-notes",
                "release-notes",
                "release-notes",
            )])),
            cx,
        );
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-pick-notes-in-library").as_deref(),
        Some(IN_YOUR_LIBRARY)
    );
    assert!(
        !present(cx, "discover-pick-notes-install"),
        "the card has no Install"
    );

    picks.update(cx, |picks, cx| picks.open_detail("notes".into(), cx));
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-install-target").as_deref(),
        Some(NAME_IN_LIBRARY)
    );
    focus(&view, cx, "discover-detail-open-library");
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::OpenInLibrary(resource)] if resource.as_str() == "resource-notes"
        ),
        "{:?}",
        events.borrow()
    );
    events.borrow_mut().clear();
    focus(&view, cx, "discover-detail-install");
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::Install(entry)] if entry.id == name("notes")
        ),
        "{:?}",
        events.borrow()
    );
}

/// A plugin source the Library holds from `catalog` (a marketplace repository).
fn plugin_status(catalog: &str, plugin: &str) -> engine::upstream::UpstreamSourceStatus {
    let mut status = crate::routes::discover::sources::sources_state::tests::status(None);
    let catalog = domain::upstream::ProposedSource::parse(catalog, None, None)
        .unwrap_or_else(|error| panic!("{error}"));
    status.source.kind = domain::upstream::UpstreamSourceKind::Marketplace {
        location: catalog.clone(),
        catalog,
        plugin: name(plugin),
        definition: None,
    };
    status
}

#[gpui::test]
fn remove_shows_while_the_library_holds_a_plugin_from_the_marketplace(cx: &mut TestAppContext) {
    let (view, _, sources, events, cx) = view(cx, |picks, cx| {
        picks.show_marketplace(marketplace("acme"), Vec::new(), cx);
    });
    let shown = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            gpui_base::test_support::find(
                window,
                &[],
                &SharedString::from("discover-marketplace-remove").into(),
            )
            .is_some()
        })
    };
    sources.update(cx, |sources, cx| {
        sources.receive(
            Ok(vec![plugin_status(
                "https://github.com/other/plugins",
                "tools",
            )]),
            cx,
        );
    });
    redraw(&view, cx);
    assert!(
        !shown(cx),
        "nothing from this marketplace is in the Library"
    );

    sources.update(cx, |sources, cx| {
        sources.receive(
            Ok(vec![plugin_status(
                "https://github.com/acme/plugins",
                "release-tools",
            )]),
            cx,
        );
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-marketplace-remove").as_deref(),
        Some("Remove github.com/acme/plugins and its plugins"),
        "named by the marketplace's repository, never a name its catalog gives itself"
    );
    focus(&view, cx, "discover-marketplace-remove");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::RemoveMarketplace(catalog)]
                if catalog.url.identity() == "github.com/acme/plugins"
        ),
        "{:?}",
        events.borrow()
    );
}
