use super::*;
use crate::actions::{NavigateBack, NavigateForward, ShowSkills, ShowUsage};
use crate::busy_backoff::BUSY_BACKOFF;
use crate::routes::usage::usage_presenters::tests::overview;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    TempLibrary, click, drawn, fault_in, notice_count, nth_keyed as nth, open_library, redraw,
    settle, settle_library, shell_window,
};
use desktop_ui::rendered_node;
use engine::errors::FailureClass;
use gpui::{Role, VisualTestContext};
use runtime::errors::CommandFailure;
use std::time::Duration;

/// Opens `review` in place of the summary, as its fix or link does.
fn review(view: &Entity<UsageView>, review: Review, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| view.open_review(Some(review), cx));
    settle(cx);
}

fn usage_view(shell: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Entity<UsageView> {
    shell.read_with(cx, |shell, _| {
        shell
            .usage_view
            .clone()
            .unwrap_or_else(|| panic!("visiting Usage builds its view"))
    })
}

fn show_usage(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    shell.update_in(cx, |shell, window, cx| {
        shell.show_usage(&ShowUsage, window, cx);
    });
    settle(cx);
}

#[gpui::test]
fn the_page_renders_every_section_of_an_overview(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
    });
    settle(cx);
    // Copy the presenter tests already pin is read from the presenter, so a wording change is
    // made once; the view test checks only that it reaches the rendered nodes.
    let page = usage_page(&overview(), &UsageHistory::Read, 0);
    let used = page
        .summary
        .as_ref()
        .and_then(|summary| summary.used.as_ref())
        .unwrap_or_else(|| panic!("the overview has used rows"));
    let headline = page
        .headline
        .as_ref()
        .unwrap_or_else(|| panic!("the harnesses load something"));

    cx.update(|window, _| {
        let title = rendered_node(window, "usage-title");
        assert_eq!(title.role(), Some(Role::Heading));
        assert_eq!(title.label(), Some("Usage"));
        let lead = rendered_node(window, "usage-headline");
        assert_eq!(lead.role(), Some(Role::Heading));
        assert_eq!(lead.label(), Some(headline.title.as_str()));
        assert_eq!(
            rendered_node(window, "usage-headline-facts").label(),
            headline.facts.as_deref()
        );
        assert_eq!(
            rendered_node(window, "usage-context-bar-claude-code").label(),
            Some("Claude Code, 4,180 tokens: Instructions 2,400, Used 1,780")
        );
        for (id, label) in [
            ("usage-context", "At session start"),
            ("usage-used", "Used in the last 30 days"),
        ] {
            let section = rendered_node(window, id);
            assert_eq!(section.role(), Some(Role::Group), "{id}");
            assert_eq!(section.label(), Some(label), "{id}");
        }
        assert_eq!(
            rendered_node(window, nth("usage-used-row", 0, window)).label(),
            Some(used.rows[0].label.as_str())
        );
        assert_eq!(
            rendered_node(window, "usage-all-clear").label(),
            Some("Everything that loads was used in the last 30 days."),
            "nothing to fix says so in the fixes' place"
        );
    });
    assert!(!drawn("usage-fixes", cx), "nothing to fix");
    assert!(
        !drawn(("usage-instructions-row", 0_usize), cx),
        "the Instructions open from the summary's last line"
    );
    click("usage-legend-instructions", cx);
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, ("usage-instructions-row", 0_usize)).label(),
            page.always_loaded
                .as_ref()
                .map(|always| always.rows[0].label.as_str())
        );
    });
    click("usage-review-back", cx);
    settle(cx);
    assert!(drawn("usage-summary", cx), "Back returns to the summary");
    assert!(!drawn("usage-set-aside", cx), "nothing set aside");
    assert!(
        !drawn("usage-notice", cx),
        "Claude Code reports usage: Cursor not reporting is no banner"
    );
    assert!(
        !drawn("usage-set-up-harnesses", cx),
        "Claude Code reports usage: nothing to set up"
    );
}

/// The fixes lead, most saving first, then what was used; no list shows until a fix opens it,
/// and going back ends the list's selection with it.
#[gpui::test]
fn fixes_lead_and_open_their_lists(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let rows = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| crate::test_harness::keyed_rows("usage-row", window).len())
    };
    assert_eq!(rows(cx), 0, "the summary lists no rows");
    let sections = cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-fix-open-unused").label(),
            Some("Review 3: 3 resources went unused")
        );
        ["usage-fix-unused", "usage-fix-copies", "usage-used"]
            .map(|id| rendered_node(window, id).bounds().top())
    });
    assert!(sections.is_sorted(), "most saving first: {sections:?}");

    click("usage-fix-open-unused", cx);
    settle(cx);
    assert_eq!(rows(cx), 3, "the fix opens its list");
    assert!(!drawn("usage-summary", cx), "in the summary's place");
    let first = candidate_ids(&view, cx)[0].clone();
    view.update(cx, |view, cx| view.set_selected(&first, true, cx));
    settle(cx);
    assert!(drawn("usage-selection-bar", cx));
    click("usage-review-back", cx);
    settle(cx);
    assert!(drawn("usage-summary", cx));
    assert!(
        !drawn("usage-selection-bar", cx),
        "the selection ends with its list"
    );

    // A used row acts through its menu, never a Turn off beside it.
    let review = "resource:review".to_owned();
    assert!(drawn(
        desktop_ui::keyed_id("usage-used-more", review.clone()),
        cx
    ));
    assert!(
        !drawn(desktop_ui::keyed_id("usage-row-action", review), cx),
        "a used row has no Turn off beside it"
    );
}

