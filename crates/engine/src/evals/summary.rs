//! Turns a skill's counts into the one answer the Evals page shows: its score, the change from
//! the version before, and the cases behind it (docs/evals-plan.md, Statistics and Scoring).
//!
//! Storage supplies counts; this module classifies; the desktop and the CLI word it. The score
//! summarises, and the per-case intervals decide: [`SummaryStatus::Down`] is said only when a
//! case really regressed, otherwise the change is [`SummaryStatus::TooClose`].

use std::collections::BTreeMap;

use domain::eval_result::CaseCounts;
use domain::eval_suite::CaseId;
use domain::harness::HarnessId;

use crate::eval_scoring::{
    QualityResult, ScoreBand, SecurityLevel, Uplift, impact_pct, quality_pct, score,
};
use crate::eval_statistics::{
    BandDrop, CaseChange, ChangeVerdict, ComparisonKey, CostChange, NotComparable, classify_case,
    comparable, verdict,
};

/// Passes and graded tries.
type Rate = (u32, u32);

/// One arm's counts on one harness.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ArmCounts {
    pub cases: BTreeMap<CaseId, CaseCounts>,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

impl ArmCounts {
    /// Tokens per graded or failed trial, when any ran.
    #[must_use]
    pub fn tokens_per_task(&self) -> Option<u64> {
        let trials: u64 = self
            .cases
            .values()
            .map(|counts| u64::from(counts.tries() + counts.infrastructure()))
            .sum();
        (trials > 0).then(|| (self.input_tokens + self.output_tokens) / trials)
    }

    fn rates(&self) -> Vec<(u32, u32)> {
        self.cases
            .values()
            .map(|counts| (counts.passes(), counts.tries()))
            .collect()
    }
}

/// One harness's latest run of a skill, and what it's compared with.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessRun {
    /// What it ran under, harness included.
    pub key: ComparisonKey,
    pub current: ArmCounts,
    /// The earlier Revision's counts, with the key they ran under.
    pub baseline: Option<(ComparisonKey, ArmCounts)>,
    /// The same tests with nothing delivered.
    pub without_skill: Option<ArmCounts>,
}

/// Everything a summary reads.
#[derive(Clone, Debug)]
pub struct SummaryInput {
    pub quality: Vec<QualityResult>,
    /// Quality of the baseline Revision, when it differs.
    pub baseline_quality: Option<Vec<QualityResult>>,
    pub security: SecurityLevel,
    pub idle_tokens: Option<u64>,
    pub baseline_idle_tokens: Option<u64>,
    pub runs: Vec<HarnessRun>,
    /// Trials per case in a first pass, to tell confirmed changes apart.
    pub initial_trials: u32,
}

/// One case on one harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseSummary {
    pub case_id: CaseId,
    pub harness: HarnessId,
    pub counts: CaseCounts,
    pub baseline: Option<CaseCounts>,
    /// [`CaseChange::NoBaseline`] exactly when `baseline` is `None`.
    pub change: CaseChange,
}

/// A skill's score, when any try was graded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Scored {
    pub impact_pct: u32,
    /// Out of 100.
    pub score: u32,
}

impl Scored {
    /// What the score means.
    #[must_use]
    pub const fn band(self) -> ScoreBand {
        ScoreBand::of(self.score)
    }
}

/// How the latest runs compare with the baseline Revision's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    /// No harness ran the baseline: a first run.
    NoBaseline,
    /// The baseline ran under another key, so it isn't compared.
    NotComparable(NotComparable),
    /// At least one harness compared, with this verdict.
    Compared(ChangeVerdict),
}

impl Comparison {
    /// The verdict, when compared.
    #[must_use]
    pub const fn verdict(self) -> Option<ChangeVerdict> {
        match self {
            Self::Compared(verdict) => Some(verdict),
            Self::NoBaseline | Self::NotComparable(_) => None,
        }
    }
}

/// What a score says beside its number: its band, unless the skill makes results worse, which
/// overrides it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Rating {
    MakesResultsWorse,
    Band(ScoreBand),
}

/// The one status beside the score, which the desktop and the CLI word with the baseline's name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SummaryStatus {
    /// No try was graded and some couldn't finish.
    CouldNotFinish,
    /// No try ran.
    NotRunYet,
    /// The baseline ran other tests, on another model or harness version: run again.
    OlderTests,
    FirstRun,
    Same,
    /// Better, and the score rose by `points`.
    Up {
        points: u32,
    },
    /// Better, though the score didn't rise.
    Better,
    /// Worse, and the score fell by `points`.
    Down {
        points: u32,
    },
    /// Worse, though the score didn't fall.
    Worse,
    TooClose,
    Tradeoff,
}

/// The skill's answer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSummary {
    pub quality_pct: u32,
    pub security: SecurityLevel,
    /// `None` when no try was graded, or when the result is a quick check.
    pub scored: Option<Scored>,
    /// Whether the head's result holds at most one trial per case on each harness (a quick
    /// check, reused trials included): one trial per case can't carry a score.
    pub quick_check: bool,
    pub uplift: Option<Uplift>,
    pub baseline_score: Option<u32>,
    pub comparison: Comparison,
    pub cases: Vec<CaseSummary>,
    pub infrastructure_failures: u32,
}

impl EvalSummary {
    /// The score out of 100, when any try was graded.
    #[must_use]
    pub fn score(&self) -> Option<u32> {
        self.scored.map(|scored| scored.score)
    }

    /// The band, when scored.
    #[must_use]
    pub fn band(&self) -> Option<ScoreBand> {
        self.scored.map(Scored::band)
    }

