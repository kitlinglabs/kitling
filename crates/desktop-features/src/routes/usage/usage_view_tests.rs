use super::*;
use crate::actions::{NavigateBack, NavigateForward, ShowResources, ShowUsage};
use crate::busy_backoff::BUSY_BACKOFF;
use crate::routes::usage::usage_presenters::tests::overview;
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{
    TempLibrary, nth_keyed as nth, open_library, settle, settle_library, shell_window,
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

fn drawn(id: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        gpui_base::test_support::snapshots(window)
            .iter()
            .any(|node| node.path().last() == Some(&gpui::ElementId::from(id)))
    })
}

/// A seeded overview draws the headline over one bar per harness of what loads at session start,
/// every section, and the footnote, under the page heading and its period control.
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
        .trim
        .as_ref()
        .and_then(|trim| {
            trim.groups
                .iter()
                .find(|group| group.kind == TrimGroupKind::Used)
        })
        .unwrap_or_else(|| panic!("the overview has used rows"));

    cx.update(|window, _| {
        let title = rendered_node(window, "usage-title");
        assert_eq!(title.role(), Some(Role::Heading));
        assert_eq!(title.label(), Some("Usage"));
        let headline = rendered_node(window, "usage-headline-title");
        assert_eq!(headline.role(), Some(Role::Heading));
        assert_eq!(
            headline.label(),
            Some("Your instructions are most of what loads before you type")
        );
        assert_eq!(
            rendered_node(window, "usage-context").label(),
            Some(
                "Your instructions are most of what loads before you type. 2.4k of 4.2k tokens \
                 at session start in each of your 2 harnesses"
            )
        );
        let context = page
            .context
            .as_ref()
            .unwrap_or_else(|| panic!("the harnesses load something"));
        assert_eq!(context.bars.len(), 2, "each harness that loads anything");
        assert_eq!(
            rendered_node(window, "usage-context-bar-claude-code").label(),
            Some("Claude Code, 4,180 tokens: Instructions 2,400, Skill list 1,700, Agents 80")
        );
        for (id, heading) in [
            ("usage-trim", "What you can trim"),
            ("usage-instructions", "Instructions"),
        ] {
            let section = rendered_node(window, id);
            assert_eq!(section.role(), Some(Role::Group), "{id}");
            assert_eq!(section.label(), Some(heading), "{id}");
        }
        assert_eq!(
            rendered_node(window, nth("usage-trim-row", 0, window)).label(),
            Some(used.rows[0].label.as_str())
        );
        assert_eq!(
            rendered_node(window, "usage-trim-used").label(),
            Some(used.title.as_str())
        );
        assert_eq!(
            rendered_node(window, ("usage-instructions-row", 0_usize)).label(),
            Some(page.instructions[0].label.as_str())
        );
    });
    assert!(drawn("usage-footnote", cx));
    assert!(!drawn("usage-notice", cx), "enough history: no notice");
    assert!(
        !drawn("usage-trim-suggested", cx),
        "nothing to suggest, no group"
    );
}

/// Each group is a tab, the first shown; the selection belongs to Suggested to delete, so
/// leaving it clears the selection rather than leaving it out of sight.
#[gpui::test]
fn tabs_choose_the_group_and_leaving_suggested_clears_the_selection(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut overview = overview_with_candidates();
    overview.listed_counts.not_judged.new = 4;
    let suggested_title = usage_page(&overview, &UsageHistory::Read, 0)
        .trim
        .and_then(|trim| {
            trim.groups
                .into_iter()
                .find(|group| group.kind == TrimGroupKind::Suggested)
        })
        .map_or_else(
            || panic!("the overview has suggested rows"),
            |group| group.title,
        );
    view.update(cx, |view, cx| view.show_overview_for_test(overview, 0, cx));
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-suggested").label(),
            Some(suggested_title.as_str())
        );
        assert!(
            rendered_node(window, nth("usage-trim-row", 0, window))
                .label()
                .is_some_and(|label| label.starts_with("seo-hreflang")),
        );
    });
    assert!(!drawn("usage-trim-used", cx), "one group at a time");
    assert!(
        drawn("usage-trim-select-all", cx),
        "Suggested to delete selects"
    );

    let ids = candidate_ids(&view, cx);
    view.update(cx, |view, cx| view.set_selected(&ids[0], true, cx));
    view.update(cx, |view, cx| {
        view.choose_trim_tab(TrimGroupKind::Used, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.selected.is_empty()));
    assert!(!drawn("usage-trim-select-all", cx));
    assert!(!drawn("usage-selection-bar", cx));
    assert!(!drawn("usage-trim-suggested", cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-used").label(),
            Some("Used · 2")
        );
        assert!(
            rendered_node(window, nth("usage-trim-row", 0, window))
                .label()
                .is_some_and(|label| label == "review"),
            "row ids count within the shown group"
        );
    });
}