/// The rows of every list line up: the actions of an unused row and the menu of a used row end
/// at the same edge, inside the list.
#[gpui::test]
fn the_rows_of_every_group_line_up(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let right_of = |menu: &'static str, id: &str, section: &str, cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| {
            let more = rendered_node(window, desktop_ui::keyed_id(menu, id.to_owned())).bounds();
            let section = rendered_node(window, section.to_owned()).bounds();
            assert!(
                more.right() <= section.right(),
                "the row ends at {:?}, past the list at {:?}",
                more.right(),
                section.right()
            );
            more.right()
        })
    };
    let used = right_of("usage-used-more", "resource:review", "usage-used", cx);
    review(&view, Review::Unused, cx);
    let unused = right_of(
        "usage-row-more",
        "resource:seo-hreflang",
        "usage-review-unused",
        cx,
    );
    assert_eq!(unused, used);
}

#[gpui::test]
fn a_known_skill_list_limit_shows_how_full_it_is(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut budgeted = overview();
    budgeted.harnesses[0].listing_budget = Some(engine::insights::usage_overview::ListingBudget {
        used_chars: 9_200,
        limit_chars: 10_000,
    });
    view.update(cx, |view, cx| view.show_overview_for_test(budgeted, 0, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-context-bar-claude-code").label(),
            Some(
                "Claude Code, 4,180 tokens: Instructions 2,400, Used 1,780, skill list 92% \
                 full"
            )
        );
    });
}

#[gpui::test]
fn thin_history_keeps_the_sections_that_have_data(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut thin = overview();
    thin.harnesses[0].sessions = Some(3);
    view.update(cx, |view, cx| view.show_overview_for_test(thin, 0, cx));
    settle(cx);

    assert!(!drawn("usage-notice", cx), "the wait is said in the list");
    assert!(drawn("usage-context", cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-watching").label(),
            Some(
                "Watching what gets used, 3 of 10 sessions. After 10 sessions in this \
                 period, Kitling shows what went unused. Until then, here’s what costs the \
                 most."
            )
        );
    });
    assert!(
        drawn("usage-group-earning", cx),
        "what was seen is still listed"
    );
    assert!(!drawn("usage-loads-note", cx));
}

#[gpui::test]
fn a_stale_answer_never_replaces_a_newer_one(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut older = overview();
    older.listed.clear();
    let newer = overview();

    view.update(cx, |view, cx| {
        let first = view.begin_read_for_test();
        let second = view.begin_read_for_test();
        view.receive_for_test(second, Ok(newer.clone()), cx);
        assert!(!view.read_state().is_loading());
        view.receive_for_test(first, Ok(older), cx);
        assert_eq!(
            view.read_state().shown().map(|(shown, _)| shown),
            Some(&newer)
        );
        view.receive_for_test(first, Err(failed("late failure")), cx);
        assert_eq!(
            view.read_state().error(),
            None,
            "a stale failure is dropped too"
        );
    });

    // An answer for another period than the one asked is not shown as this one.
    view.update(cx, |view, cx| {
        let ticket = view.begin_read_for_test();
        let mut other = overview();
        other.window = ActivityWindow::Days90;
        view.receive_for_test(ticket, Ok(other), cx);
        assert!(view.read_state().error().is_some());
    });
}

#[gpui::test]
fn back_and_forward_restore_the_period(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let period = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.period());
    assert_eq!(period(cx), ActivityWindow::Days30);

    view.update(cx, |view, cx| view.choose_period(ActivityWindow::Days7, cx));
    settle(cx);
    assert_eq!(period(cx), ActivityWindow::Days7);

    shell.update_in(cx, |shell, window, cx| {
        shell.show_skills(&ShowSkills, window, cx);
    });
    settle(cx);
    for (step, expected_route, expected_period) in [
        (true, Route::Usage, ActivityWindow::Days7),
        (true, Route::Usage, ActivityWindow::Days30),
        (false, Route::Usage, ActivityWindow::Days7),
    ] {
        cx.update(|window, cx| {
            if step {
                window.dispatch_action(Box::new(NavigateBack), cx);
            } else {
                window.dispatch_action(Box::new(NavigateForward), cx);
            }
        });
        settle(cx);
        assert_eq!(shell.read_with(cx, KitlingDesktop::route), expected_route);
        assert_eq!(period(cx), expected_period);
    }
}

#[gpui::test]
fn a_visit_reads_the_overview_from_the_library(cx: &mut gpui::TestAppContext) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    library
        .create_skill("Review", "# Review")
        .unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    show_usage(&shell, cx);
    settle_library(cx);
    let view = usage_view(&shell, cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.read_state().error(), None);
        let (overview, _) = view
            .read_state()
            .shown()
            .unwrap_or_else(|| panic!("the overview arrived"));
        assert_eq!(overview.window, ActivityWindow::Days30);
    });
}

use crate::routes::usage::usage_presenters::tests::{candidate, overview_with_candidates};
use engine::insights::usage_overview::DeletionCandidate;

fn candidate_ids(view: &Entity<UsageView>, cx: &VisualTestContext) -> Vec<ResourceId> {
    view.read_with(cx, |view, _| {
        view.read_state().shown().map_or_default(|(overview, _)| {
            overview
                .candidates
                .iter()
                .map(|row| row.resource_id.clone())
                .collect()
        })
    })
}

fn real_candidate(library: &TempLibrary, resource_id: &ResourceId, name: &str) -> UsageRow {
    let mut row = candidate(name, 500, DeletionCandidate::NeverUsed);
    row.resource_id = resource_id.clone();
    let digest = library
        .revision_digests(resource_id)
        .unwrap_or_else(|error| panic!("{error}"))
        .remove(0);
    row.precondition = domain::lineage::Precondition::HeadAndBundle {
        head: library
            .head(resource_id)
            .unwrap_or_else(|error| panic!("{error}")),
        bundle_digest: desktop_app::test_id(digest),
    };
    row
}

