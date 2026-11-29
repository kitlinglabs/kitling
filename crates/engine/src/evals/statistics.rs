//! Wilson intervals, per-case changes, the per-measure test and the one verdict of a comparison
//! (docs/evals-plan.md, Statistics, and Next: Engine: results 5 and 7).
//!
//! A comparison is decided per measure, paired by case: every trigger case together
//! ([`Measure::Triggers`]) and every task case together ([`Measure::Task`]), each with an exact
//! two-sided sign test ([`sign_test`]) over the cases (on each harness) whose pass rate moved.
//! Per-case changes ([`classify_case`], Wilson intervals) explain the verdict and never decide
//! it.
//!
//! Why a sign test, not a paired permutation test on the rate differences: a case's pass rate
//! comes from 1 to 8 trials, so differences are coarse (thirds, halves) and most cases tie. The
//! sign test reads only which way each case moved, so a case with 8 trials weighs no more than
//! one with 3 and a single case that swung from 3 of 3 to 0 of 3 can't decide a measure alone.
//! It is exact from the binomial, cheap, and says what it found in words a person can check
//! ("6 cases got worse, none better"). Both tests share the same floor: with fewer than 6 cases
//! of a kind no result reaches significance at 0.05, so such a measure is too close to call
//! whenever it moved.

use std::collections::BTreeSet;

use domain::eval_result::CaseCounts;
use domain::eval_suite::{EvalEffort, TrialKind};
use domain::harness::HarnessId;

/// Trials added to both arms of a case whose count changed, at most: confirm trials run only
/// where the measure's decision can still flip ([`can_still_flip`]).
pub const CONFIRM_TRIALS: u32 = 5;

/// A measure's test decides at this two-sided significance level.
pub const SIGNIFICANCE: f64 = 0.05;

/// The z-score of a two-sided 95% interval.
const Z_95: f64 = 1.959_963_984_540_054;

/// A Tradeoff's score may drop at most this much.
pub const TRADEOFF_MAX_SCORE_DROP: i32 = 5;

/// A Tradeoff must save at least this share of tokens per task, or of idle cost.
pub const TRADEOFF_MIN_SAVING_PCT: i32 = 20;

/// A 95% Wilson score interval, in tenths of a percent so it stays exact and comparable.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Interval {
    pub low_permille: u16,
    pub high_permille: u16,
}

impl Interval {
    /// Whether the two intervals share any point.
    #[must_use]
    pub const fn overlaps(self, other: Self) -> bool {
        self.low_permille <= other.high_permille && other.low_permille <= self.high_permille
    }

    /// The low end in whole percent, rounded.
    #[must_use]
    pub fn low_pct(self) -> u32 {
        (u32::from(self.low_permille) + 5) / 10
    }

    /// The high end in whole percent, rounded.
    #[must_use]
    pub fn high_pct(self) -> u32 {
        (u32::from(self.high_permille) + 5) / 10
    }
}

/// The 95% Wilson interval of `passes` in `tries`, or `None` with no tries.
#[must_use]
pub fn wilson(passes: u32, tries: u32) -> Option<Interval> {
    if tries == 0 {
        return None;
    }
    let n = f64::from(tries);
    let p = f64::from(passes.min(tries)) / n;
    let z2 = Z_95 * Z_95;
    let denominator = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denominator;
    let half = Z_95 * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denominator;
    let permille = |value: f64| {
        // Clamped to 0..=1000 before the cast, so it always fits.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let value = (value.clamp(0.0, 1.0) * 1000.0).round() as u16;
        value
    };
    Some(Interval {
        low_permille: permille(centre - half),
        high_permille: permille(centre + half),
    })
}

/// How one case moved between a baseline and a new run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaseChange {
    /// No baseline ran this case, so there is nothing to compare.
    NoBaseline,
    /// One side has no graded trials.
    NotEnoughData,
    /// The pass rate is the same.
    Same,
    /// The intervals don't overlap and the new rate is lower.
    Regressed,
    /// The intervals don't overlap and the new rate is higher.
    Improved,
    /// The rate moved but the intervals overlap ("Too close to call").
    ChangedNotCertain {
        /// Whether a confirm run has already added trials to this case.
        confirmed: Confirmation,
    },
}

