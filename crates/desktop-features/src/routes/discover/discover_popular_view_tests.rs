use super::super::discover_picks::{DiscoverPicks, ResultInstall};
use super::super::discover_view::tests::{focus, focused, label_of, redraw, view};
use super::*;
use crate::routes::discover::discover_picks::tests::catalog;
use crate::routes::discover::discover_search::tests::repository;
use domain::catalog::CatalogCategory;
use gpui::{Entity, TestAppContext, VisualTestContext};
use runtime::discovery::parse_directory;
use std::{cell::RefCell, rc::Rc};

const ROW: &str = "discover-result-repository-acme/skills/skills/tdd";
const BUNDLE: &str = "discover-result-bundle-acme/kit";

fn state(cx: &mut TestAppContext, listed: usize) -> Entity<DiscoverPicks> {
    cx.new(|cx| {
        let mut picks = DiscoverPicks::default();
        picks.receive_directory(
            (0..listed)
                .map(|index| Arc::new(repository("acme", &format!("kit-{index}"), "")))
                .collect(),
            cx,
        );
        picks
    })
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

/// A skill alone in its repository, a marketplace, and a repository with two skills.
fn directory() -> Vec<Arc<runtime::discovery::DirectoryEntry>> {
    let skill = |name: &str, repository: &str, installs: u32| {
        format!(
            r#"{{"name":"{name}","owner":"acme","repository":"{repository}",
                 "path":"skills/{name}","description":"","licence":null,"installs":{installs},
                 "stars":1,"active_weeks":1,"updated":null,"created":null}}"#
        )
    };
    parse_directory(
        format!(
            r#"{{"format":"kitling-directory/1","collected":"2026-11-07","entries":[{},{},{},
                {{"kind":"marketplace","name":"plugins","owner":"acme","repository":"plugins",
                 "description":"","licence":null,"installs":null,"stars":1,"active_weeks":1,
                 "updated":null,"created":null}}]}}"#,
            skill("tdd", "skills", 9),
            skill("small", "kit", 3),
            skill("big", "kit", 7),
        )
        .as_bytes(),
    )
}

/// Every card ends the same way: its number on the left and one thing on the right. One skill
/// has Install; a repository of skills, a bundle, and a marketplace stand for several, so they
/// show a chevron and open their own page, where Install all lives.
#[gpui::test]
fn every_card_ends_with_one_action(cx: &mut TestAppContext) {
    let (view, _, _, _, cx) = view(cx, |picks, cx| {
        let mut entries = directory();
        entries.extend(parse_directory(
            br#"{"format":"kitling-directory/1","collected":"2026-11-07","entries":[
                {"kind":"repository","name":"studio","owner":"acme","repository":"studio",
                 "description":"A studio","licence":null,"installs":null,"stars":1,
                 "active_weeks":1,"skills":74,"updated":null,"created":null}]}"#,
        ));
        picks.receive_directory(entries, cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, &format!("{ROW}-install")).as_deref(),
        Some("Install tdd")
    );
    for card in [
        "discover-result-repository-acme/studio",
        BUNDLE,
        "discover-result-repository-acme/plugins",
    ] {
        assert!(present(cx, &format!("{card}-open")), "{card}");
        assert!(
            !present(cx, &format!("{card}-install")),
            "{card}: opens its page, installs nothing from the card"
        );
    }
    assert!(
        label_of(cx, &format!("{BUNDLE}-open"))
            .is_some_and(|label| label.contains("Collection · 2 skills")),
        "a bundle says what it is"
    );
}

/// One page: its title, the picks when there are any, then Popular, with no tabs between.
#[gpui::test]
fn picks_and_popular_share_one_page(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
        picks.receive_catalog(catalog(&[]), cx);
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-page-heading").as_deref(),
        Some("Discover")
    );
    assert!(present(cx, &format!("{ROW}-open")));
    assert!(
        !present(cx, "discover-refresh"),
        "no picks: their section is absent, not empty"
    );
    picks.update(cx, |picks, cx| {
        picks.receive_catalog(catalog(&[("a", "A", CatalogCategory::Writing)]), cx);
    });
    redraw(&view, cx);
    assert!(present(cx, "discover-pick-a-open"));
    assert!(present(cx, "discover-refresh"));
    assert!(
        present(cx, &format!("{ROW}-open")),
        "Popular stays under them"
    );
    assert_eq!(
        label_of(cx, "discover-sort").as_deref(),
        Some("Sort: Most installs")
    );
    // The caveat is a caption under Popular, not the rest of its line.
    let (heading, caveat) = cx.update(|window, _| {
        (
            desktop_ui::rendered_node(window, POPULAR).bounds(),
            desktop_ui::rendered_node(window, "discover-popular-caveat"),
        )
    });
    assert_eq!(caveat.label(), Some(NOT_REVIEWED_BY_KITLING));
    assert!(
        caveat.bounds().top() >= heading.bottom(),
        "{heading:?} {:?}",
        caveat.bounds()
    );
}

