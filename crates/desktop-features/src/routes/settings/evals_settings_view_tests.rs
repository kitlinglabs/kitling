//! Settings › Evals saves through the preference writer at once, and opens again from what it
//! saved.

use std::collections::BTreeMap;
use std::num::NonZeroU64;

use desktop_app::eval_harnesses::EvalHarnesses;
use desktop_app::preference_writer;
use domain::harness::HarnessId;
use gpui::{AppContext as _, Entity, VisualTestContext};
use runtime::preferences::eval_setup::{EvalSetup, TrialsAtOnce};

use super::EvalsSettingsView;
use crate::routes::evals::eval_setup::{ModelPick, ModelSlot};
use crate::routes::evals::evals_presenters::tests::model;
use crate::routes::evals::model_picker::ModelValue;
use crate::routes::settings::evals_settings::BUDGET_PROBLEM;

fn setup(models: &[(HarnessId, &str)]) -> EvalSetup {
    EvalSetup::new(
        models
            .iter()
            .map(|(harness, name)| (*harness, model(name)))
            .collect::<BTreeMap<_, _>>(),
        model("haiku"),
    )
    .unwrap_or_else(|error| panic!("{error}"))
}

fn saved(cx: &mut VisualTestContext) -> Option<EvalSetup> {
    cx.update(|_, cx| preference_writer::current_eval_setup(cx).0)
}

fn open(cx: &mut gpui::TestAppContext) -> (Entity<EvalsSettingsView>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::test_harness::deliver_to(&[HarnessId::ClaudeCode, HarnessId::Codex], cx);
        EvalHarnesses::install_fixed(
            vec![
                (HarnessId::ClaudeCode, "2.1.330"),
                (HarnessId::Codex, "0.98"),
            ],
            cx,
        );
    });
    let (view, cx) = cx.add_window_view(|_, cx| EvalsSettingsView::new(None, cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (view, cx)
}

fn type_budget(view: &Entity<EvalsSettingsView>, typed: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let field = view.read(cx).budget_field.as_ref().map_or_else(
            || panic!("the field is built on first render"),
            |(field, _)| field.clone(),
        );
        field.update(cx, |field, cx| {
            field.set_value(typed.to_owned(), window, cx);
            field.focus(window, cx);
        });
    });
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
}

fn reopened(cx: &mut VisualTestContext) -> (TrialsAtOnce, Option<NonZeroU64>, Option<EvalSetup>) {
    let again = cx.update(|window, cx| {
        let again = cx.new(|cx| EvalsSettingsView::new(None, cx));
        window.refresh();
        again
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let again = again.read(cx);
        (
            again.trials_at_once,
            again.budget,
            again.setup.read(cx).chosen(cx),
        )
    })
}

