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
        .loads
        .as_ref()
        .and_then(|loads| {
            loads
                .groups
                .iter()
                .find(|group| group.kind == GroupKind::Used)
        })
        .unwrap_or_else(|| panic!("the overview has used rows"));

    cx.update(|window, _| {
        let title = rendered_node(window, "usage-title");
        assert_eq!(title.role(), Some(Role::Heading));
        assert_eq!(title.label(), Some("Usage"));
        let context = page
            .context
            .as_ref()
            .unwrap_or_else(|| panic!("the harnesses load something"));
        assert_eq!(context.bars.len(), 1, "both harnesses load the same");
        assert_eq!(
            rendered_node(window, "usage-context-bar-claude-code").label(),
            Some(
                "Claude Code and Cursor, about 4.2k tokens each: Instructions 2.4k, Skill list \
                 1.7k, Agents 100"
            )
        );
        for (id, heading) in [
            ("usage-context", "Loaded at session start"),
            ("usage-loads", "Everything that loads"),
            ("usage-instructions", "Instructions"),
        ] {
            let section = rendered_node(window, id);
            assert_eq!(section.role(), Some(Role::Group), "{id}");
            assert_eq!(section.label(), Some(heading), "{id}");
        }
        assert_eq!(
            rendered_node(window, nth("usage-row", 0, window)).label(),
            Some(used.rows[0].label.as_str())
        );
        assert_eq!(
            rendered_node(window, "usage-group-used").label(),
            Some(used.title.as_str())
        );
        assert_eq!(
            rendered_node(window, ("usage-instructions-row", 0_usize)).label(),
            Some(page.instructions[0].label.as_str())
        );
        assert_eq!(
            rendered_node(window, "usage-loads-note").label(),
            Some("Everything that loads was used in the last 30 days.")
        );
    });
    assert!(
        !drawn("usage-cleanup-summary", cx),
        "nothing to suggest, no summary"
    );
    assert!(
        !drawn("usage-notice", cx),
        "Claude Code reports usage: Cursor not reporting is no banner"
    );
    assert!(
        !drawn("usage-set-up-harnesses", cx),
        "Claude Code reports usage: nothing to set up"
    );
}

/// Everything that loads shows in one list, every group open: the suggestions, what Kitling
/// can't judge yet, then what you use, every row selectable.
#[gpui::test]
fn every_group_lists_in_one_list(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let groups = cx.update(|window, _| {
        [
            "usage-group-copies",
            "usage-group-never-used",
            "usage-group-not-recently",
            "usage-group-used",
        ]
        .map(|id| rendered_node(window, id).bounds().top())
    });
    assert!(
        groups.is_sorted(),
        "suggestions, safest first, then what you use: {groups:?}"
    );
    assert_eq!(
        cx.update(|window, _| crate::test_harness::keyed_rows("usage-row", window).len()),
        5,
        "every row shows, none behind a toggle"
    );

    // A used row selects too, and can't be kept: only a suggestion can.
    let review = desktop_app::test_id::<ResourceId>("resource:review");
    view.update(cx, |view, cx| view.set_selected(&review, true, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("1 selected, frees 120 tokens a session")
        );
    });
    assert!(!drawn("usage-selection-keep", cx));
    assert!(drawn("usage-selection-delete", cx));
    assert!(
        !drawn(
            desktop_ui::keyed_id("usage-row-keep", review.as_str().to_owned()),
            cx
        ),
        "a used row has no Keep"
    );
}