impl CaseChange {
    /// The stable word for this change in machine-readable output.
    #[must_use]
    pub const fn wire_value(self) -> &'static str {
        match self {
            Self::NoBaseline => "no-baseline",
            Self::NotEnoughData => "not-enough-data",
            Self::Same => "same",
            Self::Regressed => "regressed",
            Self::Improved => "improved",
            Self::ChangedNotCertain { .. } => "changed-not-certain",
        }
    }
}

/// Whether a changed case has had its confirm trials.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Confirmation {
    /// Fewer trials than an initial run plus a confirm run: run more.
    Pending,
    /// The confirm trials ran and the intervals still overlap.
    Done,
}

/// Classifies one case from its baseline and new counts.
#[must_use]
pub fn classify_case(old: CaseCounts, new: CaseCounts, initial_trials: u32) -> CaseChange {
    let (Some(old_interval), Some(new_interval)) = (
        wilson(old.passes(), old.tries()),
        wilson(new.passes(), new.tries()),
    ) else {
        return CaseChange::NotEnoughData;
    };
    // Compare rates exactly: passes/tries as cross products.
    let old_rate = u64::from(old.passes()) * u64::from(new.tries());
    let new_rate = u64::from(new.passes()) * u64::from(old.tries());
    if old_rate == new_rate {
        return CaseChange::Same;
    }
    if !old_interval.overlaps(new_interval) {
        return if new_rate < old_rate {
            CaseChange::Regressed
        } else {
            CaseChange::Improved
        };
    }
    let confirmed = if old.tries().min(new.tries()) >= initial_trials + CONFIRM_TRIALS {
        Confirmation::Done
    } else {
        Confirmation::Pending
    };
    CaseChange::ChangedNotCertain { confirmed }
}

/// A regression case is one the baseline passed every time: only those are checked on save and
/// before an update.
#[must_use]
pub const fn is_regression_case(baseline: CaseCounts) -> bool {
    baseline.passed_every_time()
}

/// The one verdict of a comparison, after Braintrust's four outcomes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChangeVerdict {
    Better,
    Worse,
    Same,
    /// Counts moved but the intervals still overlap ("Too close to call").
    TooClose,
    /// Worse but much cheaper, or better but much dearer, by this much.
    Tradeoff(CostChange),
}

/// What a comparison's verdict is decided from, besides the per-case changes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CostChange {
    /// New score minus old score.
    pub score_delta: i32,
    /// Whether the new score is in the same band as the old or the next one down.
    pub band_drop: BandDrop,
    /// Percent change of tokens per task, new against old (negative is cheaper).
    pub tokens_per_task_change_pct: i32,
    /// Percent change of idle cost (negative is cheaper).
    pub idle_change_pct: i32,
    /// New idle tokens minus old.
    pub idle_tokens_delta: i32,
}

/// How far the score band fell.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BandDrop {
    /// Same band, or higher.
    None,
    /// Exactly one band lower.
    OneBand,
    /// Two or more bands lower.
    More,
}

/// What a comparison decides on its own (docs/evals-plan.md, Engine: results 5): every trigger
/// case together, and every task case together.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum Measure {
    Triggers,
    Task,
}

impl Measure {
    /// Both measures, in the order the page shows them.
    pub const ALL: [Self; 2] = [Self::Triggers, Self::Task];

    /// The measure a case of `kind` counts toward.
    #[must_use]
    pub const fn of(kind: TrialKind) -> Self {
        match kind {
            TrialKind::ShouldLoad | TrialKind::ShouldNotLoad => Self::Triggers,
            TrialKind::Task => Self::Task,
        }
    }
}

/// One case on one harness in both versions: the unit a measure's test pairs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairedCase {
    pub baseline: CaseCounts,
    pub head: CaseCounts,
}

/// Which way a paired case's pass rate went.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Direction {
    Down,
    Tie,
    Up,
}

