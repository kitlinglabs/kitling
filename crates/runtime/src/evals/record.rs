//! Records a run as it goes, in the Library or as a skill folder's result files.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use domain::eval_result::Arm;
use domain::eval_run::EvalRunId;
use domain::eval_suite::{DeliveredDigest, TrialKind};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_overview::RunTook;
use engine::eval_records::{
    EvalArmKey, EvalRunBegin, EvalRunEnd, EvalSpend, EvalTrialRecord, EvalTrialWrite, Transcript,
};
use engine::eval_run::{EvalRunReport, TrialRecord};

use super::plan::{EvalRunPlan, LibraryRun};
use super::run::{EvalRunFinished, EvalRunOutcome, FinishedTrial};
use super::{EvalError, execute, unexpected};
use crate::library::LibraryRuntime;

pub(super) struct RunRecorder<'a> {
    runtime: &'a LibraryRuntime,
    plan: &'a EvalRunPlan,
    target: &'a LibraryRun,
    run_id: EvalRunId,
    pub(super) started_at_ms: i64,
    delivered: Vec<(Arm, DeliveredDigest)>,
    pub(super) failed: Option<EvalError>,
    tokens: std::cell::Cell<u64>,
}

impl<'a> RunRecorder<'a> {
    pub(super) fn begin(
        runtime: &'a LibraryRuntime,
        plan: &'a EvalRunPlan,
        target: &'a LibraryRun,
        run_id: EvalRunId,
    ) -> Result<Self, EvalError> {
        let started_at_ms = crate::now_ms();
        let begin = EvalRunBegin {
            run_id: run_id.clone(),
            resource_id: target.resource_id.clone(),
            started_at_ms,
            trigger: target.trigger,
            started_by: target.started_by.clone(),
            planned: plan.planned_cells(),
            reused: plan.request.reused.iter().map(TrialRecord::cell).collect(),
        };
        match execute(runtime, |generation| LibraryCommand::BeginEvalRun {
            generation,
            begin: Box::new(begin),
        })? {
            CommandResult::EvalRunBegun { .. } => Ok(Self {
                runtime,
                plan,
                target,
                run_id,
                started_at_ms,
                delivered: plan
                    .request
                    .arms
                    .iter()
                    .map(|arm| (arm.arm(), arm.delivered_digest()))
                    .collect(),
                failed: None,
                tokens: std::cell::Cell::new(0),
            }),
            _ => Err(unexpected("an eval write")),
        }
    }

    pub(super) fn record(
        &self,
        trial: &TrialRecord,
        transcript: Vec<u8>,
        spent: EvalSpend,
    ) -> Result<FinishedTrial, EvalError> {
        let suite = &self.plan.request.suite;
        let kind = suite
            .case(&trial.case_id)
            .map_or(TrialKind::Task, TrialKind::of);
        let delivered_digest = self
            .delivered
            .iter()
            .find(|(arm, _)| *arm == trial.arm)
            .map_or_else(DeliveredDigest::nothing, |(_, digest)| digest.clone());
        let steps = engine::eval_trial::try_steps(&trial.events);
        let write = EvalTrialWrite {
            run_id: self.run_id.clone(),
            ended_at_ms: crate::now_ms().max(self.started_at_ms),
            arm: EvalArmKey {
                arm: trial.arm.clone(),
                harness: trial.harness,
                model: trial.keyed_model(),
                asked_model: trial.model.clone(),
                asked_effort: trial.effort.clone(),
                harness_version: trial.harness_version.clone(),
                suite_digest: suite.digest().clone(),
                delivered_digest,
            },
            trial: EvalTrialRecord {
                case_id: trial.case_id.clone(),
                kind,
                trial_no: trial.trial_no,
                outcome: trial.outcome.clone(),
                metrics: trial.metrics,
                transcript: Transcript::recorded(transcript),
                steps: steps.clone(),
                case_digest: trial.case_digest.clone(),
                model: trial.ran_on.clone(),
                effort: trial.effort.clone(),
                judge_model: trial.judge_model.clone(),
            },
        };
        match execute(self.runtime, |generation| LibraryCommand::RecordEvalTrial {
            generation,
            trial: Box::new(write),
        })? {
            CommandResult::EvalTrialRecorded {} => Ok(FinishedTrial {
                arm: trial.arm.clone(),
                harness: trial.harness,
                case_id: trial.case_id.clone(),
                trial_no: trial.trial_no,
                kind,
                outcome: trial.outcome.clone(),
                tokens: {
                    self.tokens.set(self.tokens.get() + spent.tokens);
                    (spent.tokens > 0).then_some(spent.tokens)
                },
                usd_micros: spent.usd_micros,
                duration_ms: trial.metrics.duration_ms,
                steps,
            }),
            _ => Err(unexpected("an eval write")),
        }
    }

    pub(super) fn finish(self, outcome: &EvalRunOutcome) -> Result<EvalRunFinished, EvalError> {
        let finished_at_ms = crate::now_ms().max(self.started_at_ms);
        let ran = outcome.report.ran();
        let finished = EvalRunFinished {
            status: outcome.status,
            trials: ran.len(),
            check: self.plan.check(&outcome.report),
            subject: self.target.subject,
            took: RunTook {
                duration_ms: u64::try_from(finished_at_ms - self.started_at_ms).unwrap_or(0),
                tokens: self.tokens.get(),
            },
        };
        let end = EvalRunEnd {
            run_id: self.run_id,
            finished_at_ms,
            status: outcome.status,
        };
        let ended = match execute(self.runtime, |generation| LibraryCommand::FinishEvalRun {
            generation,
            end,
        })? {
            CommandResult::EvalRunEnded {} => Ok(finished),
            _ => Err(unexpected("an eval write")),
        };
        let ended = match outcome.report.model_refusal() {
            Some(refusal) => ended.and(Err(EvalError::ModelRefused(refusal))),
            None => ended,
        };
        let ended = if outcome.report.out_of_dollars {
            ended.and(Err(EvalError::OutOfDollars))
        } else {
            ended
        };
        self.failed.map_or(ended, Err)
    }
}

pub fn write_results(
    folder: &Path,
    plan: &EvalRunPlan,
    report: &EvalRunReport,
) -> std::io::Result<Vec<PathBuf>> {
    let ran_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let results = folder.join("evals/results");
    std::fs::create_dir_all(&results)?;
    let mut by_revision: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in report.results(
        plan.request.suite.digest(),
        &ran_at,
        env!("CARGO_PKG_VERSION"),
    ) {
        by_revision
            .entry(record.revision_id.as_str().replace(':', "-"))
            .or_default()
            .push(record.canonical().encode());
    }
    let mut written = Vec::new();
    for (revision, records) in by_revision {
        let path = results.join(format!("{revision}.json"));
        let mut text = String::from("[\n");
        for (index, record) in records.iter().enumerate() {
            let separator = if index + 1 < records.len() { "," } else { "" };
            let _ = writeln!(text, "  {record}{separator}");
        }
        text.push_str("]\n");
        std::fs::write(&path, text)?;
        written.push(path);
    }
    Ok(written)
}