/// The rows of every group line up: the cost and menu of a suggestion and of a used row share
/// their columns, Keep or not.
#[gpui::test]
fn the_rows_of_every_group_line_up(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    redraw(cx);
    cx.update(|window, _| {
        let more = |key: &str| {
            rendered_node(
                window,
                desktop_ui::keyed_id("usage-row-more", key.to_owned()),
            )
            .bounds()
        };
        let suggestion = more("resource:seo-hreflang");
        let used = more("resource:review");
        assert_eq!(suggestion.left(), used.left());
        assert_eq!(suggestion.right(), used.right());
        let name = rendered_node(window, nth("usage-row", 0, window)).bounds();
        let section = rendered_node(window, "usage-loads").bounds();
        assert!(
            name.right() <= section.right(),
            "the row ends at {:?}, past the section at {:?}",
            name.right(),
            section.right()
        );
    });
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
                "Claude Code, 4,180 tokens: Instructions 2,400, Skill list 1,700, Agents 80, \
                 skill list 92% full"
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

    assert!(drawn("usage-notice", cx));
    assert!(drawn("usage-context", cx));
    assert!(
        drawn("usage-group-used", cx),
        "what was seen is still listed"
    );
    assert!(
        !drawn("usage-loads-note", cx),
        "the notice says why nothing is suggested"
    );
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

    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-loads").label(),
            Some("Everything that loads")
        );
        assert_eq!(
            rendered_node(window, "usage-cleanup-summary").label(),
            Some(
                "1.6k tokens of 4.2k loaded before you type come from 3 skills you haven’t \
                 used in the last 30 days. Before you type: 4.2k, After cleanup: 2.6k (−38%)."
            )
        );
        assert_eq!(
            rendered_node(window, "usage-cleanup-review").label(),
            Some("Review 3")
        );
        // The safest to delete first: the copy of one you use.
        assert_eq!(
            rendered_node(window, nth("usage-row-select", 0, window)).label(),
            Some("Select review")
        );
        assert_eq!(
            rendered_node(window, nth("usage-row-keep", 1, window)).label(),
            Some("Keep seo-hreflang")
        );
        assert_eq!(
            rendered_node(window, nth("usage-row", 2, window)).label(),
            Some("domain-modeling-2, Skill. Last used today, 300 tokens every session"),
            "the overview was read at 0, the day it was last used"
        );
        for (id, title) in [
            ("usage-group-copies", "Copies of ones you use (1)"),
            ("usage-group-never-used", "Never used (1)"),
            ("usage-group-not-recently", "Not used recently (1)"),
            ("usage-group-used", "Used (2)"),
        ] {
            assert_eq!(rendered_node(window, id).label(), Some(title), "{id}");
        }
        assert_eq!(
            rendered_node(window, ("usage-instructions-more", 0_usize)).label(),
            Some("More for CLAUDE.md")
        );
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
            Some("2 selected, frees 1,500 tokens a session")
        );
        assert_eq!(
            rendered_node(window, "usage-selection-delete").label(),
            Some("Delete 2")
        );
        assert_eq!(
            rendered_node(window, "usage-selection-keep").label(),
            Some("Keep")
        );
    });

    assert!(
        !drawn("usage-cleanup-review", cx),
        "the selection bar carries the actions once anything is selected"
    );

    // Review selects them all to look over.
    view.update(cx, |view, cx| view.select_all(false, cx));
    settle(cx);
    click("usage-cleanup-review", cx);
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.selected.len()), 3);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("3 selected, frees 1,590 tokens a session")
        );
    });

    // A group's checkbox selects or clears that group.
    view.update(cx, |view, cx| view.select_all(false, cx));
    settle(cx);
    click("usage-group-select-never-used", cx);
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("1 selected, frees 1,200 tokens a session")
        );
    });
    view.update(cx, |view, cx| view.select_all(false, cx));
    settle(cx);
    assert!(!drawn("usage-selection-bar", cx));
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

    let rows = |cx: &mut VisualTestContext| {
        redraw(cx);
        cx.update(|window, _| crate::test_harness::keyed_rows("usage-row", window).len())
    };
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-show-all-never-used").label(),
            Some("Show 2 more")
        );
    });
    assert_eq!(
        rows(cx),
        12,
        "a copy, eight never used, one not used recently, two used"
    );

    view.update(cx, |view, cx| {
        view.show_all_in(GroupKind::NeverUsed, true, cx);
    });
    settle(cx);
    assert_eq!(rows(cx), 14);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-show-all-never-used").label(),
            Some("Show fewer")
        );
    });

    view.update(cx, |view, cx| {
        view.show_all_in(GroupKind::NeverUsed, false, cx);
    });
    view.update(cx, |view, cx| view.select_all(true, cx));
    settle(cx);
    assert_eq!(rows(cx), 14, "Review shows everything it selected");
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("12 selected, frees 2,130 tokens a session")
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
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-used").label(),
            Some("Used (300)")
        );
        assert_eq!(
            rendered_node(window, "usage-group-show-all-used").label(),
            Some("Show 4 more")
        );
    });
    assert!(
        !drawn("usage-group-capped-used", cx),
        "said once the rows it can show are shown"
    );
    view.update(cx, |view, cx| view.show_all_in(GroupKind::Used, true, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-group-capped-used").label(),
            Some("Showing 12 of 300")
        );
    });
}

