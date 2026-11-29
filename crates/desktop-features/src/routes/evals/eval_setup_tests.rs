use std::collections::BTreeMap;

use domain::harness::HarnessId::{self, ClaudeCode, Codex};
use runtime::evals::EvalHarness;
use runtime::preferences::eval_setup::{EvalModel, EvalModelError};

use super::*;

fn model(name: &str) -> EvalModel {
    EvalModel::new(name).unwrap_or_else(|error| panic!("model {name}: {error}"))
}

/// Every harness evals run in, `harnesses` installed, each listing the sandbox's models.
fn installed(harnesses: &[(HarnessId, &'static str)]) -> Vec<EvalHarness> {
    desktop_app::eval_harnesses::fixed_harnesses(harnesses)
}

fn form(page: SetupPage) -> SetupForm {
    match page {
        SetupPage::Form(form) => form,
        other => panic!("expected the form, got {other:?}"),
    }
}

fn both() -> Vec<EvalHarness> {
    installed(&[(ClaudeCode, "2.1.330"), (Codex, "0.98")])
}

fn nothing_typed(_: ModelSlot) -> String {
    String::new()
}

/// `pick` at the harness's own effort.
fn just(pick: ModelPick) -> ModelValue {
    ModelValue { pick, effort: None }
}

/// The ids `catalog` lists, in order.
fn ids(catalog: &ModelCatalog) -> Vec<&str> {
    catalog
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect()
}

#[test]
fn the_most_used_harness_is_ticked_when_it_can_run_evals() {
    assert_eq!(
        ticked_by_default(&[ClaudeCode, Codex], Some(Codex)),
        Some(Codex)
    );
    // Usage's favourite isn't installed here: several installed, so none.
    assert_eq!(
        ticked_by_default(&[ClaudeCode, Codex], Some(HarnessId::Cursor)),
        None
    );
}

#[test]
fn with_no_usage_the_only_harness_is_ticked_and_several_tick_none() {
    assert_eq!(ticked_by_default(&[Codex], None), Some(Codex));
    assert_eq!(ticked_by_default(&[ClaudeCode, Codex], None), None);
    assert_eq!(ticked_by_default(&[], None), None);
}

#[test]
fn the_form_lists_installed_harnesses_with_versions_and_no_model() {
    let form = form(SetupPage::of(&both(), Some(ClaudeCode)));
    let rows: Vec<_> = form
        .rows
        .iter()
        .map(|row| (row.harness, row.name, row.version.as_str(), row.ticked))
        .collect();
    assert_eq!(
        rows,
        [
            (ClaudeCode, "Claude Code", "2.1.330", true),
            (Codex, "Codex", "0.98", false),
        ]
    );
    assert!(form.rows.iter().all(|row| row.model == ModelPick::Unchosen));
    // Each harness's own models, in its order.
    assert_eq!(ids(&form.rows[0].catalog), ["opus", "sonnet", "haiku"]);
    assert_eq!(
        ids(&form.rows[1].catalog),
        ["gpt-5.6-terra", "gpt-5.6-luna"]
    );
    assert_eq!(form.drafting, ModelPick::Chosen("haiku".into()));
    assert_eq!(form.drafting_menu.as_ref(), Some(&form.rows[0].catalog));
    assert_eq!(form.drafting_line(&nothing_typed), "Claude Code · haiku");
}

#[test]
fn a_saved_model_the_catalog_does_not_list_joins_its_picker() {
    let mut form = form(SetupPage::of(&both(), None));
    let setup = runtime::preferences::eval_setup::EvalSetup::new(
        BTreeMap::from([(Codex, model("gpt-5-codex")), (ClaudeCode, model("opus"))]),
        model("haiku"),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    form.seed(&setup);
    assert_eq!(
        ids(&form.rows[1].catalog),
        ["gpt-5.6-terra", "gpt-5.6-luna", "gpt-5-codex"]
    );
    assert_eq!(ids(&form.rows[0].catalog), ["opus", "sonnet", "haiku"]);
    assert_eq!(form.rows[1].model, ModelPick::Chosen("gpt-5-codex".into()));
}

#[test]
fn nothing_installed_is_the_no_harness_page() {
    assert_eq!(
        SetupPage::of(&installed(&[]), Some(ClaudeCode)),
        SetupPage::NoHarness
    );
}

#[test]
fn without_claude_code_nothing_drafts_or_judges() {
    let form = form(SetupPage::of(&installed(&[(Codex, "0.98")]), None));
    assert_eq!(form.drafting_menu, None);
    assert!(form.rows[0].ticked, "the only harness is ticked");
}

#[test]
fn problems_show_only_after_save_was_pressed() {
    let mut form = form(SetupPage::of(&both(), None));
    assert_eq!(form.shown_problems(&nothing_typed), []);
    form.attempted = true;
    assert_eq!(
        form.shown_problems(&nothing_typed),
        [SetupProblem::NoHarness]
    );
}

#[test]
fn a_ticked_harness_without_a_model_is_shown_under_its_menu() {
    let mut form = form(SetupPage::of(&both(), Some(ClaudeCode)));
    let problems = form.setup(&nothing_typed).err().unwrap_or_default();
    assert_eq!(
        problems,
        [SetupProblem::NoModel(ModelSlot::Harness(ClaudeCode))]
    );
    assert_eq!(problems[0].slot(), Some(ModelSlot::Harness(ClaudeCode)));
    let high =
        domain::eval_suite::EvalEffort::new("high").unwrap_or_else(|error| panic!("{error}"));
    form.pick(
        ModelSlot::Harness(ClaudeCode),
        ModelValue {
            pick: ModelPick::Chosen("sonnet".into()),
            effort: Some(high.clone()),
        },
    );
    let setup = form
        .setup(&nothing_typed)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert_eq!(
        setup.models(),
        &BTreeMap::from([(ClaudeCode, model("sonnet"))])
    );
    assert_eq!(
        setup.effort_for(ClaudeCode),
        Some(&high),
        "saved with its model"
    );
    assert_eq!(setup.drafting_model(), &model("haiku"));
}

#[test]
fn an_unticked_harness_needs_no_model() {
    let mut form = form(SetupPage::of(&both(), None));
    form.toggle(Codex, true);
    form.pick(
        ModelSlot::Harness(Codex),
        just(ModelPick::Chosen("gpt-5-codex".into())),
    );
    let setup = form
        .setup(&nothing_typed)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert_eq!(setup.harnesses().collect::<Vec<_>>(), [Codex]);
}

#[test]
fn other_model_id_takes_what_was_typed() {
    let mut form = form(SetupPage::of(&both(), Some(ClaudeCode)));
    form.pick(ModelSlot::Harness(ClaudeCode), just(ModelPick::Other));
    form.pick(ModelSlot::Drafting, just(ModelPick::Other));
    let typed = |slot: ModelSlot| match slot {
        ModelSlot::Harness(_) => "claude-opus-4-1".to_owned(),
        ModelSlot::Drafting => "has space".to_owned(),
    };
    assert_eq!(
        form.setup(&typed).err().unwrap_or_default(),
        [SetupProblem::BadModel(
            ModelSlot::Drafting,
            EvalModelError::Spaces
        )]
    );
    let typed = |_: ModelSlot| "claude-opus-4-1".to_owned();
    let setup = form
        .setup(&typed)
        .unwrap_or_else(|problems| panic!("{problems:?}"));
    assert_eq!(setup.model_for(ClaudeCode), Some(&model("claude-opus-4-1")));
    assert_eq!(
        form.rows[0].catalog.label(&form.rows[0].value()),
        OTHER_MODEL
    );
    assert_eq!(form.drafting_line(&typed), "Claude Code · claude-opus-4-1");
}

#[test]
fn copy_is_pinned() {
    assert_eq!(TITLE, "Set up evals");
    assert_eq!(
        DESCRIPTION,
        "Evals run your skills in an AI harness, on your own login and plan. Choose what they run on."
    );
    assert_eq!(HARNESSES, "AI harnesses");
    assert_eq!(DRAFTING, "Drafting and judging");
    assert_eq!(
        DRAFTING_DETAIL,
        "Writes draft cases and checks task results."
    );
    assert_eq!(SAVE, "Save and continue");
    assert_eq!(CHOOSE_MODEL, "Choose a model");
    assert_eq!(OTHER_MODEL, "Other model ID…");
    assert_eq!(
        NO_HARNESS,
        "No AI harness that can run evals is installed. Evals run in Claude Code or Codex."
    );
    assert_eq!(CHECK_AGAIN, "Check again");
    assert_eq!(
        NO_CLAUDE_CODE,
        "Drafting and judging need Claude Code. You can still write cases yourself."
    );
    assert_eq!(
        SetupProblem::NoModel(ModelSlot::Harness(ClaudeCode)).message(),
        "Choose a model for Claude Code."
    );
    assert_eq!(SetupProblem::NoHarness.message(), CHOOSE_HARNESS);
    assert_eq!(
        model_menu_label(ModelSlot::Harness(Codex)),
        "Model for Codex"
    );
    assert_eq!(
        other_model_label(ModelSlot::Drafting),
        "Model ID for drafting and judging"
    );
}