fn usage_over_candidates<'a>(
    cx: &'a mut gpui::TestAppContext,
    names: &[&str],
) -> (
    TempLibrary,
    Vec<ResourceId>,
    Entity<KitlingDesktop>,
    Entity<UsageView>,
    &'a mut VisualTestContext,
) {
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let ids = names
        .iter()
        .map(|name| {
            library
                .create_skill(name, &format!("# {name}"))
                .unwrap_or_else(|error| panic!("{error}"))
        })
        .collect::<Vec<_>>();
    let (shell, cx) = open_library(cx, &library);
    show_usage(&shell, cx);
    settle_library(cx);
    let view = usage_view(&shell, cx);
    let mut seeded = overview_with_candidates();
    seeded.candidates = ids
        .iter()
        .zip(names)
        .map(|(id, name)| real_candidate(&library, id, name))
        .collect();
    seeded.candidate_count = seeded.candidates.len();
    // Only the real Resources list, so every row drawn is one of them.
    seeded.listed.clear();
    seeded.listed_counts.used = 0;
    view.update(cx, |view, cx| view.show_overview_for_test(seeded, 0, cx));
    settle(cx);
    review(&view, Review::Unused, cx);
    (library, ids, shell, view, cx)
}

#[gpui::test]
fn not_used_rows_and_the_selection_bar(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    review(&view, Review::Unused, cx);

    let page = usage_page(&overview_with_candidates(), &UsageHistory::Read, 0);
    let rows = page
        .loads
        .as_ref()
        .map_or_else(Vec::new, |loads| loads.groups[0].rows.clone());
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-not-picked-up").label(),
            Some("Unused (3)")
        );
        // The most a turn-off saves first.
        assert_eq!(
            rendered_node(window, nth("usage-row-select", 0, window)).label(),
            Some("Select seo-hreflang")
        );
        assert_eq!(
            rendered_node(window, nth("usage-row", 0, window)).label(),
            Some(rows[0].label.as_str())
        );
        assert_eq!(
            rendered_node(window, nth("usage-row-action", 0, window)).label(),
            Some("Turn off seo-hreflang")
        );
        assert_eq!(
            rendered_node(window, nth("usage-row-action", 2, window)).label(),
            Some("Delete copy review"),
            "a copy of one used is deleted, not turned off"
        );
        let more = rendered_node(window, nth("usage-row-more", 0, window));
        assert_eq!(more.label(), Some("More for seo-hreflang"));
        assert_eq!(more.expanded(), Some(false));
    });
    assert!(!drawn("usage-selection-bar", cx), "nothing selected");

    let ids = candidate_ids(&view, cx);
    view.update(cx, |view, cx| {
        view.set_selected(&ids[0], true, cx);
        view.set_selected(&ids[1], true, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("2 selected, saves 1,500 tokens per session")
        );
        for (id, label) in [
            ("usage-selection-keep", "Keep"),
            (
                "usage-selection-automatic-invocation-off",
                "Only when I ask",
            ),
            ("usage-selection-delete", "Delete 2"),
            ("usage-selection-turn-off", "Turn off 2"),
        ] {
            assert_eq!(rendered_node(window, id).label(), Some(label), "{id}");
        }
    });

    // The group's checkbox selects or clears every row it shows.
    view.update(cx, |view, cx| view.select_rows(ids.clone(), false, cx));
    settle(cx);
    click("usage-group-select-not-picked-up", cx);
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("3 selected, saves 1,590 tokens per session")
        );
    });
    click("usage-group-select-not-picked-up", cx);
    settle(cx);
    assert!(!drawn("usage-selection-bar", cx));
}

/// An unused row's menu opens its other answers under it, without a second Turn off beside
/// the row's own; a second click closes it.
#[gpui::test]
fn an_unused_rows_menu_offers_its_other_answers(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    review(&view, Review::Unused, cx);
    let key = "resource:seo-hreflang".to_owned();
    click(desktop_ui::keyed_id("usage-row-more", key.clone()), cx);
    settle(cx);
    assert!(!drawn(
        desktop_ui::keyed_id("usage-row-turn-off", key.clone()),
        cx
    ));
    cx.update(|window, _| {
        for (id, label) in [
            (
                "usage-choice-automatic-invocation-off",
                "Only when I ask seo-hreflang",
            ),
            ("usage-choice-keep", "Keep listed seo-hreflang"),
            ("usage-row-delete", "Delete seo-hreflang"),
        ] {
            assert_eq!(
                rendered_node(window, desktop_ui::keyed_id(id, key.clone())).label(),
                Some(label),
                "{id}"
            );
        }
        assert_eq!(
            rendered_node(window, desktop_ui::keyed_id("usage-row-more", key.clone())).expanded(),
            Some(true)
        );
    });
    click(desktop_ui::keyed_id("usage-row-more", key.clone()), cx);
    settle(cx);
    assert!(!drawn(desktop_ui::keyed_id("usage-choice-keep", key), cx));
}

fn overview_with_many_candidates() -> engine::insights::usage_overview::UsageOverview {
    let mut many = overview_with_candidates();
    for name in [
        "pptx", "xlsx", "docx", "pdf", "csv", "odt", "rtf", "epub", "pages",
    ] {
        many.candidates
            .push(candidate(name, 60, DeletionCandidate::NeverUsed));
    }
    many.candidate_count = many.candidates.len();
    many.listed_counts.not_used = many.candidate_count;
    many
}