/// A pick opens its detail from the shared page, and Back returns to it.
#[gpui::test]
fn a_pick_above_popular_opens_and_stays_open(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
        picks.receive_catalog(catalog(&[("a", "A", CatalogCategory::Writing)]), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-pick-a-open");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| picks.detail_shown()));
    assert!(present(cx, "discover-detail-install"));
}

/// Show more reveals twenty, focus on the first new row, and a new sort starts again.
#[gpui::test]
fn popular_pages_by_twenty_and_a_new_sort_starts_over(cx: &mut TestAppContext) {
    let picks = state(cx, 50);
    picks.update(cx, |picks, cx| {
        assert_eq!(picks.limit(), POPULAR_ROWS);
        picks.show_more(POPULAR_ROWS, cx);
        assert_eq!(picks.limit(), POPULAR_ROWS * 2);
        picks.select_sort(runtime::discovery::PopularSort::MostStars, cx);
        assert_eq!(picks.limit(), POPULAR_ROWS);
    });
}

/// Install on a card goes straight to the sheet for that skill's folder, and no detail opens
/// behind it. A marketplace's card opens its plugins: it fetches the marketplace, with no detail.
#[gpui::test]
fn a_rows_install_goes_straight_to_the_sheet(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-result-repository-acme/plugins-open");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallRepository(install)] if install.source.path.is_none()
        ),
        "{:?}",
        events.borrow()
    );
    assert!(!picks.read_with(cx, |picks, _| picks.detail_shown()));
    events.borrow_mut().clear();
    focus(
        &view,
        cx,
        Box::leak(format!("{ROW}-install").into_boxed_str()),
    );
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallRepository(install)]
                if install.source.path.as_ref().map(ToString::to_string).as_deref()
                    == Some("skills/tdd")
        ),
        "{:?}",
        events.borrow()
    );
    assert!(!picks.read_with(cx, |picks, _| picks.detail_shown()));
}

/// With the pointer too, a card's control does only its own thing: Install fetches and opens
/// no detail behind the sheet. A click anywhere else on the card opens its detail.
#[gpui::test]
fn clicking_install_does_not_also_open_the_card(cx: &mut TestAppContext) {
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    let bounds = |cx: &mut VisualTestContext, id: String| {
        cx.update(|window, _| desktop_ui::rendered_node(window, SharedString::from(id)).bounds())
    };
    let install = bounds(cx, format!("{ROW}-install"));
    cx.simulate_click(install.center(), gpui::Modifiers::default());
    redraw(&view, cx);
    assert_eq!(events.borrow().len(), 1, "Install ran");
    assert!(
        !picks.read_with(cx, |picks, _| picks.detail_shown()),
        "and opened no detail behind the sheet"
    );
    let card = bounds(cx, format!("{ROW}-open"));
    cx.simulate_click(
        card.origin + gpui::point(px(24.), px(24.)),
        gpui::Modifiers::default(),
    );
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| picks.detail_shown()));
    assert!(
        !matches!(
            events.borrow().last(),
            Some(DiscoverViewEvent::InstallRepository(_)) if events.borrow().len() > 1
        ),
        "opening it installs nothing"
    );
}

/// Opening a card with the pointer draws no focus ring on the page it opens, and Escape still
/// closes it. From the keyboard, focus lands on its action.
#[gpui::test]
fn a_pointer_open_draws_no_focus_ring(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    let card = cx.update(|window, _| {
        desktop_ui::rendered_node(window, SharedString::from(format!("{ROW}-open"))).bounds()
    });
    cx.simulate_click(
        card.origin + gpui::point(px(24.), px(24.)),
        gpui::Modifiers::default(),
    );
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| picks.detail_shown()));
    assert_eq!(focused(cx, "discover-detail-install"), Some(false));
    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    assert!(picks.read_with(cx, |picks, _| !picks.detail_shown()));
}

/// A pick has the same source link as any other detail, or its source could not be reached.
#[gpui::test]
fn a_picks_detail_links_to_its_source(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_catalog(catalog(&[("a", "A", CatalogCategory::Writing)]), cx);
    });
    picks.update(cx, |picks, cx| picks.open_detail("a".to_owned(), cx));
    redraw(&view, cx);
    assert!(
        label_of(cx, "discover-detail-address")
            .is_some_and(|label| label.starts_with("Open in browser: "))
    );
}

