//! Runs a suite: every selected case, in every arm, on every harness.
//!
//! Trials run one at a time (docs/evals-plan.md, Runtime). Every trial shares the user's one rate limit, so trials never
//! run in parallel by default.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use domain::eval_result::{Arm, TrialOutcome};
use domain::eval_suite::{CaseId, EvalCase, EvalSuite};
use domain::harness::HarnessId;
use engine::eval_run::{
    EvalCell, EvalRunReport, PlannedTrial, RunCells, RunDepth, TrialRecord, changed_cases, plan,
    tie_breaks,
};
use engine::eval_statistics::CONFIRM_TRIALS;
use harnesses::trial::Env;

use super::helper::ClaudeHelper;
use super::probe::HarnessSetup;
use super::trial::{ArmInput, TrialRequest, run_trial};

/// The trial timeout when a run doesn't set one: a task trial's.
pub const DEFAULT_TRIAL_TIMEOUT: Duration = Duration::from_secs(300);
/// A trigger trial's timeout (docs/evals-plan.md, Engine: time 1): the skill loads early or
/// not at all, and a trial that runs this long without it is graded "didn't load". It applies
/// to every harness, with or without a turn cap.
pub const TRIGGER_TRIAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether changed cases get confirm trials.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfirmChanged {
    /// After the first pass, a case whose count moved between two Revisions gets
    /// [`CONFIRM_TRIALS`] more trials in both arms.
    Yes,
    No,
}

/// One run.
pub struct EvalRunRequest {
    pub suite: EvalSuite,
    /// The arms, baseline first.
    pub arms: Vec<ArmInput>,
    pub harnesses: Vec<HarnessSetup>,
    /// The model each harness runs on: the eval's own model for it, else the one chosen in Set
    /// up evals. A harness with none runs on its own default.
    pub models: BTreeMap<HarnessId, String>,
    /// The cases to run; empty means all.
    pub cases: Vec<CaseId>,
    /// How many trials each case gets before confirm trials.
    pub depth: RunDepth,
    /// Which of the planned trials run: all, or only some (Finish run, or the cells nothing
    /// stored fills).
    pub cells: RunCells,
    /// Stored trials the run reuses instead of running (`engine::eval_reuse`): counted in its
    /// report as if they ran, never run or recorded again.
    pub reused: Vec<TrialRecord>,
    pub confirm: ConfirmChanged,
    pub timeout: Duration,
    pub budget_usd: Option<String>,
    /// Where trial folders are made; each is deleted after its trial.
    pub scratch: PathBuf,
    /// The model judge for `llm` graders.
    pub judge: Option<ClaudeHelper>,
}

/// Progress for the run strip: "Case 7 of 20 · Codex".
#[derive(Debug)]
pub enum EvalProgress<'a> {
    TrialStarted {
        /// 1-based.
        number: usize,
        total: usize,
        case_id: &'a CaseId,
        harness: HarnessId,
    },
    /// A trial finished: its record lent, and its bounded transcript (up to 1 MiB) handed over
    /// to whoever keeps it, never copied. The run's report holds no transcripts.
    TrialFinished {
        record: &'a TrialRecord,
        transcript: Vec<u8>,
    },
}