#[gpui::test]
fn a_group_of_suggestions_shows_eight_rows_until_asked_for_all(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_many_candidates(), 0, cx);
    });
    settle(cx);
    review(&view, Review::Unused, cx);

    let rows = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| crate::test_harness::keyed_rows("usage-row", window).len())
    };
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-show-all-not-picked-up").label(),
            Some("Show 4 more")
        );
    });
    assert_eq!(rows(cx), 8, "twelve not picked up, eight shown");

    click("usage-group-show-all-not-picked-up", cx);
    settle(cx);
    assert_eq!(rows(cx), 12);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-show-all-not-picked-up").label(),
            Some("Show fewer")
        );
    });
}

/// A group the engine sent only some rows of says so once all its rows show.
#[gpui::test]
fn a_capped_group_says_how_many_it_shows(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut capped = overview_with_candidates();
    for index in 0..10 {
        capped
            .listed
            .push(crate::routes::usage::usage_presenters::tests::row(
                &format!("skill-{index:02}"),
                domain::resource::ResourceKind::Skill,
                60,
                Some(240),
            ));
    }
    capped.listed_counts.used = 300;
    view.update(cx, |view, cx| view.show_overview_for_test(capped, 0, cx));
    settle(cx);
    let rows = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| crate::test_harness::keyed_rows("usage-used-row", window).len())
    };
    assert_eq!(rows(cx), 5, "the most used show first");
    cx.update(|window, _| {
        let more = rendered_node(window, "usage-used-all");
        assert_eq!(more.label(), Some("Show 7 more"));
        assert_eq!(more.expanded(), Some(false));
    });
    assert!(
        !drawn("usage-used-capped", cx),
        "said once the rows it can show are shown"
    );
    click("usage-used-all", cx);
    settle(cx);
    assert_eq!(rows(cx), 12, "the rest open in place, in the same rows");
    assert!(drawn("usage-summary", cx), "the summary stays");
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-used-all").label(),
            Some("Show fewer")
        );
        assert_eq!(
            rendered_node(window, "usage-used-capped").label(),
            Some("Showing 12 of 300")
        );
    });
}

/// A row that earns its place offers, in its menu, what you'd do to it: edit, open, turn off,
/// delete.
#[gpui::test]
fn a_rows_menu_offers_edit_open_turn_off_and_delete(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let center = cx.update(|window, _| {
        rendered_node(
            window,
            desktop_ui::keyed_id("usage-used-more", "resource:review".to_owned()),
        )
        .bounds()
        .center()
    });
    cx.simulate_click(center, gpui::Modifiers::default());
    settle(cx);
    let labels = cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .into_iter()
            .filter_map(|node| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    // The row's actions, each naming the row it acts on.
    for item in ["Edit description of ", "Open ", "Turn off ", "Delete "] {
        assert!(
            labels.iter().any(|label| label.starts_with(item)),
            "{item}: {labels:?}"
        );
    }
    assert!(
        labels.iter().any(|label| label.ends_with(" in Library")),
        "{labels:?}"
    );
}

#[gpui::test]
fn reading_history_shows_its_status_and_only_used_rows(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    let set_read = |read: bool, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.library
                .update(cx, |library, cx| library.set_usage_history_read(read, cx));
        });
        settle(cx);
    };
    set_read(false, cx);
    cx.update(|window, _| {
        let status = rendered_node(window, "usage-reading");
        assert_eq!(status.role(), Some(Role::Status));
        assert_eq!(
            status.label(),
            Some(crate::routes::usage::usage_presenters::READING_HISTORY)
        );
        assert_eq!(
            rendered_node(window, "usage-group-earning").label(),
            Some("Used so far (2)")
        );
    });
    assert!(
        !drawn("usage-group-not-picked-up", cx),
        "no use yet may change: nothing is said not picked up"
    );
    assert!(drawn("usage-loads", cx), "its place is kept");
    view.update(cx, |view, cx| {
        view.library.update(cx, |library, cx| {
            library.set_usage_history_reading(vec![domain::harness::HarnessId::Codex], cx);
        });
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-reading").label(),
            Some("Reading Codex sessions")
        );
    });

    set_read(true, cx);
    assert!(!drawn("usage-reading", cx));
    assert!(drawn("usage-fix-unused", cx), "once read, the fixes lead");
}

#[gpui::test]
fn only_a_new_period_says_it_is_updating(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
    });
    settle(cx);
    view.update(cx, |view, cx| {
        view.begin_read_for_test();
        cx.notify();
    });
    settle(cx);
    assert!(!drawn("usage-updating", cx), "a background re-read");

    view.update(cx, |view, cx| {
        view.period = ActivityWindow::Days7;
        view.begin_read_for_test();
        cx.notify();
    });
    settle(cx);
    cx.update(|window, _| {
        let updating = rendered_node(window, "usage-updating");
        assert_eq!(updating.role(), Some(Role::Status));
        assert_eq!(updating.label(), Some("Updating"));
    });
}

#[gpui::test]
fn the_groups_count_every_row_and_what_is_not_judged(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut capped = overview_with_candidates();
    capped.candidate_count = 250;
    view.update(cx, |view, cx| view.show_overview_for_test(capped, 0, cx));
    settle(cx);
    review(&view, Review::Unused, cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-not-picked-up").label(),
            Some("Unused (250)"),
            "the count is the engine's, past the rows it sent"
        );
    });

    let mut held = overview();
    held.held_back.new = 150;
    held.listed_counts.not_judged.new = 150;
    view.update(cx, |view, cx| {
        view.show_overview_for_test(held, 0, cx);
        view.open_review(None, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-all-clear").label(),
            Some("Nothing to turn off yet. Kitling can’t judge 150 of these yet."),
            "150 not judged: not everything was used"
        );
        assert_eq!(
            rendered_node(window, "usage-legend-not-enough-data").label(),
            Some("Not enough data yet (150)")
        );
    });
    click("usage-legend-not-enough-data", cx);
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-cant-tell").label(),
            Some("Not enough data yet (150)")
        );
        assert_eq!(
            rendered_node(window, "usage-group-reasons-cant-tell").label(),
            Some("Why Kitling can’t tell: 150 were added in the last 30 days")
        );
    });
}

