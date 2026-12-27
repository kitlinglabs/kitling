//! Turns a skill's counts into the one answer the Evals page shows: its score, the change from
//! the version before, and the cases behind it.
//!
//! Storage supplies counts; this module classifies; the desktop and the CLI word it. The score
//! summarises, and each measure's test decides ([`crate::eval_statistics::decide_measure`]):
//! [`SummaryStatus::Down`] is said only when Triggers or Task really got worse, otherwise a
//! moved score is [`SummaryStatus::TooClose`] or [`SummaryStatus::Same`].

use std::collections::BTreeMap;

use domain::eval_result::{CaseCounts, TrialMetrics, TrialOutcome};
use domain::eval_suite::{CaseId, EvalCase, TrialKind};
use domain::harness::HarnessId;

use crate::eval_checks::{HowUnfinished, UnfinishedTrials, never_finished};
use crate::eval_scoring::{
    PassRate, QualityResult, ScoreBand, ScoreFrom, SecurityLevel, Uplift, quality_pct, score,
};
use crate::eval_statistics::{
    BandDrop, CaseChange, ChangeVerdict, ComparisonKey, CostChange, Measure, MeasureChange,
    NotComparable, PairedCase, classify_case, comparable, decide_measure, verdict,
};
use crate::eval_trial::judge_undecided;

/// The measure each case counts toward, by id. A case it doesn't name counts as a task, as a
/// stored trial of no recorded kind does.
pub type CaseMeasures = BTreeMap<CaseId, Measure>;

#[must_use]
pub fn case_measures<'a>(cases: impl IntoIterator<Item = &'a EvalCase>) -> CaseMeasures {
    cases
        .into_iter()
        .map(|case| (case.id.clone(), Measure::of(TrialKind::of(case))))
        .collect()
}

#[must_use]
pub fn measure_of(measures: &CaseMeasures, case_id: &CaseId) -> Measure {
    measures.get(case_id).copied().unwrap_or(Measure::Task)
}

#[must_use]
pub fn score_of<'a>(
    cases: impl IntoIterator<Item = (&'a CaseId, CaseCounts)>,
    measures: &CaseMeasures,
) -> Option<u32> {
    let (triggers, task) = pooled_by_measure(cases, measures);
    score(triggers, task).map(|(score, _)| score)
}

fn pooled_by_measure<'a>(
    cases: impl IntoIterator<Item = (&'a CaseId, CaseCounts)>,
    measures: &CaseMeasures,
) -> (Option<PassRate>, Option<PassRate>) {
    let (mut triggers, mut task) = (Vec::new(), Vec::new());
    for (case_id, counts) in cases {
        match measure_of(measures, case_id) {
            Measure::Triggers => triggers.push(counts),
            Measure::Task => task.push(counts),
        }
    }
    (PassRate::pooled(triggers), PassRate::pooled(task))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArmCounts {
    pub cases: BTreeMap<CaseId, CaseCounts>,
    pub indicators: BTreeMap<CaseId, CaseIndicators>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

/// Whether the skill loaded in a trial: an indicator beside a task, never deciding it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkillLoad {
    Loaded,
    NotLoaded,
}

/// What a case's graded trials showed besides passing: shown beside the case, never deciding
/// it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CaseIndicators {
    pub loaded: u32,
    pub graded: u32,
    /// Graded trials that failed because a model judge couldn't decide.
    pub judge_undecided: u32,
    /// Graded trials that started and never finished, which count as failed.
    pub unfinished: u32,
    /// Of `unfinished`, those that stopped (exited or were killed) rather than timed out.
    pub stopped: u32,
}

impl ArmCounts {
    pub fn record(
        &mut self,
        case_id: &CaseId,
        outcome: &TrialOutcome,
        metrics: &TrialMetrics,
        load: SkillLoad,
    ) {
        self.cases
            .entry(case_id.clone())
            .or_default()
            .record(outcome);
        if !matches!(outcome, TrialOutcome::Infrastructure { .. }) {
            let indicators = self.indicators.entry(case_id.clone()).or_default();
            indicators.graded += 1;
            if load == SkillLoad::Loaded {
                indicators.loaded += 1;
            }
            if judge_undecided(outcome) {
                indicators.judge_undecided += 1;
            }
            match never_finished(outcome) {
                Some(HowUnfinished::TimedOut) => indicators.unfinished += 1,
                Some(HowUnfinished::Stopped) => {
                    indicators.unfinished += 1;
                    indicators.stopped += 1;
                }
                None => {}
            }
        }
        self.input_tokens += metrics.input_tokens.unwrap_or(0);
        self.output_tokens += metrics.output_tokens.unwrap_or(0);
    }