/// The fixed columns keep their widths beside a long name: the name column takes only what is
/// left, so neither the column names nor a row's cells run into each other.
#[gpui::test]
fn the_trim_columns_keep_their_widths(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let every = rendered_node(window, "usage-trim-sort-every-session").bounds();
        let each = rendered_node(window, "usage-trim-sort-each-use").bounds();
        let name = rendered_node(window, nth("usage-trim-row", 0, window)).bounds();
        let panel = rendered_node(window, "usage-trim-panel").bounds();
        assert!(
            every.right() <= each.left(),
            "Every session ends at {:?}, past Tokens each use at {:?}",
            every.right(),
            each.left()
        );
        assert!(
            name.right() < every.left(),
            "the name cell ends at {:?}, past Every session at {:?}",
            name.right(),
            every.left()
        );
        assert!(
            each.right() <= panel.right(),
            "Tokens each use ends at {:?}, past the panel at {:?}",
            each.right(),
            panel.right()
        );
    });
}

/// Every session and Each use sort the table largest first; until one is chosen each group
/// keeps its own order.
#[gpui::test]
fn the_number_columns_sort_the_table(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut overview = overview_with_candidates();
    overview.candidates[2].per_use_tokens = Some(9_000);
    view.update(cx, |view, cx| view.show_overview_for_test(overview, 0, cx));
    settle(cx);
    let first = |cx: &mut VisualTestContext| {
        cx.update(|window, _| {
            rendered_node(window, nth("usage-trim-row", 0, window))
                .label()
                .and_then(|label| label.split(',').next())
                .map(str::to_owned)
        })
    };
    assert_eq!(first(cx).as_deref(), Some("seo-hreflang"));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-sort-each-use").label(),
            Some("Sort by Tokens each use, largest first")
        );
    });

    view.update(cx, |view, cx| view.sort_trim(TrimSort::EachUse, cx));
    settle(cx);
    assert_eq!(
        first(cx).as_deref(),
        Some("review"),
        "9,000 tokens each use"
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-sort-each-use").label(),
            Some("Sorted by Tokens each use, largest first")
        );
    });

    view.update(cx, |view, cx| view.sort_trim(TrimSort::EverySession, cx));
    settle(cx);
    assert_eq!(first(cx).as_deref(), Some("seo-hreflang"));
}

/// A skill list near its limit is the headline, and its bar says how full it is.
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
            rendered_node(window, "usage-headline-title").label(),
            Some("Claude Code’s skill list is 92% full")
        );
        assert_eq!(
            rendered_node(window, "usage-context-bar-claude-code").label(),
            Some(
                "Claude Code, 4,180 tokens: Instructions 2,400, Skill list 1,700, Agents 80, \
                 skill list 92% full"
            )
        );
    });
}

/// Sections without rows are left out, and thin history says so above what remains.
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
    assert!(drawn("usage-trim", cx), "what was seen is still listed");
}

/// Only the latest read's answer is shown: an older read finishing late is dropped.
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

/// A new period is a history step: Back and Forward restore it on the Usage page.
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
        shell.show_resources(&ShowResources, window, cx);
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

/// Visiting Usage over a real Library reads its overview through the supervisor.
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

use crate::routes::usage::usage_presenters::TrimGroupKind;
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

fn notice_count(cx: &mut VisualTestContext) -> usize {
    cx.update(|window, cx| window.notifications(cx).len())
}

/// A Can go row for a real Resource of `library`, at its current version.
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

/// A real Library with one Skill per name, Usage showing them all as candidates.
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
    view.update(cx, |view, cx| view.show_overview_for_test(seeded, 0, cx));
    settle(cx);
    (library, ids, shell, view, cx)
}