#[gpui::test]
fn deleting_a_row_removes_it_and_reads_usage_again(cx: &mut gpui::TestAppContext) {
    let (library, ids, shell, view, cx) = usage_over_candidates(cx, &["Review"]);
    view.update(cx, |view, cx| {
        view.delete(&std::collections::BTreeSet::from([ids[0].clone()]), cx);
    });
    settle_library(cx);
    assert!(delete_sheet_open(&shell, cx), "Delete asks first");
    press_delete(&shell, cx);
    settle_library(cx);

    library.assert_deleted(&ids[0], "the Resource was deleted");
    assert!(
        candidate_ids(&view, cx).is_empty(),
        "Usage was read again after the delete"
    );
    assert_eq!(notice_count(cx), 1, "the delete says it was done");
}

fn drawn_usage_rows(cx: &mut VisualTestContext) -> Vec<gpui::ElementId> {
    redraw(cx);
    cx.update(|window, _| crate::test_harness::keyed_rows("usage-row", window))
}

#[gpui::test]
fn a_deleted_row_leaves_usage_before_the_write_commits(cx: &mut gpui::TestAppContext) {
    let (library, ids, shell, view, cx) = usage_over_candidates(cx, &["Alpha", "Review"]);
    let row = |id: &ResourceId| desktop_ui::keyed_id("usage-row", id.as_str().to_owned());
    assert_eq!(drawn_usage_rows(cx).len(), 2);
    view.update(cx, |view, cx| {
        view.delete(&std::collections::BTreeSet::from([ids[1].clone()]), cx);
    });
    settle_library(cx);
    press_delete(&shell, cx);

    assert_eq!(
        drawn_usage_rows(cx),
        vec![row(&ids[0])],
        "the deleted row is drawn after the press"
    );
    assert!(
        library.head(&ids[1]).is_ok(),
        "the write ran before the frame"
    );
    settle_library(cx);
    library.assert_deleted(&ids[1], "the delete committed");
    assert!(!drawn_usage_rows(cx).contains(&row(&ids[1])));
}

#[gpui::test]
fn a_stale_row_shows_its_current_plan(cx: &mut gpui::TestAppContext) {
    use crate::routes::resources::delete_sheet_presenters::{SheetAction, SheetBody};
    let (library, ids, shell, view, cx) = usage_over_candidates(cx, &["Review"]);
    let head = library
        .head(&ids[0])
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&ids[0], "Review", "# Theirs", &head)
        .unwrap_or_else(|error| panic!("{error}"));
    view.update(cx, |view, cx| {
        view.delete(&std::collections::BTreeSet::from([ids[0].clone()]), cx);
    });
    settle_library(cx);
    let (body, action, changed) = shell.read_with(cx, |shell, cx| {
        let sheet = shell.resource_route.read(cx).delete_sheet.read(cx);
        (sheet.body(), sheet.action(), sheet.changed())
    });
    assert!(matches!(body, SheetBody::Ready { .. }), "{body:?}");
    assert!(changed, "the sheet says it changed");
    assert_eq!(
        action,
        SheetAction::Delete {
            label: "Delete skill".to_owned(),
            enabled: true
        }
    );
    assert!(
        library.head(&ids[0]).is_ok(),
        "nothing went before the press"
    );
    press_delete(&shell, cx);
    settle_library(cx);
    library.assert_deleted(&ids[0], "the press deleted it");
}

#[gpui::test]
fn a_bulk_delete_follows_the_one_that_changed(cx: &mut gpui::TestAppContext) {
    let (library, ids, shell, view, cx) = usage_over_candidates(cx, &["Alpha", "Beta", "Gamma"]);
    // Beta changed since Usage read it.
    let head = library
        .head(&ids[1])
        .unwrap_or_else(|error| panic!("{error}"));
    library
        .update_skill(&ids[1], "Beta", "# Theirs", &head)
        .unwrap_or_else(|error| panic!("{error}"));
    view.update(cx, |view, cx| view.select_rows(ids.clone(), true, cx));
    view.update(cx, |view, cx| {
        let selected = view.selected.clone();
        view.delete(&selected, cx);
    });
    settle_library(cx);
    assert!(delete_sheet_open(&shell, cx), "one sheet for the run");
    let (action, changed) = shell.read_with(cx, |shell, cx| {
        let sheet = shell.resource_route.read(cx).delete_sheet.read(cx);
        (sheet.action(), sheet.changed())
    });
    assert_eq!(
        action,
        crate::routes::resources::delete_sheet_presenters::SheetAction::Delete {
            label: "Delete 3 skills".to_owned(),
            enabled: true
        }
    );
    assert!(changed, "the sheet says Beta changed");
    press_delete(&shell, cx);
    settle_library(cx);

    library.assert_deleted(&ids[0], "Alpha went");
    library.assert_deleted(&ids[1], "Beta went at its current version");
    library.assert_deleted(&ids[2], "Gamma went");
    assert!(!delete_sheet_open(&shell, cx));
    assert_eq!(notice_count(cx), 1, "one report of the run");
    assert!(
        !shell.read_with(cx, |shell, cx| {
            ids.iter()
                .any(|id| shell.library_route.read(cx).resource_mutation_pending(id))
        }),
        "nothing stays held after the run"
    );
}

