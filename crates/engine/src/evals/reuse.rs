//! Reusing stored results by content.
//!
//! A trial's result depends only on what its arm delivered, the case, the harness and its
//! version, and the model ([`crate::eval_records`], Reuse key). Before a run, each planned cell
//! (arm, harness, case, trial number) whose result is stored under that key is reused instead
//! of run, so only the missing cells run: a cell with 2 stored trials and a request for 3 runs
//! only trial 3, the arm without the skill is reused across Revisions (it always delivers the
//! same nothing), and a version that delivers what an earlier one did reuses its trials.
//!
//! The model and effort asked for are part of the key, and so is the model it ran on: when an alias such as
//! `sonnet` moves to a newer model, the trials that ran on the older one are no longer reused.
//! The planner and the Evals page decide reuse here alike, so the page's "Up to date" and
//! counts are what a run plans.

use std::collections::{BTreeMap, BTreeSet};

use domain::eval_result::{Arm, TrialOutcome};
use domain::eval_suite::{
    CaseDigest, CaseId, DeliveredDigest, EvalCase, EvalEffort, ModelChoice, ModelPins,
};
use domain::harness::HarnessId;

use crate::eval_checks::{EvalRunStart, RunSubject, StoredResults};
use crate::eval_estimate::CaseShape;
use crate::eval_overview::EvalSkillCard;
use crate::eval_records::{
    EvalArmRecord, EvalRunRecord, EvalTrialRecord, LatestEvalArm, TrialAddress,
};
use crate::eval_run::{EvalCell, RunCells, TrialRecord};
use crate::eval_statistics::RunOn;
use domain::eval_run::EvalRunId;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RunContext {
    /// Each harness a run offers, in order, with its installed version; `None` when it can't
    /// run here.
    pub harnesses: Vec<(HarnessId, Option<String>)>,
    pub models: BTreeMap<HarnessId, String>,
    pub efforts: BTreeMap<HarnessId, EvalEffort>,
    pub judge_model: Option<String>,
}