/// Opening a skill says who made it, and asks for its instructions once: they show when read,
/// as Markdown, and a failed read offers Retry, which asks again.
#[gpui::test]
fn a_skills_detail_reads_its_instructions_once(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    let key = "repository-acme/skills/skills/tdd";
    let reads = |events: &Rc<RefCell<Vec<DiscoverViewEvent>>>| {
        events
            .borrow()
            .iter()
            .filter(|event| matches!(event, DiscoverViewEvent::ReadInstructions(..)))
            .count()
    };
    focus(&view, cx, Box::leak(format!("{ROW}-open").into_boxed_str()));
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(reads(&events), 1);
    assert_eq!(
        label_of(cx, "discover-fact-Author").as_deref(),
        Some("Author")
    );
    assert!(
        present(cx, "discover-detail-aside"),
        "Install and facts at the side"
    );
    assert!(present(cx, "discover-instructions-loading"));
    picks.update(cx, |picks, cx| picks.receive_instructions(key, None, cx));
    redraw(&view, cx);
    focus(&view, cx, "discover-instructions-retry");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(reads(&events), 2, "Retry asks again");
    picks.update(cx, |picks, cx| {
        picks.receive_instructions(
            key,
            Some(runtime::discovery::Instructions {
                text: "# Title".to_owned(),
                shortened: false,
            }),
            cx,
        );
    });
    redraw(&view, cx);
    assert!(present(cx, "discover-instructions-text"));
    cx.simulate_keystrokes("escape");
    redraw(&view, cx);
    redraw(&view, cx);
    assert!(
        picks.read_with(cx, |picks, _| !picks.detail_shown()),
        "Escape still works after Retry went away"
    );
    focus(&view, cx, Box::leak(format!("{ROW}-open").into_boxed_str()));
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert_eq!(reads(&events), 2, "read already: not fetched again");
}

/// A marketplace's card opens its plugins, never a detail, so it has no instructions to read.
#[gpui::test]
fn a_marketplace_detail_has_no_instructions(cx: &mut TestAppContext) {
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    focus(&view, cx, "discover-result-repository-acme/plugins-open");
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    assert!(
        !events
            .borrow()
            .iter()
            .any(|event| matches!(event, DiscoverViewEvent::ReadInstructions(..)))
    );
    assert!(!picks.read_with(cx, |picks, _| picks.detail_shown()));
    assert!(!present(cx, "discover-instructions"));
}

/// A failed fetch says why on the row itself, since no detail opened to say it, and its one
/// recovery takes Install's place.
#[gpui::test]
fn a_failed_fetch_shows_under_its_row(cx: &mut TestAppContext) {
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    picks.update(cx, |picks, cx| {
        let fetch = picks
            .begin_install("repository-acme/skills/skills/tdd", cx)
            .unwrap_or_else(|| panic!("the fetch did not start"));
        picks.install_failed(
            &fetch,
            "Couldn't reach github.com".to_owned(),
            Some(crate::routes::library::add_from_git::Recovery::Retry),
            cx,
        );
        assert!(matches!(
            picks.install(),
            Some(ResultInstall::Failed { .. })
        ));
    });
    redraw(&view, cx);
    assert_eq!(
        label_of(cx, "discover-install-failed").as_deref(),
        Some("Couldn't reach github.com")
    );
    assert!(present(cx, "discover-install-recovery"));
    assert!(!present(cx, &format!("{ROW}-install")), "one action");
}

/// A repository with several skills is one row that opens them, best first: Install all takes
/// the whole repository, and each skill can install alone.
#[gpui::test]
fn a_bundle_opens_its_skills(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, events, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    assert!(present(cx, &format!("{BUNDLE}-open")));
    assert!(
        !present(cx, "discover-result-repository-acme/kit/skills/big-open"),
        "its skills are inside it"
    );
    focus(
        &view,
        cx,
        Box::leak(format!("{BUNDLE}-open").into_boxed_str()),
    );
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-result-repository-acme/kit/skills/big-open"),
        Some(true),
        "focus moves to the best skill"
    );
    assert!(present(
        cx,
        "discover-result-repository-acme/kit/skills/small-open"
    ));
    focus(&view, cx, "discover-bundle-install");
    desktop_ui::press(cx, "enter");
    assert!(
        matches!(
            events.borrow().as_slice(),
            [DiscoverViewEvent::InstallRepository(install)] if install.source.path.is_none()
        ),
        "{:?}",
        events.borrow()
    );
    // A skill's detail shows inside the bundle, and leaves it open when it closes.
    picks.update(cx, |picks, cx| {
        picks.open_detail("repository-acme/kit/skills/big".to_owned(), cx);
    });
    redraw(&view, cx);
    assert!(present(cx, "discover-detail-facts"));
    picks.update(cx, DiscoverPicks::close_detail);
    assert!(picks.read_with(cx, |picks, _| picks.bundle().is_some()));
}