fn delete_sheet_open(shell: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> bool {
    shell.read_with(cx, |shell, cx| {
        shell
            .resource_route
            .read(cx)
            .delete_sheet
            .read(cx)
            .is_open()
    })
}

fn press_delete(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.confirm_delete_sheet(window, cx);
        });
    });
}

#[gpui::test]
fn keep_hides_the_row_and_undo_takes_it_back(cx: &mut gpui::TestAppContext) {
    let (library, ids, _shell, view, cx) = usage_over_candidates(cx, &["Review"]);
    let kept = || {
        storage::library_store::LibraryStore::open(library.path())
            .and_then(|store| store.kept_bundle_digest(&ids[0]))
            .unwrap_or_else(|error| panic!("{error}"))
    };
    view.update_in(cx, |view, window, cx| {
        view.set_selected(&ids[0], true, cx);
        view.keep(
            &std::collections::BTreeSet::from([ids[0].clone()]),
            window,
            cx,
        );
    });
    settle_library(cx);
    assert!(kept().is_some(), "Keep applied at once");
    assert!(candidate_ids(&view, cx).is_empty(), "the kept row is gone");
    assert!(
        view.read_with(cx, |view, _| view.selected.is_empty()),
        "a kept row leaves the selection"
    );
    assert_eq!(notice_count(cx), 1, "Keep says so, with Undo");

    view.update_in(cx, |view, window, cx| {
        view.unkeep(vec![ids[0].clone()], window, cx);
    });
    settle_library(cx);
    assert_eq!(kept(), None, "Undo took the Keep back");
}

#[gpui::test]
fn keep_of_many_rows_keeps_every_one(cx: &mut gpui::TestAppContext) {
    let names = (0..40)
        .map(|index| format!("skill-{index:02}"))
        .collect::<Vec<_>>();
    let names = names.iter().map(String::as_str).collect::<Vec<_>>();
    let (library, ids, _shell, view, cx) = usage_over_candidates(cx, &names);
    view.update(cx, |view, cx| view.select_rows(ids.clone(), true, cx));
    view.update_in(cx, |view, window, cx| {
        let selected = view.selected.clone();
        view.keep(&selected, window, cx);
    });
    settle_library(cx);

    let store = storage::library_store::LibraryStore::open(library.path())
        .unwrap_or_else(|error| panic!("{error}"));
    let kept = ids
        .iter()
        .filter(|id| {
            store
                .kept_bundle_digest(id)
                .unwrap_or_else(|error| panic!("{error}"))
                .is_some()
        })
        .count();
    assert_eq!(kept, ids.len(), "every row was kept");
    assert!(
        view.read_with(cx, |view, _| view.selected.is_empty()),
        "Keep reported success: kept rows leave the selection"
    );
    assert_eq!(notice_count(cx), 1, "one notice for the action");
}

/// Only when I ask changes each Resource's model invocation as its editor would; its undo
/// changes it back.
#[gpui::test]
fn only_when_i_ask_leaves_it_to_be_called_by_name(cx: &mut gpui::TestAppContext) {
    let (library, ids, _shell, view, cx) = usage_over_candidates(cx, &["Review", "Lint"]);
    let allowed = |id: &ResourceId| {
        storage::library_store::LibraryStore::open(library.path())
            .and_then(|store| store.resource_with_files(id.as_str()))
            .unwrap_or_else(|error| panic!("{error}"))
            .map(|(resource, _)| resource.invocation_policy.allow_model_invocation)
    };
    let all = std::collections::BTreeSet::from([ids[0].clone(), ids[1].clone()]);
    view.update_in(cx, |view, window, cx| {
        view.set_automatic_invocation(&all, true, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        (allowed(&ids[0]), allowed(&ids[1])),
        (Some(true), Some(true)),
        "the undo direction lets the model reach for them"
    );
    assert_eq!(notice_count(cx), 0, "an undo that worked says nothing");

    view.update_in(cx, |view, window, cx| {
        view.select_rows(ids.clone(), true, cx);
        view.set_automatic_invocation(&all, false, window, cx);
    });
    settle_library(cx);
    assert_eq!(
        (allowed(&ids[0]), allowed(&ids[1])),
        (Some(false), Some(false))
    );
    assert_eq!(notice_count(cx), 1, "one notice, with Undo");
    assert!(
        view.read_with(cx, |view, _| view.selected.is_empty()),
        "what changed leaves the selection"
    );
}

#[gpui::test]
fn edit_opens_the_editor_for_that_resource(cx: &mut gpui::TestAppContext) {
    let (_library, ids, shell, view, cx) = usage_over_candidates(cx, &["Review"]);
    view.update(cx, |_, cx| {
        cx.emit(UsageViewEvent::EditResource(ids[0].clone()));
    });
    settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), Route::Skills);
        assert_eq!(
            shell.resource_route.read(cx).selected_id(cx),
            Some(&ids[0])
        );
        let intent = shell
            .resource_editor
            .as_ref()
            .and_then(|editor| editor.read(cx).intent(cx));
        assert!(
            matches!(
                intent,
                Some(desktop_app::resource_edit_session::authoring::ResourceAuthoringIntent::Update {
                    ref resource_id,
                    ..
                }) if *resource_id == ids[0]
            ),
            "{intent:?}"
        );
        assert_eq!(shell.edit_when_loaded, None);
    });
}