/// Compares `head_passes / head_tries` with `baseline_passes / baseline_tries` exactly, as
/// cross products. Both tries are above zero.
fn direction(baseline: (u32, u32), head: (u32, u32)) -> Direction {
    let before = u64::from(baseline.0) * u64::from(head.1);
    let now = u64::from(head.0) * u64::from(baseline.1);
    match now.cmp(&before) {
        std::cmp::Ordering::Less => Direction::Down,
        std::cmp::Ordering::Equal => Direction::Tie,
        std::cmp::Ordering::Greater => Direction::Up,
    }
}

impl PairedCase {
    /// Which way it moved; `None` when a version has no graded trial of it.
    fn direction(self) -> Option<Direction> {
        (self.baseline.tries() > 0 && self.head.tries() > 0).then(|| {
            direction(
                (self.baseline.passes(), self.baseline.tries()),
                (self.head.passes(), self.head.tries()),
            )
        })
    }

    /// Confirm trials each version can still get: up to `initial_trials` plus
    /// [`CONFIRM_TRIALS`].
    const fn room(counts: CaseCounts, initial_trials: u32) -> u32 {
        (initial_trials + CONFIRM_TRIALS).saturating_sub(counts.tries())
    }

    /// Whether its rate moved and confirm trials could still be added to it: the cases confirm
    /// trials go to.
    #[must_use]
    pub fn still_open(self, initial_trials: u32) -> bool {
        matches!(self.direction(), Some(Direction::Down | Direction::Up))
            && (Self::room(self.baseline, initial_trials) > 0
                || Self::room(self.head, initial_trials) > 0)
    }

    /// The directions reachable once each version gets up to its room of confirm trials, each
    /// passing or failing: `[down, tie, up]`.
    fn reachable(self, initial_trials: u32) -> [bool; 3] {
        let mut reachable = [false; 3];
        let sides = |counts: CaseCounts| {
            let room = Self::room(counts, initial_trials);
            (0..=room).flat_map(move |added| {
                (0..=added).map(move |passed| (counts.passes() + passed, counts.tries() + added))
            })
        };
        for baseline in sides(self.baseline) {
            for head in sides(self.head) {
                let index = match direction(baseline, head) {
                    Direction::Down => 0,
                    Direction::Tie => 1,
                    Direction::Up => 2,
                };
                reachable[index] = true;
            }
        }
        reachable
    }
}

/// The exact two-sided sign test: the chance of a split at least as uneven as `down` against
/// `up` if each moved case were equally likely to go either way. 1 when nothing moved.
#[must_use]
pub fn sign_test(down: u32, up: u32) -> f64 {
    let moved = down + up;
    let fewer = down.min(up);
    // P(X <= fewer) for X ~ Binomial(moved, 1/2), term by term in logs so no term underflows
    // before it is summed: ln C(moved, i) - moved * ln 2.
    let mut ln_term = -f64::from(moved) * std::f64::consts::LN_2;
    let mut tail = ln_term.exp();
    for i in 0..fewer {
        ln_term += (f64::from(moved - i) / f64::from(i + 1)).ln();
        tail += ln_term.exp();
    }
    (2.0 * tail).min(1.0)
}

/// How one measure moved, by its test.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MeasureChange {
    /// Nothing moved, or the test could have found a change and didn't.
    Same,
    Better,
    Worse,
    /// The rates moved and the test can't decide yet: too few cases of this kind for any split
    /// to be significant, or confirm trials still to come could change the answer.
    TooClose,
}

impl MeasureChange {
    /// The stable word for this change in machine-readable output.
    #[must_use]
    pub const fn wire_value(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Better => "better",
            Self::Worse => "worse",
            Self::TooClose => "too-close",
        }
    }
}

/// Cases that moved down and up.
fn tally(pairs: &[PairedCase]) -> (u32, u32, u32) {
    let (mut down, mut up, mut compared) = (0, 0, 0);
    for direction in pairs.iter().filter_map(|pair| pair.direction()) {
        compared += 1;
        match direction {
            Direction::Down => down += 1,
            Direction::Up => up += 1,
            Direction::Tie => {}
        }
    }
    (down, up, compared)
}