/// Runs `request`, reporting each trial to `progress`, until done or `cancel` is set.
pub fn run_eval(
    request: &EvalRunRequest,
    env: Env<'_>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(EvalProgress<'_>),
) -> EvalRunReport {
    let cases: Vec<&EvalCase> = request
        .suite
        .cases()
        .iter()
        .filter(|case| request.cases.is_empty() || request.cases.contains(&case.id))
        .collect();
    let arms: Vec<Arm> = request.arms.iter().map(ArmInput::arm).collect();
    let harness_ids: Vec<HarnessId> = request
        .harnesses
        .iter()
        .map(|setup| setup.harness)
        .collect();
    let mut report = EvalRunReport {
        trials: request.reused.clone(),
        reused: request.reused.len(),
        cancelled: false,
    };
    let first_pass = plan(
        &harness_ids,
        &arms,
        &cases,
        1,
        request.depth.first_pass(),
        &request.cells,
    );
    run_planned(request, &first_pass, env, cancel, progress, &mut report);
    if stops_here(&report) {
        return report;
    }
    if request.depth.breaks_ties() {
        let third = tie_breaks(&report);
        if !third.is_empty() {
            let third = plan(
                &harness_ids,
                &arms,
                &cases,
                engine::eval_run::TIE_BREAK_TRIAL,
                engine::eval_run::TIE_BREAK_TRIAL,
                &RunCells::Only(third),
            );
            run_planned(request, &third, env, cancel, progress, &mut report);
            if stops_here(&report) {
                return report;
            }
        }
    }
    if request.confirm == ConfirmChanged::No {
        return report;
    }
    let most = request.depth.most_per_case();
    let changed = changed_cases(&cases, &arms, &harness_ids, &report, most);
    if changed.is_empty() {
        return report;
    }
    // A confirm trial already stored (reused) isn't run again.
    let held: std::collections::BTreeSet<EvalCell> =
        report.trials.iter().map(TrialRecord::cell).collect();
    let confirm: Vec<PlannedTrial<'_>> = plan(
        &harness_ids,
        &arms,
        &changed,
        most + 1,
        most + CONFIRM_TRIALS,
        &RunCells::All,
    )
    .into_iter()
    .filter(|trial| !held.contains(&trial.cell(&arms, &harness_ids)))
    .collect();
    run_planned(request, &confirm, env, cancel, progress, &mut report);
    report
}

fn run_planned(
    request: &EvalRunRequest,
    planned: &[PlannedTrial<'_>],
    env: Env<'_>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(EvalProgress<'_>),
    report: &mut EvalRunReport,
) {
    let total = planned.len();
    for (index, planned) in planned.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            return;
        }
        let case = planned.case;
        let setup = &request.harnesses[planned.harness];
        let arm_input = &request.arms[planned.arm];
        progress(EvalProgress::TrialStarted {
            number: index + 1,
            total,
            case_id: &case.id,
            harness: setup.harness,
        });
        let model = request.models.get(&setup.harness).map(String::as_str);
        let run = run_trial(
            &TrialRequest {
                setup,
                case,
                arm: arm_input,
                model,
                timeout: if case.trigger().is_some() {
                    request.timeout.min(TRIGGER_TRIAL_TIMEOUT)
                } else {
                    request.timeout
                },
                budget_usd: request.budget_usd.as_deref(),
                scratch: &request.scratch,
                env,
                judge: request.judge.as_ref(),
                mcp: None,
            },
            cancel,
        );
        let ran_on = run
            .reported_model
            .clone()
            .or_else(|| model.map(str::to_owned));
        let record = TrialRecord {
            arm: arm_input.arm(),
            harness: setup.harness,
            case_id: case.id.clone(),
            trial_no: planned.trial_no,
            outcome: run.outcome,
            metrics: run.metrics,
            model: model.map(str::to_owned),
            ran_on,
            harness_version: setup.version.clone(),
            case_digest: case.digest(),
            judge_model: request
                .judge
                .as_ref()
                .filter(|_| case.is_model_judged())
                .map(|judge| judge.model.clone()),
            events: run.events,
        };
        let refused = matches!(
            record.outcome,
            TrialOutcome::Infrastructure {
                reason: domain::eval_result::InfrastructureReason::UnknownModel { .. }
            }
        );
        if matches!(
            record.outcome,
            TrialOutcome::Infrastructure {
                reason: domain::eval_result::InfrastructureReason::Cancelled
            }
        ) {
            report.cancelled = true;
        }
        progress(EvalProgress::TrialFinished {
            record: &record,
            transcript: run.transcript,
        });
        report.trials.push(record);
        // A model the harness doesn't know fails every trial alike: the run stops at the first.
        if report.cancelled || refused {
            return;
        }
    }
}

/// Whether the run ends after a pass: it was cancelled, or a harness refused its model.
fn stops_here(report: &EvalRunReport) -> bool {
    report.cancelled || report.model_refusal().is_some()
}