#[gpui::test]
fn tab_reaches_every_control_on_the_page(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_many_candidates(), 0, cx);
    });
    settle(cx);

    let assert_tab_reaches = |stops: Vec<gpui::ElementId>, cx: &mut VisualTestContext| {
        let mut reached = Vec::new();
        for _ in 0..200 {
            let focused = cx.update(|window, cx| {
                window.focus_next(cx);
                window.draw(cx).clear(cx);
                gpui_base::test_support::snapshots(window)
                    .iter()
                    .find(|node| node.focused() == Some(true))
                    .and_then(|node| node.path().last().cloned())
            });
            reached.extend(focused);
        }
        for stop in stops {
            assert!(
                reached.contains(&stop),
                "{stop:?} is not a Tab stop: {reached:?}"
            );
        }
    };
    let summary = cx.update(|window, _| {
        vec![
            gpui::ElementId::from("usage-fix-open-unused"),
            nth("usage-used-name", 0, window),
            gpui::ElementId::from("usage-legend-instructions"),
        ]
    });
    assert_tab_reaches(summary, cx);

    review(&view, Review::Unused, cx);
    let list = cx.update(|window, _| {
        vec![
            gpui::ElementId::from("usage-review-back"),
            nth("usage-row-select", 0, window),
            nth("usage-row-name", 0, window),
            nth("usage-row-action", 0, window),
            nth("usage-row-more", 0, window),
            gpui::ElementId::from("usage-group-select-not-picked-up"),
            gpui::ElementId::from("usage-group-show-all-not-picked-up"),
        ]
    });
    assert_tab_reaches(list, cx);
}

#[gpui::test]
fn the_page_is_derived_once_per_answer(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
    });
    settle(cx);
    let first = view.update(cx, |view, cx| view.page(cx));
    assert!(drawn("usage-summary", cx));
    let redrawn = view.update(cx, |view, cx| view.page(cx));
    assert!(
        matches!((&first, &redrawn), (Some(a), Some(b)) if std::rc::Rc::ptr_eq(a, b)),
        "a redraw reuses the derived page"
    );
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
    });
    let answered = view.update(cx, |view, cx| view.page(cx));
    assert!(
        matches!((&first, &answered), (Some(a), Some(b)) if !std::rc::Rc::ptr_eq(a, b)),
        "a new answer derives the page again"
    );
}

/// A refresh that fails keeps the numbers already shown and says so beside the title, with a
/// way to try again; the page never gives way to the full-page error.
#[gpui::test]
fn a_failed_refresh_keeps_the_page(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
        let ticket = view.begin_read_for_test();
        view.receive_for_test(ticket, Err(failed("the disk went away")), cx);
    });
    settle(cx);
    assert!(drawn("usage-summary", cx), "the shown page stays");
    assert!(!drawn("usage-error", cx), "no full-page error over it");
    cx.update(|window, _| {
        let status = rendered_node(window, "usage-refresh-failed");
        assert_eq!(status.role(), Some(Role::Status));
        assert_eq!(status.label(), Some("Couldn’t refresh"));
        assert_eq!(
            rendered_node(window, "usage-refresh-retry").label(),
            Some("Try again")
        );
    });
}

/// A first read that fails says so, never that nothing was used, and Try again reads it again:
/// the error gives way to the page loading at once, then to what the read answers.
#[gpui::test]
fn a_failed_first_read_is_an_error_until_try_again_answers(cx: &mut gpui::TestAppContext) {
    use desktop_app::verify_faults::{FaultAnswer, ReadFault};
    use engine::commands::OperationKind;
    let overview_read = |answer| ReadFault::new(OperationKind::ReadUsageOverview, answer);
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    fault_in(&[overview_read(FaultAnswer::Fail)], cx);
    show_usage(&shell, cx);
    settle_library(cx);
    assert!(drawn("usage-error", cx), "a first read that fails says so");
    assert!(
        !drawn("usage-notice", cx),
        "a failed read is not an empty Library"
    );

    fault_in(&[overview_read(FaultAnswer::Hold)], cx);
    click("usage-retry", cx);
    settle_library(cx);
    assert!(!drawn("usage-error", cx), "retrying clears the error");
    assert!(drawn("usage-loading", cx), "and shows the read running");

    fault_in(&[], cx);
    usage_view(&shell, cx).update(cx, UsageView::refresh);
    settle_library(cx);
    assert!(!drawn("usage-loading", cx), "the read answered");
    assert!(!drawn("usage-error", cx));
    assert!(drawn("usage-notice", cx), "an empty Library says so");
}

/// A busy Library is Kitling's own scheduling, not the person's problem: the read is retried
/// quietly with a growing pause, and the page never shows an error while it does.
#[gpui::test]
fn busy_is_retried_until_it_answers(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let ticket = view.update(cx, |view, _| {
        view.has_library = true;
        view.period = overview().window;
        view.begin_read_for_test()
    });
    for _ in 0..2 {
        view.update(cx, |view, cx| {
            view.receive_for_test(ticket, Err(busy()), cx);
        });
        settle(cx);
        assert!(!drawn("usage-error", cx), "busy is never an error");
        assert!(drawn("usage-loading", cx), "the page keeps loading");
        cx.executor().advance_clock(Duration::from_secs(5));
        settle(cx);
    }
    view.update(cx, |view, cx| {
        view.receive_for_test(ticket, Ok(overview()), cx);
    });
    settle(cx);
    assert!(drawn("usage-loads", cx));
    assert!(!drawn("usage-error", cx));
}

#[gpui::test]
fn a_busy_refresh_keeps_the_page(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
        let ticket = view.begin_read_for_test();
        view.receive_for_test(ticket, Err(busy()), cx);
    });
    settle(cx);
    assert!(drawn("usage-summary", cx));
    assert!(!drawn("usage-error", cx));
    assert!(
        !drawn("usage-refresh-failed", cx),
        "busy is not a failure yet"
    );
}