    /// How many cases got worse, better, stayed the same, or moved without certainty.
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

    /// The band, unless the skill makes results worse, which overrides it.
    #[must_use]
    pub fn rating(&self) -> Option<Rating> {
        if self.uplift.is_some_and(Uplift::makes_worse) {
            return Some(Rating::MakesResultsWorse);
        }
        self.band().map(Rating::Band)
    }

    /// The one status beside the score.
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
            Comparison::NoBaseline => return SummaryStatus::FirstRun,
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

/// Cases by how they changed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ChangeCounts {
    pub worse: usize,
    pub better: usize,
    pub same: usize,
    pub too_close: usize,
}

/// Summarises a skill's latest runs.
#[must_use]
pub fn summarize(input: &SummaryInput) -> EvalSummary {
    let quality = quality_pct(&input.quality);
    let rates: Vec<(u32, u32)> = input
        .runs
        .iter()
        .flat_map(|run| run.current.rates())
        .collect();
    let quick_check = !rates.is_empty()
        && input.runs.iter().all(|run| {
            run.current
                .cases
                .values()
                .all(|counts| counts.tries() + counts.infrastructure() <= 1)
        });
    let scored = impact_pct(&rates)
        .filter(|_| !quick_check)
        .map(|impact_pct| Scored {
            impact_pct,
            score: score(impact_pct, quality),
        });
    let current_score = scored.map(|scored| scored.score);

    let mut not_comparable = None;
    let comparable_runs: Vec<&HarnessRun> = input
        .runs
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

    let mut cases = Vec::new();
    let mut changes = Vec::new();
    let mut infrastructure_failures = 0;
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
            if before.is_some() {
                changes.push(change);
            }
            cases.push(CaseSummary {
                case_id: case_id.clone(),
                harness: run.key.harness,
                counts: *counts,
                baseline: before,
                change,
            });
        }
    }

    let baseline_rates: Vec<(u32, u32)> = comparable_runs
        .iter()
        .filter_map(|run| run.baseline.as_ref())
        .flat_map(|(_, counts)| counts.rates())
        .collect();
    let baseline_quality = input
        .baseline_quality
        .as_deref()
        .map_or(quality, quality_pct);
    let baseline_score = impact_pct(&baseline_rates).map(|impact| score(impact, baseline_quality));

    let comparison = if comparable_runs.is_empty() {
        not_comparable.map_or(Comparison::NoBaseline, Comparison::NotComparable)
    } else {
        let cost = match (current_score, baseline_score) {
            (Some(now), Some(before)) => Some(cost_change(input, &comparable_runs, now, before)),
            _ => None,
        };
        Comparison::Compared(verdict(&changes, cost))
    };

    // Uplift compares the same task cases with and without the skill; trigger cases never run
    // in the no-skill arm.
    let (with_tasks, without_tasks): (Vec<Rate>, Vec<Rate>) = input
        .runs
        .iter()
        .filter_map(|run| Some((run, run.without_skill.as_ref()?)))
        .flat_map(|(run, without)| {
            without.cases.iter().filter_map(|(case_id, counts)| {
                let with = run.current.cases.get(case_id)?;
                Some((
                    (with.passes(), with.tries()),
                    (counts.passes(), counts.tries()),
                ))
            })
        })
        .unzip();
    let uplift = match (impact_pct(&with_tasks), impact_pct(&without_tasks)) {
        (Some(with), Some(without)) => Some(Uplift::of(with, without)),
        _ => None,
    };

    EvalSummary {
        quality_pct: quality,
        security: input.security,
        scored,
        quick_check,
        uplift,
        baseline_score,
        comparison,
        cases,
        infrastructure_failures,
    }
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
        }
    }

    fn input(runs: Vec<HarnessRun>) -> SummaryInput {
        SummaryInput {
            quality: quality(10),
            baseline_quality: None,
            security: SecurityLevel::None,
            idle_tokens: Some(60),
            baseline_idle_tokens: Some(60),
            runs,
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
        assert_eq!(
            summary.scored,
            Some(Scored {
                impact_pct: 83,
                score: 88
            })
        );
        assert_eq!(summary.rating(), Some(Rating::Band(ScoreBand::Good)));
        // Uplift compares only the cases both arms ran: b, 2 of 3 against 1 of 3.
        assert_eq!(summary.uplift, Some(Uplift::Ratio { hundredths: 203 }));
        assert_eq!(summary.comparison, Comparison::NoBaseline);
        assert_eq!(summary.status(), SummaryStatus::FirstRun);
        assert_eq!(summary.cases[0].change, CaseChange::NoBaseline);
    }

    /// One trial per case can't carry a score; a second trial on any case can.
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
        let summary = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 1, 3)]),
            baseline: None,
            without_skill: Some(arm(&[("a", 3, 3)])),
        }]));
        assert_eq!(summary.rating(), Some(Rating::MakesResultsWorse));
    }

    #[test]
    fn a_confirmed_regression_reads_as_down_and_a_small_move_as_too_close() {
        let regressed = summarize(&input(vec![HarnessRun {
            key: key('a'),
            current: arm(&[("a", 0, 8), ("b", 8, 8)]),
            baseline: Some((key('a'), arm(&[("a", 8, 8), ("b", 8, 8)]))),
            without_skill: None,
        }]));
        assert_eq!(
            regressed.comparison,
            Comparison::Compared(ChangeVerdict::Worse)
        );
        assert_eq!(regressed.status(), SummaryStatus::Down { points: 35 });
        assert_eq!(regressed.change_counts().worse, 1);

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
}