#[gpui::test]
fn settings_save_through_the_writer_and_open_as_saved(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        drop(preference_writer::set_eval_setup_with(
            setup(&[(HarnessId::ClaudeCode, "sonnet")]),
            cx,
            |_| Ok(()),
        ));
    });
    let (view, cx) = open(cx);
    let form = view.read_with(cx, |view, _| view.setup.clone());
    assert_eq!(
        cx.update(|_, cx| form.read(cx).chosen(cx)),
        Some(setup(&[(HarnessId::ClaudeCode, "sonnet")])),
        "the form starts from the saved setup"
    );

    let three = TrialsAtOnce::new(3).unwrap_or_else(|| panic!("3 is in range"));
    view.update(cx, |view, cx| view.set_trials_at_once(three, cx));
    type_budget(&view, "2M", cx);
    let two_million = NonZeroU64::new(2_000_000);
    assert_eq!(
        saved(cx),
        Some(
            setup(&[(HarnessId::ClaudeCode, "sonnet")])
                .with_trials_at_once(three)
                .with_run_token_budget(two_million)
        )
    );

    type_budget(&view, "lots", cx);
    assert_eq!(
        view.read_with(cx, |view, _| view
            .budget_problem
            .as_ref()
            .map(|(problem, _)| *problem)),
        Some(BUDGET_PROBLEM)
    );
    assert_eq!(
        saved(cx).and_then(|setup| setup.run_token_budget()),
        two_million,
        "a budget that doesn't read isn't saved"
    );
    type_budget(&view, "2M", cx);

    // Ticking Codex auto-selects its default model and saves both harnesses immediately.
    form.update(cx, |form, cx| form.toggle(HarnessId::Codex, true, cx));
    cx.run_until_parked();
    assert_eq!(
        saved(cx).map(|setup| setup.harnesses().collect::<Vec<_>>()),
        Some(vec![HarnessId::ClaudeCode, HarnessId::Codex])
    );
    // Codex on a model and effort: the effort is saved with it at once, and opens again.
    let high = || {
        BTreeMap::from([(
            HarnessId::Codex,
            domain::eval_suite::EvalEffort::new("high").unwrap_or_else(|error| panic!("{error}")),
        )])
    };
    cx.update(|window, cx| {
        form.update(cx, |form, cx| {
            form.pick(
                ModelSlot::Harness(HarnessId::Codex),
                ModelValue {
                    pick: ModelPick::Chosen("gpt-5-codex".to_owned()),
                    effort: high().remove(&HarnessId::Codex),
                },
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
    let both = setup(&[
        (HarnessId::ClaudeCode, "sonnet"),
        (HarnessId::Codex, "gpt-5-codex"),
    ])
    .with_efforts(high())
    .with_trials_at_once(three)
    .with_run_token_budget(two_million);
    assert_eq!(saved(cx), Some(both));

    // Opened again, the page shows what was saved.
    assert_eq!(
        reopened(cx),
        (
            three,
            two_million,
            Some(
                setup(&[
                    (HarnessId::ClaudeCode, "sonnet"),
                    (HarnessId::Codex, "gpt-5-codex"),
                ])
                .with_efforts(high())
            )
        )
    );
}

#[gpui::test]
fn a_page_shown_again_starts_from_the_saved_setup(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        drop(preference_writer::set_eval_setup_with(
            setup(&[(HarnessId::ClaudeCode, "sonnet")])
                .with_run_token_budget(NonZeroU64::new(500_000)),
            cx,
            |_| Ok(()),
        ));
    });
    let (view, cx) = open(cx);
    let form = view.read_with(cx, |view, _| view.setup.clone());
    type_budget(&view, "lots", cx);
    form.update(cx, |form, cx| form.toggle(HarnessId::ClaudeCode, false, cx));
    cx.run_until_parked();

    view.update(cx, |view, cx| view.reload_saved(None, cx));
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let (problem, budget, typed, chosen) = cx.update(|_, cx| {
        let view = view.read(cx);
        (
            view.budget_problem.clone(),
            view.budget,
            view.budget_field
                .as_ref()
                .map(|(field, _)| field.read(cx).value().to_string()),
            view.setup.read(cx).chosen(cx),
        )
    });
    assert_eq!(problem, None, "the refused budget is gone");
    assert_eq!(budget, NonZeroU64::new(500_000));
    assert_eq!(
        typed.as_deref(),
        Some("500k"),
        "the field shows the saved budget"
    );
    assert_eq!(
        chosen,
        Some(setup(&[(HarnessId::ClaudeCode, "sonnet")])),
        "the unsaved Codex tick is gone"
    );
}

#[gpui::test]
fn a_setup_that_could_not_be_stored_says_why_until_one_is(cx: &mut gpui::TestAppContext) {
    let (_, cx) = open(cx);
    for (stored, shown) in [(Err("The disk is full.".to_owned()), true), (Ok(()), false)] {
        cx.update(|_, cx| {
            let setup = setup(&[(HarnessId::ClaudeCode, "sonnet")]);
            preference_writer::set_eval_setup_with(setup, cx, move |_| stored).detach();
        });
        cx.run_until_parked();
        assert_eq!(
            crate::test_harness::drawn("settings-evals-error-notice", cx),
            shown
        );
    }
}