    #[must_use]
    pub fn tokens_per_task(&self) -> Option<u64> {
        let trials: u64 = self
            .cases
            .values()
            .map(|counts| u64::from(counts.tries() + counts.infrastructure()))
            .sum();
        (trials > 0).then(|| (self.input_tokens + self.output_tokens) / trials)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessRun {
    pub key: ComparisonKey,
    pub current: ArmCounts,
    pub baseline: Option<(ComparisonKey, ArmCounts)>,
    pub without_skill: Option<ArmCounts>,
}

#[derive(Clone, Debug)]
pub struct SummaryInput {
    pub quality: Vec<QualityResult>,
    pub security: SecurityLevel,
    pub idle_tokens: Option<u64>,
    pub baseline_idle_tokens: Option<u64>,
    pub runs: Vec<HarnessRun>,
    pub measures: CaseMeasures,
    pub initial_trials: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseSummary {
    pub case_id: CaseId,
    pub harness: HarnessId,
    pub counts: CaseCounts,
    pub baseline: Option<CaseCounts>,
    pub change: CaseChange,
    pub indicators: CaseIndicators,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scored {
    pub score: u32,
    pub from: ScoreFrom,
}

impl Scored {
    #[must_use]
    pub const fn band(self) -> ScoreBand {
        ScoreBand::of(self.score)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasureSummary {
    pub measure: Measure,
    pub head: PassRate,
    pub baseline: Option<PassRate>,
    pub change: Option<MeasureChange>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    NoBaseline,
    NotComparable(NotComparable),
    /// The versions compare, but no case was graded in both: one side's trials all failed to
    /// run.
    NothingGraded,
    Compared(ChangeVerdict),
}

impl Comparison {
    #[must_use]
    pub const fn verdict(self) -> Option<ChangeVerdict> {
        match self {
            Self::Compared(verdict) => Some(verdict),
            Self::NoBaseline | Self::NotComparable(_) | Self::NothingGraded => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rating {
    MakesResultsWorse,
    Band(ScoreBand),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryStatus {
    CouldNotFinish,
    NotRunYet,
    OlderTests,
    FirstRun,
    Same,
    Up { points: u32 },
    Better,
    Down { points: u32 },
    Worse,
    TooClose,
    Tradeoff,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSummary {
    pub quality_pct: u32,
    pub security: SecurityLevel,
    pub scored: Option<Scored>,
    /// Whether the head's result holds at most one trial per case on each harness (a quick
    /// check, reused trials included): one trial per case can't carry a score.
    pub quick_check: bool,
    pub uplift: Option<Uplift>,
    pub baseline_score: Option<u32>,
    pub comparison: Comparison,
    pub cases: Vec<CaseSummary>,
    pub measures: Vec<MeasureSummary>,
    pub infrastructure_failures: u32,
    /// Graded trials that failed because a model judge couldn't decide: counted as not passed
    /// and shown as a count ("2 trials the judge couldn't decide").
    pub judge_undecided: u32,
    /// The head's trials that started and never finished, which count as failed ("2 trials
    /// timed out and count as failed.").
    pub unfinished: Option<UnfinishedTrials>,
}

impl EvalSummary {
    #[must_use]
    pub fn score(&self) -> Option<u32> {
        self.scored.map(|scored| scored.score)
    }

    #[must_use]
    pub fn band(&self) -> Option<ScoreBand> {
        self.scored.map(Scored::band)
    }

    #[must_use]
    pub fn measure(&self, measure: Measure) -> Option<&MeasureSummary> {
        self.measures
            .iter()
            .find(|summary| summary.measure == measure)
    }

    #[must_use]
    pub fn change_counts(&self) -> ChangeCounts {
        let mut counts = ChangeCounts::default();
        for case in &self.cases {
            match case.change {
                CaseChange::Regressed => counts.worse += 1,
                CaseChange::Improved => counts.better += 1,
                CaseChange::Same => counts.same += 1,
                CaseChange::ChangedNotCertain { .. } => counts.too_close += 1,
                CaseChange::NotEnoughData | CaseChange::NoBaseline => {}
            }
        }
        counts
    }

    #[must_use]
    pub fn rating(&self) -> Option<Rating> {
        if self.uplift.is_some_and(Uplift::makes_worse) {
            return Some(Rating::MakesResultsWorse);
        }
        self.band().map(Rating::Band)
    }

    #[must_use]
    pub const fn status(&self) -> SummaryStatus {
        let Some(scored) = self.scored else {
            return if self.infrastructure_failures > 0 {
                SummaryStatus::CouldNotFinish
            } else {
                SummaryStatus::NotRunYet
            };
        };
        let verdict = match self.comparison {
            Comparison::NotComparable(_) => return SummaryStatus::OlderTests,
            Comparison::NoBaseline | Comparison::NothingGraded => return SummaryStatus::FirstRun,
            Comparison::Compared(verdict) => verdict,
        };
        let now = scored.score;
        match verdict {
            ChangeVerdict::Same => SummaryStatus::Same,
            ChangeVerdict::Better => match self.baseline_score {
                Some(before) if now > before => SummaryStatus::Up {
                    points: now - before,
                },
                _ => SummaryStatus::Better,
            },
            ChangeVerdict::Worse => match self.baseline_score {
                Some(before) if before > now => SummaryStatus::Down {
                    points: before - now,
                },
                _ => SummaryStatus::Worse,
            },
            ChangeVerdict::TooClose => SummaryStatus::TooClose,
            ChangeVerdict::Tradeoff(_) => SummaryStatus::Tradeoff,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChangeCounts {
    pub worse: usize,
    pub better: usize,
    pub same: usize,
    pub too_close: usize,
}

#[must_use]
pub fn summarize(input: &SummaryInput) -> EvalSummary {
    let quick_check = quick_check(&input.runs);
    let head = pooled_by_measure(
        input
            .runs
            .iter()
            .flat_map(|run| run.current.cases.iter().map(|(id, counts)| (id, *counts))),
        &input.measures,
    );
    let scored = score(head.0, head.1)
        .filter(|_| !quick_check)
        .map(|(score, from)| Scored { score, from });
    let current_score = scored.map(|scored| scored.score);

    let (comparable_runs, not_comparable) = comparable_runs(&input.runs);

    let mut cases = Vec::new();
    let mut paired: BTreeMap<Measure, Vec<PairedCase>> = BTreeMap::new();
    let mut infrastructure_failures = 0;
    let mut judge_undecided = 0;
    let (mut unfinished, mut stopped) = (0_u32, 0_u32);
    for run in &input.runs {
        let baseline = run
            .baseline
            .as_ref()
            .filter(|(key, _)| comparable(key, &run.key).is_ok())
            .map(|(_, counts)| counts);
        for (case_id, counts) in &run.current.cases {
            infrastructure_failures += counts.infrastructure();
            let before = baseline.and_then(|baseline| baseline.cases.get(case_id).copied());
            let change = before.map_or(CaseChange::NoBaseline, |before| {
                classify_case(before, *counts, input.initial_trials)
            });
            if let Some(before) = before {
                paired
                    .entry(measure_of(&input.measures, case_id))
                    .or_default()
                    .push(PairedCase {
                        baseline: before,
                        head: *counts,
                    });
            }
            let indicators = run
                .current
                .indicators
                .get(case_id)
                .copied()
                .unwrap_or_default();
            judge_undecided += indicators.judge_undecided;
            unfinished += indicators.unfinished;
            stopped += indicators.stopped;
            cases.push(CaseSummary {
                case_id: case_id.clone(),
                harness: run.key.harness,
                counts: *counts,
                baseline: before,
                change,
                indicators,
            });
        }
    }

    let compared = !comparable_runs.is_empty();
    let measures = measure_summaries(head, &paired, compared, input.initial_trials);
    let baseline_score = compared.then(|| baseline_score(&measures)).flatten();

    let comparison = if compared {
        let cost = match (current_score, baseline_score) {
            (Some(now), Some(before)) => Some(cost_change(input, &comparable_runs, now, before)),
            _ => None,
        };
        let changes: Vec<MeasureChange> = measures
            .iter()
            .filter_map(|summary| summary.change)
            .collect();
        if changes.is_empty() {
            Comparison::NothingGraded
        } else {
            Comparison::Compared(verdict(&changes, cost))
        }
    } else {
        not_comparable.map_or(Comparison::NoBaseline, Comparison::NotComparable)
    };

    let uplift = uplift(&input.runs, input.initial_trials);

    EvalSummary {
        quality_pct: quality_pct(&input.quality),
        security: input.security,
        scored,
        quick_check,
        uplift,
        baseline_score,
        comparison,
        cases,
        measures,
        infrastructure_failures,
        judge_undecided,
        unfinished: unfinished_trials(unfinished, stopped),
    }
}

fn comparable_runs(runs: &[HarnessRun]) -> (Vec<&HarnessRun>, Option<NotComparable>) {
    let mut not_comparable = None;
    let comparable_runs = runs
        .iter()
        .filter(|run| match &run.baseline {
            Some((key, _)) => match comparable(key, &run.key) {
                Ok(()) => true,
                Err(reason) => {
                    not_comparable.get_or_insert(reason);
                    false
                }
            },
            None => false,
        })
        .collect();
    (comparable_runs, not_comparable)
}

fn unfinished_trials(unfinished: u32, stopped: u32) -> Option<UnfinishedTrials> {
    (unfinished > 0).then_some(UnfinishedTrials {
        count: unfinished,
        how: if stopped > 0 {
            HowUnfinished::Stopped
        } else {
            HowUnfinished::TimedOut
        },
    })
}

fn quick_check(runs: &[HarnessRun]) -> bool {
    let graded = runs
        .iter()
        .flat_map(|run| run.current.cases.values())
        .any(|counts| counts.tries() > 0);
    graded
        && runs.iter().all(|run| {
            run.current
                .cases
                .values()
                .all(|counts| counts.tries() + counts.infrastructure() <= 1)
        })
}

fn measure_summaries(
    head: (Option<PassRate>, Option<PassRate>),
    paired: &BTreeMap<Measure, Vec<PairedCase>>,
    compared: bool,
    initial_trials: u32,
) -> Vec<MeasureSummary> {
    Measure::ALL
        .into_iter()
        .zip(<[Option<PassRate>; 2]>::from(head))
        .filter_map(|(measure, rate)| {
            let changes = paired.get(&measure).map_or(&[][..], Vec::as_slice);
            Some(MeasureSummary {
                measure,
                head: rate?,
                baseline: PassRate::pooled(changes.iter().map(|pair| pair.baseline)),
                change: compared
                    .then(|| decide_measure(changes, initial_trials))
                    .flatten(),
            })
        })
        .collect()
}

fn baseline_score(measures: &[MeasureSummary]) -> Option<u32> {
    let rate = |measure| {
        measures
            .iter()
            .find(|summary| summary.measure == measure)
            .and_then(|summary| summary.baseline)
    };
    score(rate(Measure::Triggers), rate(Measure::Task)).map(|(score, _)| score)
}

/// What the skill adds: the same task cases with and without it. Trigger cases never run in
/// the no-skill arm.
fn uplift(runs: &[HarnessRun], initial_trials: u32) -> Option<Uplift> {
    let tasks: Vec<PairedCase> = runs
        .iter()
        .filter_map(|run| Some((run, run.without_skill.as_ref()?)))
        .flat_map(|(run, without)| {
            without.cases.iter().filter_map(|(case_id, counts)| {
                Some(PairedCase {
                    baseline: *counts,
                    head: *run.current.cases.get(case_id)?,
                })
            })
        })
        .collect();
    let with = PassRate::pooled(tasks.iter().map(|task| task.head))?;
    let without = PassRate::pooled(tasks.iter().map(|task| task.baseline))?;
    let worse = decide_measure(&tasks, initial_trials) == Some(MeasureChange::Worse);
    Uplift::of(with.pct(), without.pct(), worse)
}

fn cost_change(input: &SummaryInput, runs: &[&HarnessRun], now: u32, before: u32) -> CostChange {
    let per_task = |counts: Vec<Option<u64>>| -> Option<u64> {
        let known: Vec<u64> = counts.into_iter().flatten().collect();
        (!known.is_empty()).then(|| known.iter().sum::<u64>() / known.len() as u64)
    };
    let now_tokens = per_task(
        runs.iter()
            .map(|run| run.current.tokens_per_task())
            .collect(),
    );
    let before_tokens = per_task(
        runs.iter()
            .filter_map(|run| run.baseline.as_ref())
            .map(|(_, counts)| counts.tokens_per_task())
            .collect(),
    );
    let pct = |now: Option<u64>, before: Option<u64>| match (now, before) {
        (Some(now), Some(before)) if before > 0 => {
            let delta = i128::from(now) - i128::from(before);
            i32::try_from(delta * 100 / i128::from(before)).unwrap_or(0)
        }
        _ => 0,
    };
    let band_drop = {
        let (now_band, before_band) = (ScoreBand::of(now), ScoreBand::of(before));
        let drop = (before_band as i32) - (now_band as i32);
        match drop {
            ..=0 => BandDrop::None,
            1 => BandDrop::OneBand,
            _ => BandDrop::More,
        }
    };
    CostChange {
        score_delta: i32::try_from(now).unwrap_or(0) - i32::try_from(before).unwrap_or(0),
        band_drop,
        tokens_per_task_change_pct: pct(now_tokens, before_tokens),
        idle_change_pct: pct(input.idle_tokens, input.baseline_idle_tokens),
        idle_tokens_delta: match (input.idle_tokens, input.baseline_idle_tokens) {
            (Some(now), Some(before)) => {
                i32::try_from(i128::from(now) - i128::from(before)).unwrap_or(0)
            }
            _ => 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_scoring::QualityCheck;

    fn quality(passed: usize) -> Vec<QualityResult> {
        QualityCheck::ALL
            .iter()
            .enumerate()
            .map(|(index, check)| QualityResult {
                check: *check,
                passed: index < passed,
            })
            .collect()
    }

    /// A key on model `letter`: keys of two letters can't be compared.
    fn key(letter: char) -> ComparisonKey {
        ComparisonKey {
            effort: None,
            harness: HarnessId::ClaudeCode,
            model: format!("model-{letter}"),
            harness_version: "2.1.330".to_owned(),
        }
    }

    fn arm(cases: &[(&str, u32, u32)]) -> ArmCounts {
        ArmCounts {
            cases: cases
                .iter()
                .map(|(id, passes, tries)| {
                    (
                        CaseId::try_new(*id)
                            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
                        CaseCounts::try_new(*passes, *tries, 0)
                            .unwrap_or_else(|error| panic!("{error:?}: {}", "valid")),
                    )
                })
                .collect(),
            input_tokens: 800,
            output_tokens: 200,
            indicators: BTreeMap::new(),
        }
    }

    fn input(runs: Vec<HarnessRun>) -> SummaryInput {
        let measures = runs
            .iter()
            .flat_map(|run| run.current.cases.keys())
            .map(|id| {
                let measure = if id.as_str().starts_with("load") {
                    Measure::Triggers
                } else {
                    Measure::Task
                };
                (id.clone(), measure)
            })
            .collect();
        SummaryInput {
            quality: quality(10),
            security: SecurityLevel::None,
            idle_tokens: Some(60),
            baseline_idle_tokens: Some(60),
            runs,
            measures,
            initial_trials: 3,
        }
    }

    #[test]
    fn a_first_run_scores_without_a_verdict() {
        let summary = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 3, 3), ("b", 2, 3)]),
            baseline: None,
            without_skill: Some(arm(&[("b", 1, 3)])),
        }]));
        let tasks_only_5_of_6_trials = Scored {
            score: 83,
            from: ScoreFrom::TaskOnly,
        };
        assert_eq!(summary.scored, Some(tasks_only_5_of_6_trials));
        assert_eq!(summary.rating(), Some(Rating::Band(ScoreBand::Good)));
        assert_eq!(
            summary.uplift,
            Some(Uplift::Ratio {
                hundredths: 203,
                worse: false
            }),
            "uplift compares only the cases both arms ran: b, 67% against 33%"
        );
        assert_eq!(summary.comparison, Comparison::NoBaseline);
        assert_eq!(summary.status(), SummaryStatus::FirstRun);
        assert_eq!(summary.cases[0].change, CaseChange::NoBaseline);
        assert_eq!(summary.measure(Measure::Triggers), None);
        assert_eq!(
            summary
                .measure(Measure::Task)
                .map(|task| (task.head, task.change)),
            Some((PassRate::of(5, 6).unwrap_or_else(|| panic!("graded")), None))
        );
    }

    #[test]
    fn the_score_is_triggers_and_task_half_each_and_quality_stays_out() {
        let run = || HarnessRun {
            key: key('a'),
            current: arm(&[
                ("load-a", 9, 10),
                ("load-b", 9, 10),
                ("load-c", 9, 10),
                ("task-a", 3, 3),
                ("task-b", 3, 3),
                ("task-c", 2, 3),
            ]),
            baseline: None,
            without_skill: None,
        };
        let mut poor_quality = input(vec![run()]);
        poor_quality.quality = quality(2);
        for summary in [summarize(&input(vec![run()])), summarize(&poor_quality)] {
            assert_eq!(
                summary.scored,
                Some(Scored {
                    score: 89,
                    from: ScoreFrom::Both
                })
            );
        }
        let triggers_only = summarize(&input(vec![HarnessRun {
            current: arm(&[("load-a", 9, 10)]),
            ..run()
        }]));
        assert_eq!(
            triggers_only.scored,
            Some(Scored {
                score: 90,
                from: ScoreFrom::TriggersOnly
            })
        );
    }

    #[test]
    fn a_result_of_one_trial_per_case_is_a_quick_check_with_no_score() {
        let quick = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 1, 1), ("b", 0, 1)]),
            baseline: None,
            without_skill: None,
        }]));
        assert_eq!((quick.quick_check, quick.scored), (true, None));
        assert_eq!(quick.cases.len(), 2, "its counts stay");
        let standard = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 1, 1), ("b", 1, 2)]),
            baseline: None,
            without_skill: None,
        }]));
        assert!(!standard.quick_check);
        assert!(standard.scored.is_some());
        let nothing = summarize(&input(Vec::new()));
        assert!(!nothing.quick_check, "no graded trial is no quick check");
    }

    #[test]
    fn a_skill_that_makes_results_worse_is_rated_so_whatever_its_band() {
        let cases = ["a", "b", "c", "d", "e", "f"];
        let with_and_without = |cases: &[&str], with: u32, without: u32| {
            let passing = |passes| {
                arm(&cases
                    .iter()
                    .map(|case| (*case, passes, 3))
                    .collect::<Vec<_>>())
            };
            summarize(&input(vec![HarnessRun {
                key: key('a'),
                current: passing(with),
                baseline: None,
                without_skill: Some(passing(without)),
            }]))
        };
        assert_eq!(
            with_and_without(&cases, 1, 3).rating(),
            Some(Rating::MakesResultsWorse)
        );
        // One case that did worse can be chance, as between two versions.
        let one_case = with_and_without(&cases[..1], 2, 3);
        assert_eq!(
            one_case.uplift,
            Some(Uplift::Ratio {
                hundredths: 67,
                worse: false
            })
        );
        assert_eq!(one_case.rating(), one_case.band().map(Rating::Band));
        assert_eq!(with_and_without(&cases, 0, 0).uplift, None);
    }

    #[test]
    fn a_measure_that_got_worse_reads_as_down_and_a_small_move_as_too_close() {
        let fell: Vec<(String, u32, u32)> = (0..6)
            .map(|n| (format!("fell-{n}"), 0, 8))
            .chain([("kept".to_owned(), 8, 8)])
            .collect();
        let before: Vec<(String, u32, u32)> =
            fell.iter().map(|(id, _, _)| (id.clone(), 8, 8)).collect();
        let named = |cases: &[(String, u32, u32)]| {
            arm(&cases
                .iter()
                .map(|(id, passes, tries)| (id.as_str(), *passes, *tries))
                .collect::<Vec<_>>())
        };
        let regressed = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: named(&fell),
            baseline: Some((key('a'), named(&before))),
            without_skill: None,
        }]));
        assert_eq!(
            regressed.comparison,
            Comparison::Compared(ChangeVerdict::Worse)
        );
        assert_eq!(
            regressed.status(),
            SummaryStatus::Down { points: 86 },
            "8 of 56 trials now (14), all 56 before (100)"
        );
        assert_eq!(regressed.change_counts().worse, 6);
        let task = regressed.measure(Measure::Task).copied();
        assert_eq!(
            task.map(|task| (
                task.head.passes(),
                task.head.tries(),
                task.baseline.map(PassRate::passes),
                task.change
            )),
            Some((8, 56, Some(56), Some(MeasureChange::Worse)))
        );

        let thirty: Vec<(String, u32, u32)> =
            (0..30).map(|n| (format!("load-{n}"), 3, 3)).collect();
        let mut one_flaky = thirty.clone();
        one_flaky[0].1 = 2;
        let same = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: named(&one_flaky),
            baseline: Some((key('a'), named(&thirty))),
            without_skill: None,
        }]));
        assert_eq!(same.status(), SummaryStatus::Same);
        assert_eq!(
            same.measure(Measure::Triggers)
                .and_then(|triggers| triggers.change),
            Some(MeasureChange::Same)
        );

        let close = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 2, 3)]),
            baseline: Some((key('a'), arm(&[("a", 3, 3)]))),
            without_skill: None,
        }]));
        assert_eq!(close.status(), SummaryStatus::TooClose);
    }

    #[test]
    fn results_on_another_model_are_not_compared() {
        let summary = summarize(&input(vec![HarnessRun {
            key: key('b'),
            current: arm(&[("a", 0, 8)]),
            baseline: Some((key('a'), arm(&[("a", 8, 8)]))),
            without_skill: None,
        }]));
        assert_eq!(
            summary.comparison,
            Comparison::NotComparable(NotComparable::OtherModel)
        );
        assert_eq!(summary.status(), SummaryStatus::OlderTests);
        assert_eq!(summary.cases[0].change, CaseChange::NoBaseline);
    }

    #[test]
    fn without_tests_there_is_quality_only() {
        let summary = summarize(&input(Vec::new()));
        assert_eq!((summary.scored, summary.quality_pct), (None, 100));
        assert_eq!(summary.status(), SummaryStatus::NotRunYet);
    }

    #[test]
    fn a_case_reads_loaded_in_k_of_n_and_counts_the_judge_undecided() {
        use domain::eval_result::GraderFailure;
        let case = CaseId::try_new("a").unwrap_or_else(|error| panic!("{error:?}: valid"));
        let undecided = TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "(model-judged) is polite".to_owned(),
                observed: crate::eval_trial::JUDGE_UNDECIDED.to_owned(),
            }],
        };
        let unfinished = TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: crate::eval_ending::UNFINISHED_CHECK.to_owned(),
                observed: "didn't finish within 300 s".to_owned(),
            }],
        };
        let mut counts = ArmCounts::default();
        let metrics = TrialMetrics::default();
        counts.record(&case, &TrialOutcome::Pass, &metrics, SkillLoad::Loaded);
        counts.record(&case, &TrialOutcome::Pass, &metrics, SkillLoad::NotLoaded);
        counts.record(&case, &undecided, &metrics, SkillLoad::Loaded);
        counts.record(&case, &unfinished, &metrics, SkillLoad::NotLoaded);
        counts.record(
            &case,
            &TrialOutcome::Infrastructure {
                reason: domain::eval_result::InfrastructureReason::Cancelled,
            },
            &metrics,
            SkillLoad::Loaded,
        );
        let summary = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: counts,
            baseline: None,
            without_skill: None,
        }]));
        assert_eq!(
            summary.cases[0].indicators,
            CaseIndicators {
                loaded: 2,
                graded: 4,
                judge_undecided: 1,
                unfinished: 1,
                stopped: 0,
            }
        );
        assert_eq!(
            (
                summary.cases[0].counts.passes(),
                summary.cases[0].counts.tries()
            ),
            (2, 4)
        );
        assert_eq!(summary.judge_undecided, 1);
        assert_eq!(
            summary.unfinished,
            Some(UnfinishedTrials {
                count: 1,
                how: HowUnfinished::TimedOut
            })
        );
    }
}