/// Not used draws a row per candidate with named controls, and the selection bar only once a
/// row is chosen, totalling what deleting the selection frees.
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
            rendered_node(window, "usage-trim").label(),
            Some("What you can trim")
        );
        assert_eq!(
            rendered_node(window, nth("usage-trim-select", 0, window)).label(),
            Some("Select seo-hreflang")
        );
        assert_eq!(
            rendered_node(window, nth("usage-trim-more", 2, window)).label(),
            Some("More for review")
        );
        assert_eq!(
            rendered_node(window, "usage-instructions-edit-0").label(),
            Some("Edit CLAUDE.md")
        );
        assert_eq!(
            rendered_node(window, "usage-trim-suggested").label(),
            Some("Suggested to delete · 3")
        );
    });
    assert!(!drawn("usage-selection-bar", cx), "nothing selected");
    assert!(
        !drawn("usage-trim-showing-suggested", cx),
        "the list is whole"
    );
    assert!(
        !drawn("usage-trim-show-all-suggested", cx),
        "three rows fit"
    );

    let ids = candidate_ids(&view, cx);
    view.update(cx, |view, cx| {
        view.set_selected(&ids[0], true, cx);
        view.set_selected(&ids[1], true, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("2 selected · frees 1,500 tokens a session")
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

    view.update(cx, |view, cx| view.select_all(true, cx));
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.all_selected()));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("3 selected · frees 1,590 tokens a session")
        );
    });
    view.update(cx, |view, cx| view.select_all(false, cx));
    settle(cx);
    assert!(!drawn("usage-selection-bar", cx));
}

/// [`overview_with_candidates`] with six more, so Not used holds more rows than it shows.
fn overview_with_many_candidates() -> engine::insights::usage_overview::UsageOverview {
    let mut many = overview_with_candidates();
    for name in ["pptx", "xlsx", "docx", "pdf", "csv", "odt"] {
        many.candidates
            .push(candidate(name, 60, DeletionCandidate::NeverUsed));
    }
    many.candidate_count = many.candidates.len();
    many.listed_counts.not_used = many.candidate_count;
    many
}

/// More than eight rows collapse behind Show all; Select all shows them all, so nothing is
/// selected out of sight.
#[gpui::test]
fn the_trim_list_shows_eight_rows_until_asked_for_all(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_many_candidates(), 0, cx);
    });
    settle(cx);

    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-show-all-suggested").label(),
            Some("Show all 9")
        );
        let _ = rendered_node(window, nth("usage-trim-row", 7, window));
    });
    let has_ninth = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
            crate::test_harness::keyed_rows("usage-trim-row", window).len() > 8
        })
    };
    assert!(!has_ninth(cx), "the ninth row waits for Show all");

    view.update(cx, |view, cx| {
        view.show_all_in(TrimGroupKind::Suggested, true, cx);
    });
    settle(cx);
    assert!(has_ninth(cx));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-show-all-suggested").label(),
            Some("Show fewer")
        );
    });

    view.update(cx, |view, cx| {
        view.show_all_in(TrimGroupKind::Suggested, false, cx);
    });
    view.update(cx, |view, cx| view.select_all(true, cx));
    settle(cx);
    assert!(has_ninth(cx), "Select all shows what it selected");
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-selection-bar").label(),
            Some("9 selected · frees 1,950 tokens a session")
        );
    });
}

/// The ⋯ menu offers Keep, Edit description, Open in Library, and Delete.
#[gpui::test]
fn a_rows_menu_offers_keep_edit_open_and_delete(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
    });
    settle(cx);
    let center = cx.update(|window, _| {
        rendered_node(window, nth("usage-trim-more", 0, window))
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
    for item in ["Keep ", "Edit description of ", "Open ", "Delete "] {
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

/// While session history is first read, the trim list says so and shows only what was used so
/// far; once it is read, every group shows.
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
        let status = rendered_node(window, "usage-trim-status");
        assert_eq!(status.role(), Some(Role::Status));
        assert_eq!(
            status.label(),
            Some(crate::routes::usage::usage_presenters::READING_HISTORY)
        );
        assert_eq!(
            rendered_node(window, "usage-trim-used").label(),
            Some("Used so far · 2")
        );
    });
    assert!(!drawn("usage-trim-suggested", cx), "no use yet may change");
    assert!(
        drawn("usage-trim-placeholders", cx),
        "the groups to come keep their place"
    );
    view.update(cx, |view, cx| {
        view.library.update(cx, |library, cx| {
            library.set_usage_history_reading(vec![domain::harness::HarnessId::Codex], cx);
        });
    });
    settle(cx);
    cx.update(|window, _| {
        assert!(
            rendered_node(window, "usage-trim-status")
                .label()
                .is_some_and(|label| label.contains("Still reading Codex sessions"))
        );
    });

    set_read(true, cx);
    assert!(!drawn("usage-trim-status", cx));
    assert!(!drawn("usage-trim-placeholders", cx));
    assert!(drawn("usage-trim-suggested", cx));
}