/// Worse or Better when the split of `down` against `up` is significant; `None` otherwise.
fn significant(down: u32, up: u32) -> Option<MeasureChange> {
    (sign_test(down, up) <= SIGNIFICANCE).then_some(if down > up {
        MeasureChange::Worse
    } else {
        MeasureChange::Better
    })
}

/// Decides one measure from its paired cases, after `initial_trials` per case (before confirm
/// trials).
///
/// Worse or Better when the sign test is significant. Otherwise Same when nothing moved, or
/// when the test had the cases to find a change and confirm trials can't change its answer;
/// Too close to call when it moved and the test can't decide: fewer than 6 cases compared (no
/// split of so few is significant), or confirm trials still to come could flip it.
#[must_use]
pub fn decide_measure(pairs: &[PairedCase], initial_trials: u32) -> MeasureChange {
    let (down, up, compared) = tally(pairs);
    if let Some(decided) = significant(down, up) {
        return decided;
    }
    if down + up == 0 {
        return MeasureChange::Same;
    }
    if significant(compared, 0).is_none() || can_still_flip(pairs, initial_trials) {
        MeasureChange::TooClose
    } else {
        MeasureChange::Same
    }
}

/// Whether confirm trials could still change a measure's answer (Worse, Better, or neither).
///
/// Each case that moved and has room gets up to [`CONFIRM_TRIALS`] more in each version, any
/// of them passing or failing; cases that tied or are full stay as they are. A measure that
/// can't flip gets no confirm trials (docs/evals-plan.md, Engine: results 7).
#[must_use]
pub fn can_still_flip(pairs: &[PairedCase], initial_trials: u32) -> bool {
    let (down, up, _) = tally(pairs);
    let now = significant(down, up);
    let (mut fixed_down, mut fixed_up) = (0, 0);
    let mut open = Vec::new();
    for pair in pairs {
        if pair.still_open(initial_trials) {
            open.push(pair.reachable(initial_trials));
        } else {
            match pair.direction() {
                Some(Direction::Down) => fixed_down += 1,
                Some(Direction::Up) => fixed_up += 1,
                Some(Direction::Tie) | None => {}
            }
        }
    }
    if open.is_empty() {
        return false;
    }
    // Every (down, up) split the open cases can reach.
    let mut splits = BTreeSet::from([(fixed_down, fixed_up)]);
    for [can_down, can_tie, can_up] in open {
        splits = splits
            .into_iter()
            .flat_map(|(down, up)| {
                [
                    can_down.then_some((down + 1, up)),
                    can_tie.then_some((down, up)),
                    can_up.then_some((down, up + 1)),
                ]
            })
            .flatten()
            .collect();
    }
    splits
        .into_iter()
        .any(|(down, up)| significant(down, up) != now)
}

/// Decides the verdict from each measure's change and the cost.
///
/// Worse when any measure is worse; Better when any is better and none worse; Too close to call
/// when neither, and a measure's test couldn't decide; Same otherwise. A Worse result with a
/// small score drop (at most [`TRADEOFF_MAX_SCORE_DROP`], at most one band) and a large saving
/// ([`TRADEOFF_MIN_SAVING_PCT`] of tokens per task or idle cost) is a Tradeoff, and so is the
/// mirror case. A Tradeoff never hides a failure: callers still list what got worse.
#[must_use]
pub fn verdict(measures: &[MeasureChange], cost: Option<CostChange>) -> ChangeVerdict {
    let worse = measures.contains(&MeasureChange::Worse);
    let better = measures.contains(&MeasureChange::Better);
    let too_close = measures.contains(&MeasureChange::TooClose);
    let tradeoff = ChangeVerdict::Tradeoff;
    if worse {
        return match cost {
            Some(cost)
                if cost.score_delta >= -TRADEOFF_MAX_SCORE_DROP
                    && cost.band_drop != BandDrop::More
                    && (cost.tokens_per_task_change_pct <= -TRADEOFF_MIN_SAVING_PCT
                        || cost.idle_change_pct <= -TRADEOFF_MIN_SAVING_PCT) =>
            {
                tradeoff(cost)
            }
            _ => ChangeVerdict::Worse,
        };
    }
    if better {
        return match cost {
            Some(cost)
                if cost.tokens_per_task_change_pct >= TRADEOFF_MIN_SAVING_PCT
                    || cost.idle_change_pct >= TRADEOFF_MIN_SAVING_PCT =>
            {
                tradeoff(cost)
            }
            _ => ChangeVerdict::Better,
        };
    }
    if too_close {
        ChangeVerdict::TooClose
    } else {
        ChangeVerdict::Same
    }
}

