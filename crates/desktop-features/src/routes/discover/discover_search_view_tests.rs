use super::super::discover_picks::DiscoverPicks;
use super::super::discover_picks::tests::catalog;
use super::super::discover_presenters::{ADDED, NO_MATCHES_HINT, no_matches_title};
use super::super::discover_search::ResultFilter;
use super::super::discover_search::tests::{release_marketplace, repository};
use super::super::discover_view::tests::{description_of, focus, focused, label_of, redraw, view};
use super::*;
use crate::routes::library::sources_state::tests::status;
use domain::catalog::CatalogCategory;
use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
use gpui_component::input::InputEvent;

/// Puts `query` in the search field as one keystroke would, without waiting for typing to pause.
fn press_query(view: &Entity<DiscoverView>, cx: &mut VisualTestContext, query: &str) {
    let query = query.to_owned();
    view.update_in(cx, |view, window, cx| {
        view.search.update(cx, |field, cx| {
            field.set_value(query.clone(), window, cx);
            cx.emit(InputEvent::Change);
        });
    });
    cx.run_until_parked();
}

/// Types `query` into the search field and lets typing pause, so the search runs, and lets
/// its background ranking land.
fn type_query(view: &Entity<DiscoverView>, cx: &mut VisualTestContext, query: &str) {
    press_query(view, cx, query);
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    cx.run_until_parked();
    redraw(view, cx);
    cx.run_until_parked();
    redraw(view, cx);
}

/// Ranking runs in the background: the draw after a query starts it, and its results show once
/// it has run. Until then nothing claims "No matches".
#[gpui::test]
fn search_results_arrive_from_the_background(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    picks.update(cx, |picks, cx| picks.set_query("notes", cx));
    redraw(&view, cx);
    assert!(
        !present(cx, "discover-result-pick-notes-open"),
        "the ranking has not run yet"
    );
    assert!(!present(cx, "discover-no-matches"));
    cx.run_until_parked();
    redraw(&view, cx);
    assert!(present(cx, "discover-result-pick-notes-open"));
}

/// A newer query supersedes one still ranking: only the newer one's results show, whichever
/// ranking finishes last.
#[gpui::test]
fn a_newer_query_supersedes_one_still_ranking(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    picks.update(cx, |picks, cx| picks.set_query("drafts", cx));
    redraw(&view, cx);
    picks.update(cx, |picks, cx| picks.set_query("tags", cx));
    redraw(&view, cx);
    cx.run_until_parked();
    redraw(&view, cx);
    assert!(present(cx, "discover-result-pick-tags-open"));
    assert!(!present(cx, "discover-result-pick-drafts-open"));
    // While the next query ranks, the last results stay rather than flash empty.
    picks.update(cx, |picks, cx| picks.set_query("email", cx));
    redraw(&view, cx);
    assert!(present(cx, "discover-result-pick-tags-open"));
    cx.run_until_parked();
    redraw(&view, cx);
    assert!(present(cx, "discover-result-pick-drafts-open"));
    assert!(!present(cx, "discover-result-pick-tags-open"));
}

/// A burst of keystrokes searches for its first and then only its last words, once typing
/// pauses, so the results are not ranked again for every key.
#[gpui::test]
fn a_burst_of_keystrokes_searches_once_typing_pauses(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    let query =
        |cx: &mut VisualTestContext| picks.read_with(cx, |picks, _| picks.query().to_owned());
    press_query(&view, cx, "r");
    assert_eq!(query(cx), "r", "the first key does not wait");
    press_query(&view, cx, "re");
    press_query(&view, cx, "rel");
    assert_eq!(query(cx), "r", "the rest of the burst waits");
    redraw(&view, cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view.search.read(cx).value().to_string()),
        "rel",
        "a render during the burst keeps what was typed"
    );
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    cx.run_until_parked();
    assert_eq!(query(cx), "rel", "the last key searches once typing pauses");
}