/// A reading status naming every harness still to go wraps inside the trim panel instead of
/// running past its edge.
#[gpui::test]
fn a_long_reading_status_wraps_inside_the_trim_panel(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_with_candidates(), 0, cx);
        view.library.update(cx, |library, cx| {
            library.set_usage_history_read(false, cx);
            library.set_usage_history_reading(domain::harness::HarnessId::BUILT_IN.to_vec(), cx);
        });
    });
    settle(cx);
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        let panel = rendered_node(window, "usage-trim-panel").bounds();
        let text = rendered_node(window, "usage-trim-status-text").bounds();
        assert!(
            text.right() <= panel.right(),
            "status text ends at {:?}, past the panel's edge at {:?}",
            text.right(),
            panel.right()
        );
    });
}

/// A new period keeps the old numbers until the answer arrives, and says it is updating; a
/// background re-read of the same period changes nothing the reader asked for, so it says
/// nothing.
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

/// A capped group says how much it shows; rows without enough evidence wait behind a tab whose
/// group title counts them.
#[gpui::test]
fn the_trim_list_says_when_it_is_capped_or_too_early(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    let mut capped = overview_with_candidates();
    capped.candidate_count = 250;
    view.update(cx, |view, cx| view.show_overview_for_test(capped, 0, cx));
    settle(cx);
    assert!(
        drawn("usage-trim-showing-suggested", cx),
        "Showing 3 of 250"
    );

    let mut held = overview();
    held.held_back.new = 150;
    held.listed_counts.not_judged.new = 150;
    view.update(cx, |view, cx| view.show_overview_for_test(held, 0, cx));
    settle(cx);
    assert!(!drawn("usage-trim-too-early", cx), "Used is the first tab");
    view.update(cx, |view, cx| {
        view.choose_trim_tab(TrimGroupKind::TooEarly, cx);
    });
    settle(cx);
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "usage-trim-too-early").label(),
            Some("Too early to tell · 150")
        );
    });
}

/// Delete of one row asks as the Library does, deletes it everywhere, and reads Usage again.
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

    assert!(library.head(&ids[0]).is_err(), "the Resource was deleted");
    assert!(
        candidate_ids(&view, cx).is_empty(),
        "Usage was read again after the delete"
    );
    assert_eq!(notice_count(cx), 1, "the delete says it was done");
}

/// The rows Usage draws now, by Resource.
fn drawn_usage_rows(cx: &mut VisualTestContext) -> Vec<gpui::ElementId> {
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
        crate::test_harness::keyed_rows("usage-trim-more", window)
    })
}

/// The frame after Delete is pressed no longer draws the row, before the write has run.
#[gpui::test]
fn a_deleted_row_leaves_usage_before_the_write_commits(cx: &mut gpui::TestAppContext) {
    let (library, ids, shell, view, cx) = usage_over_candidates(cx, &["Alpha", "Review"]);
    let row = |id: &ResourceId| desktop_ui::keyed_id("usage-trim-more", id.as_str().to_owned());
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
    assert!(library.head(&ids[1]).is_err(), "the delete committed");
    assert!(!drawn_usage_rows(cx).contains(&row(&ids[1])));
}

/// A row whose Resource changed since Usage read it is read again at its current version: the
/// sheet shows that plan with "This changed since you opened it.", and nothing goes until
/// Delete is pressed.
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
    assert!(library.head(&ids[0]).is_err(), "the press deleted it");
}

/// Several rows are deleted in turn after one sheet; a row whose Resource changed since Usage
/// read it is read again at its current version, the sheet says it changed, and all go on the
/// press.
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

    assert!(library.head(&ids[0]).is_err(), "Alpha went");
    assert!(
        library.head(&ids[1]).is_err(),
        "Beta went at its current version"
    );
    assert!(library.head(&ids[2]).is_err(), "Gamma went");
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