impl RunContext {
    /// What each installed harness runs on for an eval whose own models are `pins`: the
    /// eval's model and effort for it, else this context's, else the harness's own default.
    /// Model and effort come from the same layer.
    #[must_use]
    pub fn run_on(&self, pins: &ModelPins) -> BTreeMap<HarnessId, RunOn> {
        self.harnesses
            .iter()
            .filter_map(|(harness, version)| {
                let ModelChoice { model, effort } =
                    pins.choice_for(*harness).unwrap_or_else(|| ModelChoice {
                        model: self.models.get(harness).cloned(),
                        effort: self.efforts.get(harness).cloned(),
                    });
                Some((
                    *harness,
                    RunOn {
                        harness_version: version.clone()?,
                        model,
                        effort,
                    },
                ))
            })
            .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReusableTrial {
    pub from: TrialAddress,
    pub harness_version: String,
    pub ran_on: String,
    pub asked_model: Option<String>,
    pub asked_effort: Option<EvalEffort>,
    pub trial: EvalTrialRecord,
}

impl ReusableTrial {
    #[must_use]
    pub fn record(&self, arm: &Arm) -> TrialRecord {
        TrialRecord {
            arm: arm.clone(),
            harness: self.from.harness,
            case_id: self.from.case_id.clone(),
            trial_no: self.from.trial_no,
            outcome: self.trial.outcome.clone(),
            metrics: self.trial.metrics,
            model: self.asked_model.clone(),
            effort: self.asked_effort.clone(),
            ran_on: self.trial.model.clone(),
            harness_version: self.harness_version.clone(),
            case_digest: self.trial.case_digest.clone(),
            judge_model: self.trial.judge_model.clone(),
            events: Vec::new(),
        }
    }
}

type ContentCell = (DeliveredDigest, HarnessId, CaseId);

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reusable {
    trials: BTreeMap<ContentCell, BTreeMap<u32, ReusableTrial>>,
    rejudged: BTreeSet<ContentCell>,
}

impl Reusable {
    /// The trials of `stored` (a skill's newest per cell and trial number) that a run on `on`
    /// (per harness), judging on `judge_model`, would run alike for `cases`.
    ///
    /// A trial is reused when its harness version and the model and effort asked for are `on`'s,
    /// its case is one of `cases` with the same digest, a model-judged case was judged on
    /// `judge_model`, and it isn't an infrastructure failure (those never measured anything).
    /// Of the trials on the same version and asked model, only those that ran on the model the
    /// newest of them ran on count: an alias that moved leaves the older ones behind.
    #[must_use]
    pub fn index(
        stored: &[&LatestEvalArm],
        on: &BTreeMap<HarnessId, RunOn>,
        judge_model: Option<&str>,
        cases: &[&EvalCase],
    ) -> Self {
        let digests: BTreeMap<&CaseId, (CaseDigest, bool)> = cases
            .iter()
            .map(|case| (&case.id, (case.digest(), case.is_model_judged())))
            .collect();
        let runs_on = |latest: &LatestEvalArm| {
            on.get(&latest.arm.harness).is_some_and(|now| {
                latest.arm.harness_version == now.harness_version
                    && latest.arm.asked_model == now.model
                    && latest.arm.asked_effort == now.effort
            })
        };
        let newest = newest_models(stored, runs_on);
        let mut reusable: BTreeMap<ContentCell, BTreeMap<u32, (i64, ReusableTrial)>> =
            BTreeMap::new();
        let mut rejudged = BTreeSet::new();
        for latest in stored.iter().copied().filter(|latest| {
            runs_on(latest)
                && newest
                    .get(&latest.arm.harness)
                    .is_some_and(|(_, model)| *model == latest.arm.model)
        }) {
            let arm = &latest.arm;
            for trial in &arm.trials {
                let Some((digest, judged)) = digests.get(&trial.case_id) else {
                    continue;
                };
                if *judged
                    && trial.case_digest == *digest
                    && !matches!(trial.outcome, TrialOutcome::Infrastructure { .. })
                    && trial.judge_model.as_deref() != judge_model
                {
                    rejudged.insert((
                        arm.delivered_digest.clone(),
                        arm.harness,
                        trial.case_id.clone(),
                    ));
                }
                if trial.case_digest != *digest
                    || matches!(trial.outcome, TrialOutcome::Infrastructure { .. })
                    || (*judged && trial.judge_model.as_deref() != judge_model)
                {
                    continue;
                }
                let slots = reusable
                    .entry((
                        arm.delivered_digest.clone(),
                        arm.harness,
                        trial.case_id.clone(),
                    ))
                    .or_default();
                if slots
                    .get(&trial.trial_no)
                    .is_some_and(|(held, _)| *held >= latest.finished_at_ms)
                {
                    continue;
                }
                slots.insert(
                    trial.trial_no,
                    (
                        latest.finished_at_ms,
                        ReusableTrial {
                            from: TrialAddress {
                                run_id: latest.run_id.clone(),
                                arm: arm.arm.clone(),
                                harness: arm.harness,
                                case_id: trial.case_id.clone(),
                                trial_no: trial.trial_no,
                            },
                            harness_version: arm.harness_version.clone(),
                            ran_on: arm.model.clone(),
                            asked_model: arm.asked_model.clone(),
                            asked_effort: arm.asked_effort.clone(),
                            trial: trial.clone(),
                        },
                    ),
                );
            }
        }
        Self {
            trials: reusable
                .into_iter()
                .map(|(cell, slots)| {
                    (
                        cell,
                        slots
                            .into_iter()
                            .map(|(trial_no, (_, trial))| (trial_no, trial))
                            .collect(),
                    )
                })
                .collect(),
            rejudged,
        }
    }

    /// The cases whose trials on `harnesses` of what `delivered` delivers were judged on
    /// another model than a run's now: a run judges them again ("The 3 tasks run again: the
    /// judging model changed since the last run").
    #[must_use]
    pub fn rejudged<'a>(
        &'a self,
        delivered: &DeliveredDigest,
        harnesses: &[HarnessId],
    ) -> BTreeSet<&'a CaseId> {
        self.rejudged
            .iter()
            .filter(|(digest, harness, _)| digest == delivered && harnesses.contains(harness))
            .map(|(_, _, case_id)| case_id)
            .collect()
    }

    fn cell(
        &self,
        delivered: &DeliveredDigest,
        harness: HarnessId,
        case_id: &CaseId,
    ) -> Option<&BTreeMap<u32, ReusableTrial>> {
        self.trials
            .get(&(delivered.clone(), harness, case_id.clone()))
    }
}

fn newest_models<'a>(
    stored: &[&'a LatestEvalArm],
    runs_on: impl Fn(&LatestEvalArm) -> bool,
) -> BTreeMap<HarnessId, (i64, &'a str)> {
    let mut newest: BTreeMap<HarnessId, (i64, &str)> = BTreeMap::new();
    for latest in stored.iter().copied().filter(|latest| runs_on(latest)) {
        let held = newest
            .entry(latest.arm.harness)
            .or_insert((latest.finished_at_ms, &latest.arm.model));
        if latest.finished_at_ms > held.0 {
            *held = (latest.finished_at_ms, &latest.arm.model);
        }
    }
    newest
}