/// Leaving the search while keystrokes still wait for the debounce drops them: they do not
/// start the search again once typing would have paused.
#[gpui::test]
fn leaving_a_search_drops_keystrokes_still_waiting(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    press_query(&view, cx, "r");
    press_query(&view, cx, "re");
    picks.update(cx, DiscoverPicks::clear_query);
    cx.run_until_parked();
    cx.executor().advance_clock(crate::debounce::INPUT_DEBOUNCE);
    cx.run_until_parked();
    assert!(
        !picks.read_with(cx, |picks, _| picks.searching()),
        "back to the picks"
    );
    assert_eq!(
        view.read_with(cx, |view, cx| view.search.read(cx).value().to_string()),
        "",
        "the field is emptied"
    );
}

fn present(cx: &mut VisualTestContext, id: &str) -> bool {
    cx.update(|window, _| {
        gpui_base::test_support::find(
            window,
            &[],
            &gpui::ElementId::from(SharedString::from(id.to_owned())),
        )
        .is_some()
    })
}

fn two_picks(picks: &mut DiscoverPicks, cx: &mut Context<DiscoverPicks>) {
    picks.receive_catalog(
        catalog(&[
            ("notes", "Release notes", CatalogCategory::Writing),
            ("drafts", "Email drafts", CatalogCategory::Writing),
            ("tags", "Release tags", CatalogCategory::Coding),
        ]),
        cx,
    );
}

/// In a search ⟳ is hidden; Enter in the field moves to the first result, ← and → move between
/// cards and ↑ and ↓ between rows of the grid (staying put at its edges), and Escape leaves the
/// search for the picks with the field emptied.
#[gpui::test]
fn search_keys_move_through_results_and_escape_leaves(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, two_picks);
    redraw(&view, cx);
    assert!(present(cx, "discover-refresh"));
    type_query(&view, cx, "release");
    assert!(
        !present(cx, "discover-refresh"),
        "⟳ is hidden while searching"
    );
    view.update_in(cx, |view, window, cx| {
        view.search.read(cx).focus_handle(cx).focus(window, cx);
    });
    cx.simulate_keystrokes("enter");
    redraw(&view, cx);
    assert_eq!(focused(cx, "discover-result-pick-notes-open"), Some(true));
    cx.simulate_keystrokes("down");
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-result-pick-notes-open"),
        Some(true),
        "one row of cards: ↓ has nowhere to go"
    );
    cx.simulate_keystrokes("right");
    redraw(&view, cx);
    assert_eq!(focused(cx, "discover-result-pick-tags-open"), Some(true));
    cx.simulate_keystrokes("right");
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-result-pick-tags-open"),
        Some(true),
        "the last card stays"
    );
    cx.simulate_keystrokes("left");
    redraw(&view, cx);
    assert_eq!(focused(cx, "discover-result-pick-notes-open"), Some(true));
    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| !picks.searching()));
    assert!(
        present(cx, "discover-pick-notes-open"),
        "the picks are back"
    );
    assert!(view.read_with(cx, |view, cx| view.search.read(cx).value().is_empty()));
}

/// The filter shows one kind of result at a time, and with none of that kind says so with a
/// way back to every kind. Emptying the field shows every kind again.
#[gpui::test]
fn the_filter_shows_one_kind_at_a_time(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    picks.update(cx, |picks, cx| {
        picks.receive_directory(
            vec![Arc::new(repository("acme", "release-kit", "Release tools"))],
            cx,
        );
    });
    type_query(&view, cx, "release");
    let collection = "discover-result-repository-acme/release-kit-open";
    assert!(present(cx, "discover-result-pick-notes-open"));
    assert!(present(cx, collection));
    let filter = |cx: &mut VisualTestContext, filter: ResultFilter| {
        picks.update(cx, |picks, cx| picks.select_filter(filter, cx));
        redraw(&view, cx);
        cx.run_until_parked();
        redraw(&view, cx);
    };
    filter(cx, ResultFilter::Collections);
    assert!(!present(cx, "discover-result-pick-notes-open"));
    assert!(present(cx, collection));
    assert_eq!(
        label_of(cx, "discover-result-count").as_deref(),
        Some("1 result for “release”")
    );
    filter(cx, ResultFilter::Skills);
    assert!(present(cx, "discover-result-pick-notes-open"));
    assert!(!present(cx, collection));
    type_query(&view, cx, "zzzzzz");
    assert_eq!(
        label_of(cx, "discover-no-matches"),
        Some(format!(
            "{}. {NO_MATCHES_HINT}",
            no_matches_title("skills", "zzzzzz")
        ))
    );
    assert!(
        present(cx, "discover-results-header"),
        "the filter stays to change"
    );
    focus(&view, cx, "discover-show-all");
    desktop_ui::press(cx, "enter");
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.filter()),
        ResultFilter::All
    );
    picks.update(cx, |picks, cx| {
        picks.select_filter(ResultFilter::Collections, cx);
        picks.clear_query(cx);
        assert_eq!(
            picks.filter(),
            ResultFilter::All,
            "a new search shows every kind"
        );
    });
}