/// Going back (the title bar's Back) from a skill's detail to its bundle draws the bundle with
/// focus on one item. It used to panic: two nodes claimed focus in one frame.
#[gpui::test]
fn back_from_a_bundle_skill_returns_to_the_bundle(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(runtime::discovery::bundled_directory(), cx);
    });
    redraw(&view, cx);
    let lists = picks.read_with(cx, |picks, _| picks.location());
    // Everything below is done with the pointer, as clicks on the cards do.
    let bundle = view.update(cx, |view, cx| {
        view.results(cx)
            .iter()
            .find_map(|result| match &result.kind {
                super::super::discover_search::ResultKind::Bundle(bundle)
                    if bundle.identity() == "mattpocock/skills" =>
                {
                    Some((Arc::clone(bundle), result.flags.clone()))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("the bundled directory lists mattpocock/skills"))
    });
    picks.update(cx, |picks, cx| picks.open_bundle(bundle.0, bundle.1, cx));
    redraw(&view, cx);
    let in_bundle = picks.read_with(cx, |picks, _| picks.location());
    let first = view.update(cx, |view, cx| view.results(cx)[0].key.clone());
    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.open_detail(first.clone(), window, cx));
    });
    redraw(&view, cx);
    assert!(present(cx, "discover-detail-facts"));
    // The title bar's Back, twice: to the bundle, then to the lists. Each first frame must
    // leave focus where it was: GPUI reports focus while it paints, so focus moved by a
    // render in the middle of a frame is claimed by two nodes, which panics in debug builds.
    for location in [in_bundle, lists.clone()] {
        // One update, so the restore and the frame that shows it aren't split by a flush.
        let moved_while_drawing = cx.update(|window, cx| {
            picks.update(cx, |picks, cx| picks.restore_location(&location, cx));
            let before = window.focused(cx);
            window.draw(cx).clear(cx);
            window.focused(cx) != before
        });
        assert!(!moved_while_drawing, "focus moved during a draw");
        redraw(&view, cx);
    }
    assert_eq!(
        picks.read_with(cx, |picks, _| picks.location()),
        lists,
        "back on the lists"
    );
}

/// Opening the bundle moves focus to its best skill, after the frame that shows it.
#[gpui::test]
fn back_to_a_bundle_focuses_its_first_skill(cx: &mut TestAppContext) {
    cx.update(|cx| cx.bind_keys(crate::keymap::app_key_bindings()));
    let (view, picks, _, _, cx) = view(cx, |picks, cx| {
        picks.receive_directory(directory(), cx);
    });
    redraw(&view, cx);
    focus(
        &view,
        cx,
        Box::leak(format!("{BUNDLE}-open").into_boxed_str()),
    );
    desktop_ui::press(cx, "enter");
    redraw(&view, cx);
    let in_bundle = picks.read_with(cx, |picks, _| picks.location());
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.open_detail("repository-acme/kit/skills/big".to_owned(), window, cx);
        });
    });
    redraw(&view, cx);
    picks.update(cx, |picks, cx| picks.restore_location(&in_bundle, cx));
    redraw(&view, cx);
    redraw(&view, cx);
    assert_eq!(
        focused(cx, "discover-result-repository-acme/kit/skills/big-open"),
        Some(true),
        "focus lands on the bundle's best skill"
    );
}

/// Leaving a search returns to Popular.
#[gpui::test]
fn a_search_returns_to_popular(cx: &mut TestAppContext) {
    let picks = state(cx, 1);
    picks.update(cx, |picks, cx| {
        picks.set_query("kit", cx);
        assert!(picks.searching() && !picks.popular());
        picks.clear_query(cx);
        assert!(picks.popular());
    });
}

/// A row's detail stays through a refresh of the picks; a pick the refresh dropped closes.
#[gpui::test]
fn a_picks_refresh_only_closes_a_pick_it_dropped(cx: &mut TestAppContext) {
    let picks = state(cx, 1);
    picks.update(cx, |picks, cx| {
        picks.open_detail("repository-acme/kit-0".to_owned(), cx);
        assert!(picks.detail_shown());
        picks.receive_refresh(Ok(catalog(&[])), cx);
        assert!(picks.detail_shown());
        picks.close_detail(cx);
        picks.receive_refresh(Ok(catalog(&[("a", "A", CatalogCategory::Writing)])), cx);
        picks.open_detail("a".to_owned(), cx);
        picks.receive_refresh(Ok(catalog(&[])), cx);
        assert!(!picks.detail_shown());
    });
}