#[derive(Debug, Default)]
pub struct SplitCells<'a> {
    pub to_run: BTreeSet<EvalCell>,
    /// Every stored trial of the planned (arm, harness, case) cells, each as a cell of the
    /// run's arm: those the plan asked for and any further ones (confirm trials) under the same
    /// key, so the run's summary counts what the Evals page shows.
    pub reused: Vec<(EvalCell, &'a ReusableTrial)>,
}

/// Splits `planned` (a run's first-pass cells) into those to run and the stored trials
/// reused for them, each arm delivering what `delivered` says. An arm `delivered` doesn't name
/// reuses nothing.
#[must_use]
pub fn split<'a>(
    planned: impl IntoIterator<Item = EvalCell>,
    delivered: &[(Arm, DeliveredDigest)],
    reusable: &'a Reusable,
) -> SplitCells<'a> {
    let mut split = SplitCells::default();
    let mut seen: BTreeSet<(Arm, HarnessId, CaseId)> = BTreeSet::new();
    for cell in planned {
        let slots = delivered
            .iter()
            .find(|(arm, _)| *arm == cell.arm)
            .and_then(|(_, digest)| reusable.cell(digest, cell.harness, &cell.case_id));
        let Some(slots) = slots else {
            split.to_run.insert(cell);
            continue;
        };
        if seen.insert((cell.arm.clone(), cell.harness, cell.case_id.clone())) {
            split.reused.extend(slots.iter().map(|(&trial_no, trial)| {
                (
                    EvalCell {
                        trial_no,
                        ..cell.clone()
                    },
                    trial,
                )
            }));
        }
        if !slots.contains_key(&cell.trial_no) {
            split.to_run.insert(cell);
        }
    }
    split
}

/// The cells `start` would run on `card` now.
///
/// Its first pass (as [`crate::eval_run::plan`] plans it on the head's cases) less what the
/// card's stored results fill. A waiting update's files aren't on the card, so a run of one
/// reuses nothing here; nor does Run again ([`StoredResults::RunAgain`]), nor a harness the run
/// moves to another model than the card's (the card holds no results on that model; the run's
/// own plan still reuses any it finds).
#[must_use]
pub fn cells_to_run(card: &EvalSkillCard, start: &EvalRunStart) -> BTreeSet<EvalCell> {
    let mut arms: Vec<(Arm, Option<DeliveredDigest>)> = Vec::new();
    match start.subject {
        RunSubject::Head => {
            if let Some(baseline) = &start.baseline {
                let digest = card
                    .previous
                    .as_ref()
                    .filter(|(previous, _)| previous == baseline)
                    .and_then(|_| card.previous_delivered.clone());
                arms.push((Arm::Revision(baseline.clone()), digest));
            }
            arms.push((Arm::Revision(start.head.clone()), card.delivered.clone()));
        }
        RunSubject::IncomingUpdate => {
            arms.push((Arm::Revision(start.head.clone()), None));
        }
    }
    if start.uplift {
        arms.push((Arm::NoSkill, Some(DeliveredDigest::nothing())));
    }
    let planned = planned_cells(start, &arms, &card.cases);
    if start.stored == StoredResults::RunAgain {
        return planned.into_iter().collect();
    }
    let moved = |harness: HarnessId| {
        start.models.model_for(harness).is_some_and(|model| {
            card.run_on.get(&harness).and_then(|on| on.model.as_deref()) != Some(model)
        })
    };
    let (elsewhere, here): (Vec<EvalCell>, Vec<EvalCell>) =
        planned.into_iter().partition(|cell| moved(cell.harness));
    let delivered: Vec<(Arm, DeliveredDigest)> = arms
        .into_iter()
        .filter_map(|(arm, digest)| Some((arm, digest?)))
        .collect();
    let mut to_run = split(here, &delivered, &card.reusable).to_run;
    to_run.extend(elsewhere);
    to_run
}