/// Every row's menu offers what you'd do to it: edit, open, turn off, delete.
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
            desktop_ui::keyed_id("usage-row-more", "resource:review".to_owned()),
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
            rendered_node(window, "usage-group-used").label(),
            Some("Used so far (2)")
        );
    });
    assert!(
        !drawn("usage-cleanup-summary", cx),
        "no use yet may change: nothing is suggested"
    );
    assert!(!drawn("usage-group-never-used", cx));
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
    assert!(drawn("usage-cleanup-summary", cx));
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
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-cleanup-review").label(),
            Some("Review 250"),
            "the count is the engine's, past the rows it sent"
        );
        assert!(
            rendered_node(window, "usage-cleanup-summary")
                .label()
                .is_some_and(|label| label.starts_with("At least 1.6k tokens")),
            "what the rows not sent free isn't known"
        );
    });

    let mut held = overview();
    held.held_back.new = 150;
    held.listed_counts.not_judged.new = 150;
    view.update(cx, |view, cx| view.show_overview_for_test(held, 0, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-loads-note").label(),
            Some("Nothing to suggest deleting. Kitling can’t judge 150 of these yet."),
            "150 not judged: not everything was used"
        );
        assert_eq!(
            rendered_node(window, "usage-group-not-judged").label(),
            Some("Not judged yet (150)")
        );
        assert_eq!(
            rendered_node(window, "usage-group-used").label(),
            Some("Used (2)")
        );
    });
    assert!(
        !drawn("usage-group-explainer-not-judged", cx),
        "none of the 150 is held back for a harness that doesn't report"
    );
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
    view.update(cx, |view, cx| view.select_all(true, cx));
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
    view.update(cx, |view, cx| view.select_all(true, cx));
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
    let stops = cx.update(|window, _| {
        [
            nth("usage-row-select", 0, window),
            nth("usage-row-name", 0, window),
            nth("usage-row-keep", 0, window),
            nth("usage-row-more", 0, window),
        ]
    });
    for stop in stops.into_iter().chain([
        gpui::ElementId::from("usage-cleanup-review"),
        gpui::ElementId::from("usage-group-select-never-used"),
        gpui::ElementId::from("usage-group-show-all-never-used"),
        gpui::ElementId::from("usage-group-select-used"),
        gpui::ElementId::from(("usage-instructions-more", 0_usize)),
    ]) {
        assert!(
            reached.contains(&stop),
            "{stop:?} is not a Tab stop: {reached:?}"
        );
    }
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
    assert!(drawn("usage-loads", cx));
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
    assert!(drawn("usage-loads", cx), "the shown page stays");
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
    assert!(drawn("usage-loads", cx));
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
        !drawn("usage-loads", cx),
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
        drawn("usage-loads", cx),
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
    let delete = gpui::ElementId::from("usage-selection-delete");
    for _ in 0..120 {
        if focused_id(cx).as_ref() == Some(&keep) {
            break;
        }
        cx.update(gpui::Window::focus_next);
    }
    assert_eq!(focused_id(cx), Some(keep.clone()), "Tab reaches Keep");

    cx.simulate_keystrokes("right");
    assert_eq!(focused_id(cx), Some(delete.clone()));
    cx.simulate_keystrokes("right");
    assert_eq!(focused_id(cx), Some(keep), "Right wraps to the first");
    cx.simulate_keystrokes("left");
    assert_eq!(focused_id(cx), Some(delete), "Left wraps to the last");
}
