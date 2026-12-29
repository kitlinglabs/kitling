//! Asks a harness to draft a skill's cases.

use std::sync::atomic::AtomicBool;

use domain::eval_drafting::DraftSource;
use domain::eval_suite::EvalEffort;
use domain::eval_suite_reader::DraftCase;
use domain::harness::HarnessId;
use engine::eval_records::EvalSpend;
use eval_runner::probe::ProbeError;
use harnesses::trial::Env;

use super::EvalError;
use super::environment::EvalEnvironment;
use crate::preferences::eval_setup::EvalModel;

/// Drafts cases for the skill `source` describes, for the Add eval sheet, on `model` (Set up
/// evals' drafting and judging model).
///
/// A read-only Claude Code run with no tools (`eval_runner::draft`) reads the skill's
/// description, `SKILL.md` body and invocation policy, and writes prompts that should and
/// shouldn't load it, and tasks with the files they start from, one judged sentence and file
/// checks, tidied for review (`domain::eval_drafting::tidy_drafts`). Every case is new
/// (`id: None`), for the person to edit before anything is saved. It blocks for up to a few
/// minutes: call it on a thread of its own; `cancel` stops it. The cases come with what the
/// harness said they cost.
pub fn draft_cases(
    environment: &EvalEnvironment,
    harness: HarnessId,
    model: &EvalModel,
    effort: Option<&EvalEffort>,
    source: &DraftSource,
    cancel: &AtomicBool,
) -> Result<(Vec<DraftCase>, EvalSpend), EvalError> {
    let lookup = environment.lookup();
    let helper = eval_helper(environment, harness, model.as_str(), effort, &lookup)?;
    Ok(eval_runner::draft::draft_tests(
        &helper, source, &lookup, cancel,
    )?)
}

/// One enabled harness on `model` for a question (a model judge, drafted cases), found the way
/// the environment finds harnesses, so a stand-in environment never reaches the real one.
pub(super) fn eval_helper(
    environment: &EvalEnvironment,
    harness: HarnessId,
    model: &str,
    effort: Option<&EvalEffort>,
    lookup: Env<'_>,
) -> Result<eval_runner::helper::EvalHelper, ProbeError> {
    let setup = (environment.probe)(harness, lookup)?;
    Ok(eval_runner::helper::EvalHelper {
        harness,
        command: setup.command,
        model: model.to_owned(),
        effort: effort.map(|effort| effort.as_str().to_owned()),
    })
}
