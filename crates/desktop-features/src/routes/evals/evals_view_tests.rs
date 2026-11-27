use super::*;
use crate::actions::ShowEvals;
use crate::routes::evals::evals_presenters::tests::{card, case, summary};
use crate::routes::evals::evals_presenters::{EvalsPage, evals_page};
use crate::shell::desktop_shell::KitlingDesktop;
use crate::test_harness::{settle, shell_window};
use desktop_ui::rendered_node;
use domain::eval_result::{GraderFailure, TrialOutcome};
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;
use engine::eval_overview::{EvalFailure, EvalRanOn, TryComparison, TryView};
use engine::eval_statistics::{CaseChange, ChangeVerdict};
use gpui::VisualTestContext;

fn evals_view(shell: &Entity<KitlingDesktop>, cx: &VisualTestContext) -> Entity<EvalsView> {
    shell.read_with(cx, |shell, _| {
        shell
            .evals_view
            .clone()
            .unwrap_or_else(|| panic!("visiting Evals builds its view"))
    })
}

fn show_evals(shell: &Entity<KitlingDesktop>, cx: &mut VisualTestContext) -> Entity<EvalsView> {
    shell.update_in(cx, |shell, window, cx| {
        shell.show_evals(&ShowEvals, window, cx);
    });
    settle(cx);
    evals_view(shell, cx)
}

fn case_id(id: &str) -> CaseId {
    CaseId::try_new(id).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

fn failed_try() -> TryView {
    TryView {
        trial_no: 1,
        outcome: TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "the skill loads".to_owned(),
                observed: "the skill didn't load".to_owned(),
            }],
        },
        steps: Vec::new(),
    }
}

fn tries(id: &str, harness: HarnessId) -> TryComparison {
    TryComparison {
        case_id: case_id(id),
        harness,
        prompt: None,
        current: vec![failed_try(), failed_try()],
        baseline: Vec::new(),
    }
}

/// A skill that ran in Claude Code and Codex, where only Codex failed `asks`; the tries list
/// both harnesses' tries of `asks`, Claude Code's first.
fn two_harness_skill() -> EvalSkillCard {
    let mut card = card(
        summary(
            Some(86),
            Some(ChangeVerdict::Worse),
            vec![
                case("asks", 3, Some(3), CaseChange::Same),
                engine::eval_summary::CaseSummary {
                    harness: HarnessId::Codex,
                    ..case("asks", 0, Some(3), CaseChange::Regressed)
                },
            ],
        ),
        true,
    );
    card.ran_on.push(EvalRanOn {
        harness: HarnessId::Codex,
        version: "0.140.0".to_owned(),
        model: "gpt".to_owned(),
    });
    card.failures = vec![EvalFailure {
        case_id: case_id("asks"),
        harness: HarnessId::Codex,
        outcome: failed_try().outcome,
    }];
    card.tries = vec![
        tries("asks", HarnessId::ClaudeCode),
        tries("asks", HarnessId::Codex),
    ];
    card
}

fn overview_of(cards: Vec<EvalSkillCard>) -> EvalOverview {
    EvalOverview {
        skills: cards,
        untested: Vec::new(),
    }
}

fn named(name: &str, card: EvalSkillCard) -> EvalSkillCard {
    EvalSkillCard {
        resource_id: resource(name),
        name: name.to_owned(),
        ..card
    }
}

fn resource(name: &str) -> ResourceId {
    ResourceId::try_new(name).unwrap_or_else(|error| panic!("{error:?}: valid"))
}

/// Three tested skills, listed alpha, beta, gamma.
fn three_skills() -> EvalOverview {
    let tested = || {
        card(
            summary(
                Some(92),
                None,
                vec![case("asks", 3, None, CaseChange::NoBaseline)],
            ),
            false,
        )
    };
    overview_of(vec![
        named("gamma", tested()),
        named("alpha", tested()),
        named("beta", tested()),
    ])
}

fn selected(view: &Entity<EvalsView>, cx: &VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| {
        view.selected.as_ref().map(|id| id.as_str().to_owned())
    })
}

fn page(view: &Entity<EvalsView>, cx: &VisualTestContext) -> Rc<EvalsPage> {
    view.read_with(cx, |view, _| {
        view.page
            .clone()
            .unwrap_or_else(|| panic!("a shown overview has a page"))
    })
}

/// See a try opens the tries of the harness that failed, not the first harness's tries of a
/// test with the same name.
#[gpui::test]
fn see_a_try_opens_the_failing_harness_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
    });
    settle(cx);
    let see = cx.update(|window, _| rendered_node(window, ("evals-see-try", 0_usize)));
    cx.simulate_click(see.bounds().center(), gpui::Modifiers::none());
    settle(cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.viewer),
        Some(TryViewer {
            comparison: 1,
            index: 0
        })
    );
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-try-viewer").label(),
            Some("asks · Codex")
        );
    });
}