/// The comparison key of a result: two results compare only when all four agree.
///
/// Each cell already ran the current case ([`domain::eval_suite::EvalCase::digest`]), so the
/// suite as a whole is not part of it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ComparisonKey {
    pub harness: HarnessId,
    /// The model the trials ran on (reported by the harness, else the one asked for).
    pub model: String,
    /// The effort the trials were asked to run at; `None` for the harness's or model's default.
    pub effort: Option<EvalEffort>,
    pub harness_version: String,
}

/// Why two results can't be compared, so the page can say so instead of showing a difference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotComparable {
    OtherModel,
    OtherEffort,
    OtherHarnessVersion,
    OtherHarness,
}

/// Whether `old` and `new` can be compared.
///
/// # Errors
///
/// Returns the first difference that makes them incomparable.
pub fn comparable(old: &ComparisonKey, new: &ComparisonKey) -> Result<(), NotComparable> {
    if old.harness != new.harness {
        Err(NotComparable::OtherHarness)
    } else if old.model != new.model {
        Err(NotComparable::OtherModel)
    } else if old.effort != new.effort {
        Err(NotComparable::OtherEffort)
    } else if old.harness_version != new.harness_version {
        Err(NotComparable::OtherHarnessVersion)
    } else {
        Ok(())
    }
}

/// What one harness runs on.
///
/// Its version, the model asked for (`None`: its own default) and the effort asked for (`None`:
/// its or the model's default). Results are reused only on what a run runs on now, and a result
/// on anything else is stale.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RunOn {
    pub harness_version: String,
    pub model: Option<String>,
    pub effort: Option<EvalEffort>,
}