/// Delete in the open Delete sheet.
fn press_delete(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) {
    shell.update_in(cx, |shell, window, cx| {
        shell.resource_route.update(cx, |route, cx| {
            route.confirm_delete_sheet(window, cx);
        });
    });
}

/// Keep applies at once and hides the row; its notice's Undo takes the Keep back.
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

/// Keep of more rows than the write lane holds requests keeps every one, in one write, and says
/// so once.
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

/// Edit opens the Resource in the Library and its editor once the detail loads.
#[gpui::test]
fn edit_opens_the_editor_for_that_resource(cx: &mut gpui::TestAppContext) {
    let (_library, ids, shell, view, cx) = usage_over_candidates(cx, &["Review"]);
    view.update(cx, |_, cx| {
        cx.emit(UsageViewEvent::EditResource(ids[0].clone()));
    });
    settle_library(cx);
    shell.read_with(cx, |shell, cx| {
        assert_eq!(shell.route(cx), Route::Resources);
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

/// Every control the page adds is a Tab stop: Totals by harness, Select all, the sortable
/// columns, a row's name and ⋯ menu, Show all, and Edit.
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
    for _ in 0..120 {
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
    let (first_open, first_more) = cx.update(|window, _| {
        (
            nth("usage-trim-open", 0, window),
            nth("usage-trim-more", 0, window),
        )
    });
    for stop in [
        first_open,
        first_more,
        gpui::ElementId::from("usage-trim-show-all-suggested"),
        gpui::ElementId::from("usage-instructions-edit-0"),
        gpui::ElementId::from("usage-trim-select-all"),
        gpui::ElementId::from("usage-trim-sort-every-session"),
        gpui::ElementId::from("usage-trim-sort-each-use"),
    ] {
        assert!(
            reached.contains(&stop),
            "{stop:?} is not a Tab stop: {reached:?}"
        );
    }
}

/// The page is derived once per overview and history, not on every render: redrawing reuses
/// it, and a new answer derives it again.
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
    assert!(drawn("usage-trim", cx));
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
    assert!(drawn("usage-trim", cx), "the shown page stays");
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

/// Try again clears the error at once: the page shows it is loading, never the old error while
/// the new read runs.
#[gpui::test]
fn retrying_clears_the_error(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    show_usage(&shell, cx);
    let view = usage_view(&shell, cx);
    view.update(cx, |view, cx| {
        view.has_library = true;
        let ticket = view.begin_read_for_test();
        view.receive_for_test(ticket, Err(failed("the disk went away")), cx);
    });
    settle(cx);
    assert!(drawn("usage-error", cx), "a first read that fails says so");
    view.update(cx, |view, cx| {
        view.begin_read_for_test();
        cx.notify();
    });
    settle(cx);
    assert!(!drawn("usage-error", cx), "retrying clears the error");
    assert!(drawn("usage-loading", cx), "and shows the read running");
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
    assert!(drawn("usage-trim", cx));
    assert!(!drawn("usage-error", cx));
}

/// Busy during a refresh keeps the page and says nothing at all.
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
    assert!(drawn("usage-trim", cx));
    assert!(!drawn("usage-error", cx));
    assert!(
        !drawn("usage-refresh-failed", cx),
        "busy is not a failure yet"
    );
}

/// A Library that stays busy past every retry is a failure after all, with Try again.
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
        !drawn("usage-trim", cx),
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
        drawn("usage-trim", cx),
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

/// A return to Usage within a minute shows the overview it has; one after a Library change
/// made while the page was away, or a minute later, reads it again.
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
            shell.show_resources(&ShowResources, window, cx);
        });
        settle(cx);
        show_usage(&shell, cx);
        settle_library(cx);
    };
    let first = reads(cx);

    away_and_back(cx);
    assert_eq!(reads(cx), first, "a return within a minute reads nothing");

    shell.update_in(cx, |shell, window, cx| {
        shell.show_resources(&ShowResources, window, cx);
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

/// The id of the focused element, as last drawn: the deepest node reporting focus, since a
/// container holding the focus reports it too.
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

/// The selection bar is a toolbar: Left and Right move between Keep and Delete, wrapping at
/// either end, while Tab still enters and leaves through its buttons.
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