/// A read keeps the selection while its skill is still listed and moves it to the first row
/// when it is gone; the page shows the selected skill.
#[gpui::test]
fn a_read_keeps_the_selection_or_moves_it_to_the_first_row(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("alpha"),
        "the first row"
    );
    view.update(cx, |view, cx| view.select(resource("gamma"), cx));
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("gamma"),
        "still listed"
    );
    let mut without_gamma = three_skills();
    without_gamma.skills.retain(|card| card.name != "gamma");
    view.update(cx, |view, cx| {
        view.show_overview_for_test(without_gamma, 0, cx);
    });
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("alpha"),
        "gone: the first row"
    );
    assert_eq!(
        page(&view, cx).selected().map(ResourceId::as_str),
        Some("alpha")
    );
}

/// More actions → Add eval in the Library opens the Evals page on that skill, so the page
/// behind its sheet is the skill the sheet is for.
#[gpui::test]
fn add_eval_from_the_library_selects_its_skill(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update_in(cx, |view, window, _| {
        view.add_eval_when_read(resource("gamma"), window);
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    assert_eq!(selected(&view, cx).as_deref(), Some("gamma"));
    assert_eq!(
        page(&view, cx).selected().map(ResourceId::as_str),
        Some("gamma")
    );
}

/// Cancelling a sheet opened from the Library goes back to the Library, where the person was.
#[gpui::test]
fn cancelling_add_eval_from_the_library_goes_back(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = crate::test_harness::root_shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update_in(cx, |view, window, _| {
        view.add_eval_when_read(resource("gamma"), window);
    });
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    settle(cx);
    assert!(view.read_with(cx, |view, _| view.sheet().is_some()));
    view.update(cx, |view, cx| assert!(view.sheet_cancelled(cx)));
    settle(cx);
    let route = shell.read_with(cx, |shell, cx| shell.shell_state().read(cx).route());
    assert_eq!(route, Route::Resources);
}

/// A stale read's answer changes nothing.
#[gpui::test]
fn a_stale_read_is_ignored(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    let shown = page(&view, cx);
    view.update(cx, |view, cx| {
        let stale = view.generation.wrapping_sub(1);
        view.receive(stale, 0, Ok(EvalOverview::default()), cx);
    });
    assert!(Rc::ptr_eq(&shown, &page(&view, cx)));
}

/// ↑ and ↓ move the selection a row at a time and stop at either end of the list.
#[gpui::test]
fn select_by_stays_inside_the_list(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(three_skills(), 0, cx);
    });
    for (step, expected) in [
        (-1, "alpha"),
        (1, "beta"),
        (1, "gamma"),
        (1, "gamma"),
        (-5, "alpha"),
        (5, "gamma"),
    ] {
        view.update(cx, |view, cx| view.select_by(step, cx));
        assert_eq!(selected(&view, cx).as_deref(), Some(expected), "{step}");
    }
}

/// ← and → move between a test's tries and stop at its first and last.
#[gpui::test]
fn move_try_stays_inside_the_test_s_tries(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview_of(vec![two_harness_skill()]), 0, cx);
    });
    cx.update(|window, cx| view.update(cx, |view, cx| view.open_try(1, window, cx)));
    for (step, expected) in [(-1, 0), (1, 1), (1, 1), (-3, 0)] {
        view.update(cx, |view, cx| view.move_try(step, cx));
        assert_eq!(
            view.read_with(cx, |view, _| view.viewer),
            Some(TryViewer {
                comparison: 1,
                index: expected
            }),
            "{step}"
        );
    }
    view.update(cx, |view, cx| view.select(resource("frontend-design"), cx));
    assert!(
        view.read_with(cx, |view, _| view.viewer.is_some()),
        "same skill: stays open"
    );
}

/// The page is derived once per read and once per new selection, never by a frame: drawing
/// again reuses it, and it equals the presenter's page for the same overview.
#[gpui::test]
fn the_page_is_derived_per_read_not_per_frame(cx: &mut gpui::TestAppContext) {
    let (shell, cx) = shell_window(cx);
    let view = show_evals(&shell, cx);
    let overview = three_skills();
    view.update(cx, |view, cx| {
        view.show_overview_for_test(overview.clone(), 0, cx);
    });
    settle(cx);
    let read = page(&view, cx);
    assert_eq!(
        *read,
        evals_page(&overview, None, 0, EvalsView::harnesses())
    );
    view.update(cx, |_, cx| cx.notify());
    settle(cx);
    assert!(
        Rc::ptr_eq(&read, &page(&view, cx)),
        "a frame derives nothing"
    );
    view.update(cx, |view, cx| view.select(resource("alpha"), cx));
    assert!(
        Rc::ptr_eq(&read, &page(&view, cx)),
        "the same selection derives nothing"
    );
    view.update(cx, |view, cx| view.select(resource("beta"), cx));
    let selected = page(&view, cx);
    assert!(!Rc::ptr_eq(&read, &selected));
    assert_eq!(selected.selected().map(ResourceId::as_str), Some("beta"));
    cx.update(|window, _| {
        assert_eq!(
            rendered_node(window, "evals-inspector").label(),
            selected
                .inspector
                .as_ref()
                .map(|inspector| inspector.region_label.as_ref())
        );
        assert_eq!(
            rendered_node(window, ("evals-row", 1_usize)).selected(),
            Some(true)
        );
    });
}