/// A result is stale when the harness version, the model or the effort asked for has changed
/// since it ran (`ran`) to what a run runs on now (`now`).
#[must_use]
pub fn is_stale(ran: &RunOn, now: &RunOn) -> bool {
    ran != now
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_case_change_has_a_stable_wire_word() {
        let words = [
            (CaseChange::NoBaseline, "no-baseline"),
            (CaseChange::NotEnoughData, "not-enough-data"),
            (CaseChange::Same, "same"),
            (CaseChange::Regressed, "regressed"),
            (CaseChange::Improved, "improved"),
            (
                CaseChange::ChangedNotCertain {
                    confirmed: Confirmation::Pending,
                },
                "changed-not-certain",
            ),
            (
                CaseChange::ChangedNotCertain {
                    confirmed: Confirmation::Done,
                },
                "changed-not-certain",
            ),
        ];
        for (change, word) in words {
            assert_eq!(change.wire_value(), word, "{change:?}");
        }
    }

    fn counts(passes: u32, tries: u32) -> CaseCounts {
        CaseCounts::try_new(passes, tries, 0).unwrap_or_else(|error| panic!("{error:?}: valid"))
    }

    #[test]
    fn wilson_matches_the_plan_s_worked_numbers() {
        let pct = |interval: Interval| (interval.low_pct(), interval.high_pct());
        assert_eq!(wilson(3, 3).map(pct), Some((44, 100)));
        assert_eq!(wilson(0, 3).map(pct), Some((0, 56)));
        assert_eq!(wilson(2, 3).map(pct), Some((21, 94)));
        assert_eq!(wilson(0, 0), None);
    }

    #[test]
    fn three_trials_never_call_a_regression() {
        let table = [
            (
                counts(3, 3),
                counts(0, 3),
                3,
                CaseChange::ChangedNotCertain {
                    confirmed: Confirmation::Pending,
                },
            ),
            (counts(3, 3), counts(3, 3), 3, CaseChange::Same),
            (counts(2, 3), counts(4, 6), 3, CaseChange::Same),
            (counts(8, 8), counts(0, 8), 3, CaseChange::Regressed),
            (counts(0, 8), counts(8, 8), 3, CaseChange::Improved),
            (
                counts(8, 8),
                counts(6, 8),
                3,
                CaseChange::ChangedNotCertain {
                    confirmed: Confirmation::Done,
                },
            ),
            (counts(0, 0), counts(1, 3), 3, CaseChange::NotEnoughData),
        ];
        for (old, new, initial, want) in table {
            assert_eq!(classify_case(old, new, initial), want, "{old:?} -> {new:?}");
        }
    }

    #[test]
    fn a_regression_case_passed_every_time() {
        assert!(is_regression_case(counts(3, 3)));
        assert!(!is_regression_case(counts(7, 8)));
        assert!(!is_regression_case(counts(0, 0)));
    }

    #[test]
    fn verdicts_follow_the_measures_and_the_cost() {
        use MeasureChange::{Better, Same, TooClose, Worse};
        let cheap = CostChange {
            score_delta: -3,
            band_drop: BandDrop::None,
            tokens_per_task_change_pct: -27,
            idle_change_pct: 0,
            idle_tokens_delta: -170,
        };
        let big_drop = CostChange {
            score_delta: -11,
            ..cheap
        };
        let dearer = CostChange {
            score_delta: 4,
            tokens_per_task_change_pct: 30,
            ..cheap
        };
        let table: [(&[MeasureChange], Option<CostChange>, ChangeVerdict); 10] = [
            (&[Same, Same], None, ChangeVerdict::Same),
            (&[], None, ChangeVerdict::Same),
            (&[Worse, Same], None, ChangeVerdict::Worse),
            // Worse in one measure outweighs better in the other.
            (&[Worse, Better], None, ChangeVerdict::Worse),
            (&[Better, TooClose], None, ChangeVerdict::Better),
            (&[Same, TooClose], None, ChangeVerdict::TooClose),
            (&[Worse], Some(cheap), ChangeVerdict::Tradeoff(cheap)),
            (&[Worse], Some(big_drop), ChangeVerdict::Worse),
            (&[Better], Some(dearer), ChangeVerdict::Tradeoff(dearer)),
            (&[Same], Some(cheap), ChangeVerdict::Same),
        ];
        for (measures, cost, want) in table {
            assert_eq!(verdict(measures, cost), want, "{measures:?} {cost:?}");
        }
    }

    #[test]
    fn the_sign_test_is_exact() {
        let table: [(u32, u32, f64); 8] = [
            (0, 0, 1.0),
            (6, 0, 0.031_25),
            (0, 6, 0.031_25),
            (5, 0, 0.0625),
            (8, 1, 0.039_062_5),
            (10, 2, 0.038_574_218_75),
            (5, 5, 1.0),
            (1, 0, 1.0),
        ];
        for (down, up, want) in table {
            let p = sign_test(down, up);
            assert!(
                (p - want).abs() < 1e-12,
                "{down} down {up} up: {p}, want {want}"
            );
        }
        // Hundreds of cases neither underflow nor overflow.
        assert!(sign_test(600, 400) < 1e-9);
        assert!((sign_test(500, 500) - 1.0).abs() < 1e-9);
    }

    /// `count` paired cases, each `baseline` against `head` as (passes, tries).
    fn pairs(count: usize, baseline: (u32, u32), head: (u32, u32)) -> Vec<PairedCase> {
        vec![
            PairedCase {
                baseline: counts(baseline.0, baseline.1),
                head: counts(head.0, head.1),
            };
            count
        ]
    }

    #[test]
    fn a_measure_is_decided_by_its_test_over_cases() {
        use MeasureChange::{Better, Same, TooClose, Worse};
        let join = |parts: &[Vec<PairedCase>]| parts.concat();
        let table: [(&str, Vec<PairedCase>, MeasureChange); 9] = [
            ("nothing moved", pairs(30, (3, 3), (3, 3)), Same),
            (
                "one flaky case in 30 can't decide it",
                join(&[pairs(29, (3, 3), (3, 3)), pairs(1, (3, 3), (0, 3))]),
                Same,
            ),
            ("six cases all down", pairs(6, (3, 3), (0, 3)), Worse),
            ("six cases all up", pairs(6, (0, 3), (3, 3)), Better),
            (
                "five cases can't reach significance",
                pairs(5, (3, 3), (0, 3)),
                TooClose,
            ),
            (
                "confirm trials could still make it worse",
                join(&[
                    pairs(6, (3, 3), (3, 3)),
                    pairs(5, (3, 3), (2, 3)),
                    pairs(1, (2, 3), (3, 3)),
                ]),
                TooClose,
            ),
            (
                "the same split, confirmed: nothing left to flip it",
                join(&[
                    pairs(6, (8, 8), (8, 8)),
                    pairs(5, (8, 8), (6, 8)),
                    pairs(1, (6, 8), (8, 8)),
                ]),
                Same,
            ),
            (
                "a case with no trials in one version isn't paired",
                join(&[pairs(6, (3, 3), (0, 3)), pairs(3, (0, 0), (3, 3))]),
                Worse,
            ),
            (
                "eight down and one up is still worse",
                join(&[pairs(8, (3, 3), (1, 3)), pairs(1, (1, 3), (3, 3))]),
                Worse,
            ),
        ];
        for (name, pairs, want) in table {
            assert_eq!(decide_measure(&pairs, 3), want, "{name}");
        }
    }

    #[test]
    fn confirm_trials_go_only_where_the_answer_can_still_flip() {
        let join = |parts: &[Vec<PairedCase>]| parts.concat();
        let table: [(&str, Vec<PairedCase>, bool); 6] = [
            ("nothing moved", pairs(10, (3, 3), (3, 3)), false),
            (
                "one moved case among ties can't make a difference",
                join(&[pairs(29, (3, 3), (3, 3)), pairs(1, (3, 3), (0, 3))]),
                false,
            ),
            (
                "five cases never reach significance",
                pairs(5, (3, 3), (0, 3)),
                false,
            ),
            (
                "five down and one up could become six down",
                join(&[pairs(5, (3, 3), (2, 3)), pairs(1, (2, 3), (3, 3))]),
                true,
            ),
            (
                "six down could fall back to too few",
                pairs(6, (3, 3), (2, 3)),
                true,
            ),
            ("six down, every case full", pairs(6, (8, 8), (0, 8)), false),
        ];
        for (name, pairs, want) in table {
            assert_eq!(can_still_flip(&pairs, 3), want, "{name}");
        }
        let open = pairs(1, (3, 3), (2, 3))[0];
        assert!(open.still_open(3));
        assert!(!pairs(1, (3, 3), (3, 3))[0].still_open(3));
        assert!(!pairs(1, (8, 8), (7, 8))[0].still_open(3));
    }

    #[test]
    fn results_compare_only_on_the_same_key() {
        let key = ComparisonKey {
            effort: None,
            harness: HarnessId::ClaudeCode,
            model: "claude-haiku-4-5".to_owned(),
            harness_version: "2.1.330".to_owned(),
        };
        assert_eq!(comparable(&key, &key), Ok(()));
        let other_model = ComparisonKey {
            model: "claude-sonnet-4-5".to_owned(),
            ..key.clone()
        };
        assert_eq!(
            comparable(&key, &other_model),
            Err(NotComparable::OtherModel)
        );
        let ran = RunOn {
            effort: None,
            harness_version: "2.1.330".to_owned(),
            model: Some("haiku".to_owned()),
        };
        let newer = RunOn {
            harness_version: "2.1.331".to_owned(),
            ..ran.clone()
        };
        let other = RunOn {
            model: Some("sonnet".to_owned()),
            ..ran.clone()
        };
        assert!(is_stale(&ran, &newer));
        assert!(is_stale(&ran, &other));
        assert!(!is_stale(&ran, &ran.clone()));
    }
}