/// The field searches from inside a collection too: words typed there leave it for the search.
/// Opening a collection empties the field, which leaves it be.
#[gpui::test]
fn typing_inside_a_collection_searches(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    type_query(&view, cx, "release");
    picks.update(cx, |picks, cx| {
        picks.show_marketplace(release_marketplace(), Vec::new(), cx);
    });
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(
        view.read_with(cx, |view, cx| view.search.read(cx).value().is_empty()),
        "the marketplace's page holds no search"
    );
    assert!(picks.read_with(cx, |picks, _| picks.marketplace().is_some()));
    type_query(&view, cx, "notes");
    assert!(picks.read_with(cx, |picks, _| picks.searching()
        && picks.marketplace().is_none()));
    assert!(present(cx, "discover-result-pick-notes-open"));
}

/// Search is local, so "No matches" shows at once, with nothing waiting and no way to search
/// further; matching words find the picks and the directory.
#[gpui::test]
fn no_matches_shows_at_once_and_matches_are_local(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, two_picks);
    picks.update(cx, |picks, cx| {
        picks.receive_directory(
            vec![Arc::new(repository("acme", "release-kit", "Release tools"))],
            cx,
        );
    });
    type_query(&view, cx, "zzzzzz");
    assert_eq!(
        label_of(cx, "discover-no-matches"),
        Some(format!(
            "{}. {NO_MATCHES_HINT}",
            no_matches_title("skills", "zzzzzz")
        ))
    );
    type_query(&view, cx, "release");
    assert!(!present(cx, "discover-no-matches"));
    assert!(present(cx, "discover-result-pick-notes-open"));
    assert!(present(
        cx,
        "discover-result-repository-acme/release-kit-open"
    ));
}