/// The first-pass cells of `start` in `arms` on `cases`: a trigger case never runs without the
/// skill, and a run of only some cells plans only those.
fn planned_cells(
    start: &EvalRunStart,
    arms: &[(Arm, Option<DeliveredDigest>)],
    cases: &[CaseShape],
) -> Vec<EvalCell> {
    let mut planned = Vec::new();
    for &harness in &start.harnesses {
        for case in cases
            .iter()
            .filter(|case| start.cases.is_empty() || start.cases.contains(&case.id))
        {
            for trial_no in 1..=start.depth.first_pass() {
                for (arm, _) in arms {
                    if arm.is_no_skill() && case.kind != domain::eval_suite::TrialKind::Task {
                        continue;
                    }
                    let cell = EvalCell {
                        arm: arm.clone(),
                        harness,
                        case_id: case.id.clone(),
                        trial_no,
                    };
                    if let RunCells::Only(only) = &start.cells
                        && !only.contains(&cell)
                    {
                        continue;
                    }
                    planned.push(cell);
                }
            }
        }
    }
    planned
}

/// What a run ran on for one harness: its version, and the model and effort asked for.
type RanOn<'run> = (&'run str, Option<&'run str>, Option<&'run EvalEffort>);

/// Puts the trials a run reused back into its record, from the stored results they came from.
///
/// A run keeps only the trials it ran; each cell it reused (`record.reused`) is looked up in
/// `stored`: the trial a run of the same harness, harness version, asked model and effort stored
/// for that cell under the digest `delivered` names for the cell's arm, started no later than
/// this run. A cell whose arm delivered nothing known, or whose trial is no longer stored, is
/// left out. Returns the record with those trials, sorted by case and trial, and for each cell
/// put back the run it came from.
#[must_use]
pub fn with_reused_trials(
    mut record: EvalRunRecord,
    stored: &[LatestEvalArm],
    delivered: &BTreeMap<Arm, Option<DeliveredDigest>>,
) -> (EvalRunRecord, BTreeMap<EvalCell, EvalRunId>) {
    let mut reused_from = BTreeMap::new();
    // A reused trial was stored under what the run ran on, per harness.
    let ran_on: BTreeMap<HarnessId, RanOn<'_>> = record
        .arms
        .iter()
        .map(|arm| {
            (
                arm.harness,
                (
                    arm.harness_version.as_str(),
                    arm.asked_model.as_deref(),
                    arm.asked_effort.as_ref(),
                ),
            )
        })
        .collect();
    let mut found = Vec::new();
    for cell in &record.reused {
        let Some(Some(digest)) = delivered.get(&cell.arm) else {
            continue;
        };
        let Some((stored_arm, trial)) = stored
            .iter()
            .filter(|stored| {
                stored.started_at_ms <= record.started_at_ms
                    && stored.arm.harness == cell.harness
                    && &stored.arm.delivered_digest == digest
                    && ran_on
                        .get(&cell.harness)
                        .is_none_or(|(version, asked, effort)| {
                            stored.arm.harness_version == *version
                                && stored.arm.asked_model.as_deref() == *asked
                                && stored.arm.asked_effort.as_ref() == *effort
                        })
            })
            .find_map(|stored| {
                stored
                    .arm
                    .trials
                    .iter()
                    .find(|trial| trial.case_id == cell.case_id && trial.trial_no == cell.trial_no)
                    .map(|trial| (stored, trial))
            })
        else {
            continue;
        };
        found.push((cell.clone(), digest.clone(), stored_arm, trial.clone()));
    }
    let suite_digest = record.arms.first().map(|arm| arm.suite_digest.clone());
    record.reused.clear();
    for (cell, digest, stored_arm, trial) in found {
        reused_from.insert(cell.clone(), stored_arm.run_id.clone());
        if let Some(arm) = record
            .arms
            .iter_mut()
            .find(|arm| arm.arm == cell.arm && arm.harness == cell.harness)
        {
            arm.trials.push(trial);
        } else {
            record.arms.push(EvalArmRecord {
                arm: cell.arm.clone(),
                harness: cell.harness,
                model: stored_arm.arm.model.clone(),
                asked_model: stored_arm.arm.asked_model.clone(),
                asked_effort: stored_arm.arm.asked_effort.clone(),
                harness_version: stored_arm.arm.harness_version.clone(),
                suite_digest: suite_digest
                    .clone()
                    .unwrap_or_else(|| stored_arm.arm.suite_digest.clone()),
                delivered_digest: digest,
                trials: vec![trial],
            });
        }
        record.reused.push(cell);
    }
    for arm in &mut record.arms {
        arm.trials.sort_by(|left, right| {
            (&left.case_id, left.trial_no).cmp(&(&right.case_id, right.trial_no))
        });
    }
    (record, reused_from)
}

#[cfg(test)]
#[path = "reuse_tests.rs"]
mod tests;