#[gpui::test]
fn busy_that_never_clears_becomes_an_error(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let ticket = view.update(cx, |view, _| {
        view.has_library = true;
        view.begin_read_for_test()
    });
    for _ in 0..=BUSY_BACKOFF.len() {
        view.update(cx, |view, cx| {
            view.receive_for_test(ticket, Err(busy()), cx);
        });
        cx.executor().advance_clock(Duration::from_secs(5));
        settle(cx);
    }
    assert!(drawn("usage-error", cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-retry").label(),
            Some("Try again")
        );
    });
}

/// A read for a newly chosen period that fails never leaves the previous period's numbers under
/// the new tab: that period's own error shows, Try again reads it again, and going back to the
/// period still on hand shows its numbers.
#[gpui::test]
fn a_failed_read_for_a_new_period_shows_that_periods_error(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let shown_period = view.update(cx, |view, cx| {
        view.show_overview_for_test(overview(), 0, cx);
        let shown_period = view.period;
        view.period = ActivityWindow::Days7;
        assert_ne!(view.period, shown_period, "the test switches the period");
        let ticket = view.begin_read_for_test();
        view.receive_for_test(ticket, Err(failed("the disk went away")), cx);
        shown_period
    });
    settle(cx);
    assert!(
        !drawn("usage-summary", cx),
        "the other period's numbers are not shown under this one"
    );
    assert!(!drawn("usage-refresh-failed", cx), "nothing was refreshed");
    assert!(drawn("usage-error", cx), "this period's read failed");
    cx.update(|window, _| {
        assert!(
            gpui_base::test_support::snapshots(window)
                .iter()
                .any(|node| node.role() == Some(Role::Tab) && node.label() == Some("7 days")),
            "the period can still be changed"
        );
    });

    view.update(cx, |view, cx| {
        view.begin_read_for_test();
        cx.notify();
    });
    settle(cx);
    assert!(!drawn("usage-error", cx), "Try again clears the error");

    view.update(cx, |view, cx| {
        view.period = shown_period;
        view.begin_read_for_test();
        cx.notify();
    });
    settle(cx);
    assert!(
        drawn("usage-summary", cx),
        "the period on hand shows its numbers"
    );
    assert!(!drawn("usage-error", cx));
}

fn failed(detail: &str) -> CommandFailure {
    CommandFailure {
        class: FailureClass::Storage,
        detail: detail.to_owned(),
    }
}

fn busy() -> CommandFailure {
    CommandFailure {
        class: FailureClass::Busy,
        detail: "library job admission is full at 3 jobs".to_owned(),
    }
}

#[gpui::test]
fn a_return_reads_again_only_once_the_overview_is_stale(cx: &mut gpui::TestAppContext) {
    use crate::features::relative_time::PinnedClock;
    let library = TempLibrary::new().unwrap_or_else(|error| panic!("{error}"));
    let (shell, cx) = open_library(cx, &library);
    let start = 1_767_484_800_000;
    cx.update(|_, cx| cx.set_global(PinnedClock(start)));
    show_usage(&shell, cx);
    settle_library(cx);
    let view = usage_view(&shell, cx);
    let reads = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.read.generation);
    let away_and_back = |cx: &mut VisualTestContext| {
        shell.update_in(cx, |shell, window, cx| {
            shell.show_skills(&ShowSkills, window, cx);
        });
        settle(cx);
        show_usage(&shell, cx);
        settle_library(cx);
    };
    let first = reads(cx);

    away_and_back(cx);
    assert_eq!(reads(cx), first, "a return within a minute reads nothing");

    shell.update_in(cx, |shell, window, cx| {
        shell.show_skills(&ShowSkills, window, cx);
    });
    settle(cx);
    view.update(cx, UsageView::refresh_if_shown);
    show_usage(&shell, cx);
    settle_library(cx);
    assert_eq!(
        reads(cx),
        first + 1,
        "a Library change while away reads again"
    );

    cx.update(|_, cx| cx.set_global(PinnedClock(start + OVERVIEW_FRESH_MS)));
    away_and_back(cx);
    assert_eq!(reads(cx), first + 2, "a minute later reads again");
}

fn focused_id(cx: &mut VisualTestContext) -> Option<gpui::ElementId> {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .filter(|node| node.focused() == Some(true))
            .max_by_key(|node| node.path().len())
            .and_then(|node| node.path().last().cloned())
    })
}

#[gpui::test]
fn the_selection_bar_moves_focus_with_the_arrow_keys(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let ids = candidate_ids(&view, cx);
    view.update(cx, |view, cx| view.set_selected(&ids[0], true, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").role(),
            Some(Role::Toolbar)
        );
    });
    let keep = gpui::ElementId::from("usage-selection-keep");
    let automatic_invocation_off =
        gpui::ElementId::from("usage-selection-automatic-invocation-off");
    let turn_off = gpui::ElementId::from("usage-selection-turn-off");
    for _ in 0..120 {
        if focused_id(cx).as_ref() == Some(&keep) {
            break;
        }
        cx.update(gpui::Window::focus_next);
    }
    assert_eq!(focused_id(cx), Some(keep.clone()), "Tab reaches Keep");

    cx.simulate_keystrokes("right");
    assert_eq!(focused_id(cx), Some(automatic_invocation_off));
    cx.simulate_keystrokes("left");
    assert_eq!(focused_id(cx), Some(keep.clone()));
    cx.simulate_keystrokes("left");
    assert_eq!(focused_id(cx), Some(turn_off), "Left wraps to the last");
    cx.simulate_keystrokes("right");
    assert_eq!(focused_id(cx), Some(keep), "Right wraps to the first");
}