/// A directory result: a row shows the repository and its owner, a
/// lookalike owner is flagged once (its reason the pill's tooltip and description, on the
/// row and the detail), and the detail shows the description and a source link. Install asks for the anonymous
/// fetch with the flags; it shows busy while that runs, a failure shows inline with Retry,
/// and one the Library follows shows "Added" with focus on Back.
#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "one walk through a result, row to detail to install"
)]
fn a_directory_result_is_flagged_detailed_and_installed(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, sources, events, cx) = view(cx, two_picks);
    picks.update(cx, |picks, cx| {
        picks.receive_directory(
            vec![
                Arc::new(runtime::discovery::DirectoryEntry {
                    kind: runtime::discovery::EntryKind::Skill,
                    ..repository("anthrop1cs", "skills", "Official \u{202e}skills")
                }),
                Arc::new(repository("acme", "agent-skills", "Skills for agents")),
            ],
            cx,
        );
    });
    type_query(&view, cx, "skills");
    let row = "discover-result-repository-anthrop1cs/skills";
    assert_eq!(
        label_of(cx, &format!("{row}-open")).as_deref(),
        Some("skills, anthrop1cs/skills")
    );
    assert_eq!(
        label_of(cx, &format!("{row}-flag-0-pill")).as_deref(),
        Some("⚑ Lookalike")
    );
    assert_eq!(
        description_of(cx, &format!("{row}-flag-0-pill")).as_deref(),
        Some("Owner looks like anthropics")
    );
    assert!(!present(
        cx,
        "discover-result-repository-acme/agent-skills-flag-0-pill"
    ));

    focus(&view, cx, Box::leak(format!("{row}-open").into_boxed_str()));
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(focused(cx, "discover-detail-install"), Some(true));
    assert_eq!(
        label_of(cx, "discover-detail-address").as_deref(),
        Some("Open in browser: github.com/anthrop1cs/skills")
    );
    assert!(
        !present(cx, "discover-details"),
        "a detail has no Show details"
    );
    // The address opens the source's page, from the keyboard too.
    focus(&view, cx, "discover-detail-address");
    desktop_ui::press(cx, "enter");
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://github.com/anthrop1cs/skills")
    );
    assert_eq!(
        description_of(cx, "discover-detail-flag-0-pill").as_deref(),
        Some("Owner looks like anthropics")
    );
    focus(&view, cx, "discover-detail-install");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    let key = "repository-anthrop1cs/skills".to_owned();
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallRepository(install)]
                if install.key == key
                    && install.source.url.as_str() == "https://github.com/anthrop1cs/skills"
                    && install.source.reference.is_none() && install.source.path.is_none()
                    && install.flags == [engine::marketplace::CatalogFlag::LookalikeOwner {
                        known: "anthropics".into()
                    }]
        ),
        "{:?}",
        events.borrow()
    );
    let fetch = picks.update(cx, |picks, cx| {
        picks
            .begin_install(&key, cx)
            .unwrap_or_else(|| panic!("the fetch did not start"))
    });
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-detail-install"),
        Some(true),
        "busy keeps focus"
    );
    picks.update(cx, |picks, cx| {
        picks.install_failed(
            &fetch,
            "Repository not found".into(),
            Some(Recovery::Retry),
            cx,
        );
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-install-failed").as_deref(),
        Some("Repository not found")
    );
    events.borrow_mut().clear();
    focus(&view, cx, "discover-install-recovery");
    desktop_ui::press(cx, "enter");
    assert!(matches!(
        events.borrow().as_slice(),
        [DiscoverViewEvent::InstallRepository(install)] if install.key == key
    ));

    focus(&view, cx, "discover-detail-install");
    let mut followed = status(None);
    followed.source.kind =
        domain::upstream::ProposedSource::parse("https://github.com/anthrop1cs/skills", None, None)
            .unwrap_or_else(|error| panic!("{error}"))
            .kind();
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![followed]), cx));
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-detail-open-library"),
        Some(true),
        "the detail stays, Install becomes Open in Library, and keeps its focus"
    );
    events.borrow_mut().clear();
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::OpenInLibrary(resource)]
                if *resource == desktop_app::test_id::<domain::identifiers::ResourceId>("release-notes")
        ),
        "{:?}",
        events.borrow()
    );
    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    assert_eq!(
        focused(cx, &format!("{row}-open")),
        Some(true),
        "Escape returns focus to the row"
    );
    assert_eq!(
        label_of(cx, &format!("{row}-added")).as_deref(),
        Some(ADDED)
    );
}

/// A flagged result keeps its flags on every route away from the results: opening a
/// marketplace result carries them to the marketplace's scope, Install on a plugin result to
/// the Install sheet, and a recovery that edits the address to Add from Git.
#[gpui::test]
fn a_flagged_result_carries_its_flags_on(cx: &mut TestAppContext) {
    use engine::marketplace::CatalogFlag;
    let owner = CatalogFlag::LookalikeOwner {
        known: "anthropics".into(),
    };
    let (view, picks, _, events, cx) = view(cx, two_picks);
    let lookalike = Arc::new(runtime::sources::Marketplace {
        source: domain::upstream::ProposedSource::parse(
            "https://github.com/anthrop1cs/plugins",
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{error}")),
        ..(*release_marketplace()).clone()
    });
    picks.update(cx, |picks, cx| {
        picks.receive_followed(vec![Arc::clone(&lookalike)], cx);
    });
    type_query(&view, cx, "acme-tools");
    let key = "discover-result-marketplace-github.com/anthrop1cs/plugins";
    focus(&view, cx, Box::leak(format!("{key}-open").into_boxed_str()));
    // The card itself opens the marketplace's plugins.
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::OpenMarketplace(opened, flags)]
                if Arc::ptr_eq(opened, &lookalike) && flags.contains(&owner)
        ),
        "{:?}",
        events.borrow()
    );

    events.borrow_mut().clear();
    picks.update(cx, DiscoverPicks::close_detail);
    type_query(&view, cx, "tags");
    let plugin = "discover-result-plugin-github.com/anthrop1cs/plugins-release-tools-open";
    focus(&view, cx, plugin);
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    focus(&view, cx, "discover-detail-install");
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallPlugin(plugin)] if plugin.flags.contains(&owner)
        ),
        "{:?}",
        events.borrow()
    );

    events.borrow_mut().clear();
    picks.update(cx, DiscoverPicks::close_detail);
    picks.update(cx, |picks, cx| {
        picks.receive_directory(vec![Arc::new(repository("anthrop1cs", "skills", ""))], cx);
    });
    type_query(&view, cx, "skills");
    focus(
        &view,
        cx,
        "discover-result-repository-anthrop1cs/skills-open",
    );
    // A marketplace's card fetches it to show its plugins; here that fetch fails.
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    events.borrow_mut().clear();
    let result = "repository-anthrop1cs/skills".to_owned();
    picks.update(cx, |picks, cx| {
        let fetch = picks
            .begin_install(&result, cx)
            .unwrap_or_else(|| panic!("the fetch did not start"));
        picks.install_failed(&fetch, "Too large".into(), Some(Recovery::ChooseFolder), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-install-recovery");
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::AddFromGit(install)]
                if install.key == result && install.flags == [owner]
        ),
        "{:?}",
        events.borrow()
    );
}

