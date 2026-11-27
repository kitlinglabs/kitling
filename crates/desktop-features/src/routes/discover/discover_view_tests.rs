use super::super::discover_picks::tests::{catalog, name};
use super::*;
use desktop_app::catalog::RefreshFailure;
use gpui::{TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

/// The view, its state, the events it emitted, and the window's context.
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

/// A source installed from the pick `id`.
pub(crate) fn pick_status(id: &str) -> engine::upstream::UpstreamSourceStatus {
    let mut status = crate::routes::library::sources_state::tests::status(None);
    status.source.kind = domain::upstream::UpstreamSourceKind::KitlingCatalog { entry: name(id) };
    status
}

pub(crate) fn redraw(view: &Entity<DiscoverView>, cx: &mut VisualTestContext) {
    view.update(cx, |_, cx| cx.notify());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Moves keyboard focus with Tab until the control `id` has it.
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

/// Skeleton cards until the catalog is read; then cards whose Install is a named button
/// that Enter activates, opening the Install sheet for that pick.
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
        Some("Release notes, Release notes in one line., MIT · reviewed Oct 30, 2026"),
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

/// Offline keeps the picks with one muted line; a failed refresh offers Retry; an empty
/// category says so; an installed pick shows "Added" instead of Install.
#[gpui::test]
fn states_replace_one_line(cx: &mut TestAppContext) {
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

/// The results are computed again only when something they are computed from changes: a
/// detail opening keeps them; a sort, a search, a new catalog, or a new directory replaces
/// them.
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
        picks.mark_copied("alpha", cx);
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

/// Opening a pick moves focus to the detail's first control; Escape closes it and returns
/// focus to the card that opened it. On the detail, Install is the primary action.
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

/// With no pick anywhere, categories have nothing to filter: one line, no tabs. A single
/// empty category keeps them.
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

/// Show more under the picks works from the keyboard and focus lands on the first new card.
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

/// A plugin only a harness's installer can take offers its commands to copy when this user
/// has that harness, and no button when they do not. The button keeps focus and says so.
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

/// A refused second install (already added) marks the pick added.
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

/// ⟳ is a Tab stop whenever the picks are shown (offline too), and fetches.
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

/// A refresh that removes the open pick closes its detail without leaving focus on the
/// Back button, and forgets the removed card.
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

/// A marketplace from Add from Git, as Discover shows it.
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

/// Scoped to a marketplace, the page is headed by its repository and lists its plugins as
/// cards: an npm plugin says what it needs, Install opens the sheet for that plugin, a
/// lookalike name is flagged, and Back returns to the picks.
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
        Some("⚑ Lookalike")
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

/// A marketplace opened from a flagged result keeps the result's flags: one "⚑ Lookalike"
/// in its header, each reason once (its catalog's and the result's), and Install on its
/// plugins carries them to the Install sheet.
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

/// Add from Git hands a marketplace to Discover: focus lands on its first plugin card.
/// "Kitling picks" goes back with focus on the first pick card, and Escape with no detail
/// open leaves the marketplace too.
#[gpui::test]
fn focus_follows_the_marketplace_scope(cx: &mut TestAppContext) {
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

/// A marketplace shows at most `MAX_CARDS` plugin cards; Show more reveals the next ones and
/// moves focus to the first of them.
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

/// A plugin the Library already has through another catalog shows "Added"; a plugin
/// from another repository shows that address on its detail, and its Show details carry
/// the honesty line.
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
    let mut status = crate::routes::library::sources_state::tests::status(None);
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

/// A plugin whose source was found moved to another repository is not "Added": it shows
/// Install, which replaces the moved source.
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
    let mut moved = crate::routes::library::sources_state::tests::status(Some(
        crate::routes::library::sources_state::tests::check(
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

/// A marketplace whose one plugin lives in another repository.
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

/// Picks that could not be read at all (no catalog service, or its read failed) never show
/// skeleton cards forever: one line says they couldn't load, with Retry, and Retry asks again.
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

/// A search's detail restored (from history) before its ranking lands stays open: the last
/// results are not yet the ones it belongs to.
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

/// A pick whose name a Skill of the Library has, though no source of the Library holds it (one
/// adopted from an AI tool's folder): its card says "In your Library" in Install's place; its
/// page leads with Open in Library and still offers Install, whose install asks Keep yours or
/// Replace before anything is added.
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
    let epoch = sources.read_with(cx, |sources, _| sources.epoch());
    sources.update(cx, |sources, cx| {
        sources.receive_skills_at(
            epoch,
            Ok(library_skills(&[(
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