/// A marketplace result is titled by its catalog's name with its repository under it; the
/// Library's own marketplace catalogs (read from the git cache) are searched too, so a
/// followed marketplace's other plugins are found; a plugin installed from its detail
/// leaves the results, and focus goes back to the list.
#[gpui::test]
fn marketplaces_read_or_followed_are_searched(cx: &mut TestAppContext) {
    let (view, picks, sources, _, cx) = view(cx, two_picks);
    let marketplace = release_marketplace();
    picks.update(cx, |picks, cx| {
        picks.receive_followed(vec![Arc::clone(&marketplace)], cx);
    });
    type_query(&view, cx, "acme-tools");
    let key = "discover-result-marketplace-github.com/acme/plugins";
    assert_eq!(
        label_of(cx, &format!("{key}-open")).as_deref(),
        Some("acme-tools, acme/plugins")
    );
    assert!(
        !present(cx, &format!("{key}-install")),
        "the card opens its plugins: no button of its own"
    );
    type_query(&view, cx, "tags");
    let plugin = "discover-result-plugin-github.com/acme/plugins-release-tools-open";
    assert!(
        present(cx, plugin),
        "a followed marketplace's plugin is found"
    );
    focus(&view, cx, plugin);
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(focused(cx, "discover-detail-install"), Some(true));
    let mut installed = status(None);
    installed.source.kind = super::super::discover_presenters::plugin_kind(
        &marketplace,
        marketplace
            .catalog
            .plugin(&super::super::discover_picks::tests::name("release-tools"))
            .unwrap_or_else(|| panic!("listed")),
    )
    .unwrap_or_else(|| panic!("fetchable"));
    sources.update(cx, |sources, cx| sources.receive(Ok(vec![installed]), cx));
    // The search ranks again in the background with the new sources.
    redraw(&view, cx);
    cx.run_until_parked();
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| !picks.detail_shown()));
    assert!(
        !present(cx, plugin),
        "an installed plugin leaves the results"
    );
    assert_eq!(
        focused(cx, "discover-result-pick-tags-open"),
        Some(true),
        "focus goes back to the list"
    );
}

/// When a Discover item's instructions fail to load, its detail Install button is demoted from
/// primary to neutral so it aligns with "Read its instructions before you install it."
#[test]
fn install_is_demoted_to_neutral_when_instructions_fail_to_load() {
    use super::repository_detail_install_role;
    use crate::routes::discover::discover_picks::InstructionsState;
    use desktop_ui::primitives::button::ButtonRole;

    assert!(matches!(
        repository_detail_install_role(None),
        ButtonRole::Primary
    ));
    assert!(matches!(
        repository_detail_install_role(Some(&InstructionsState::Loading)),
        ButtonRole::Primary
    ));
    assert!(matches!(
        repository_detail_install_role(Some(&InstructionsState::Loaded(Arc::new(
            runtime::discovery::Instructions {
                text: "# Instructions".to_owned(),
                shortened: false,
            },
        )))),
        ButtonRole::Primary
    ));
    assert!(matches!(
        repository_detail_install_role(Some(&InstructionsState::Failed)),
        ButtonRole::Neutral
    ));
}
