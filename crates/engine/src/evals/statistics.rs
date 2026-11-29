//! Wilson intervals, per-case regression classification and the one verdict of a comparison
//! (docs/evals-plan.md, Statistics).
//!
//! Regressions are judged case by case with intervals, never by averages: a case regressed only
//! when its 95% Wilson intervals for the old and new Revision don't overlap. With three trials
//! they always overlap, so a case whose count moved is confirmed with [`CONFIRM_TRIALS`] more.

use domain::eval_result::CaseCounts;
use domain::harness::HarnessId;

/// Trials added to both arms of a case whose count changed.
pub const CONFIRM_TRIALS: u32 = 5;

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

/// Decides the verdict from per-case changes and cost.
///
/// A real regression with a small score drop (at most [`TRADEOFF_MAX_SCORE_DROP`], at most one
/// band) and a large saving ([`TRADEOFF_MIN_SAVING_PCT`] of tokens per task or idle cost) is a
/// Tradeoff, and so is the mirror case. A Tradeoff never hides a failure: callers still list the
/// cases that got worse.
#[must_use]
pub fn verdict(changes: &[CaseChange], cost: Option<CostChange>) -> ChangeVerdict {
    let regressed = changes.contains(&CaseChange::Regressed);
    let improved = changes.contains(&CaseChange::Improved);
    let uncertain = changes
        .iter()
        .any(|change| matches!(change, CaseChange::ChangedNotCertain { .. }));
    let tradeoff = ChangeVerdict::Tradeoff;
    match (regressed, improved) {
        (true, true) => cost.map_or(ChangeVerdict::TooClose, tradeoff),
        (true, false) => match cost {
            Some(cost)
                if cost.score_delta >= -TRADEOFF_MAX_SCORE_DROP
                    && cost.band_drop != BandDrop::More
                    && (cost.tokens_per_task_change_pct <= -TRADEOFF_MIN_SAVING_PCT
                        || cost.idle_change_pct <= -TRADEOFF_MIN_SAVING_PCT) =>
            {
                tradeoff(cost)
            }
            _ => ChangeVerdict::Worse,
        },
        (false, true) => match cost {
            Some(cost)
                if cost.tokens_per_task_change_pct >= TRADEOFF_MIN_SAVING_PCT
                    || cost.idle_change_pct >= TRADEOFF_MIN_SAVING_PCT =>
            {
                tradeoff(cost)
            }
            _ => ChangeVerdict::Better,
        },
        (false, false) if uncertain => ChangeVerdict::TooClose,
        (false, false) => ChangeVerdict::Same,
    }
}

/// The comparison key of a result: two results compare only when all three agree. Each cell
/// already ran the current case ([`domain::eval_suite::EvalCase::digest`]), so the suite as a
/// whole is not part of it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ComparisonKey {
    pub harness: HarnessId,
    /// The model the trials ran on (reported by the harness, else the one asked for).
    pub model: String,
    pub harness_version: String,
}

/// Why two results can't be compared, so the page can say so instead of showing a difference.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotComparable {
    OtherModel,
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
    } else if old.harness_version != new.harness_version {
        Err(NotComparable::OtherHarnessVersion)
    } else {
        Ok(())
    }
}

/// What one harness runs on: its version and the model asked for (`None`: its own default).
/// Results are reused only on what a run runs on now, and a result on anything else is stale.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct RunOn {
    pub harness_version: String,
    pub model: Option<String>,
}

/// A result is stale when the harness version or the model asked for has changed since it
/// ran (`ran`) to what a run runs on now (`now`).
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
    fn verdicts_follow_the_cases_and_the_cost() {
        let cheap = CostChange {
            score_delta: -3,
            band_drop: BandDrop::None,
            tokens_per_task_change_pct: -27,
            idle_change_pct: 0,
            idle_tokens_delta: -170,
        };
        assert_eq!(verdict(&[CaseChange::Same], None), ChangeVerdict::Same);
        assert_eq!(
            verdict(&[CaseChange::Regressed], None),
            ChangeVerdict::Worse
        );
        assert_eq!(
            verdict(&[CaseChange::Improved, CaseChange::Same], None),
            ChangeVerdict::Better
        );
        assert_eq!(
            verdict(
                &[CaseChange::ChangedNotCertain {
                    confirmed: Confirmation::Done
                }],
                None
            ),
            ChangeVerdict::TooClose
        );
        assert_eq!(
            verdict(&[CaseChange::Regressed], Some(cheap)),
            ChangeVerdict::Tradeoff(cheap)
        );
        let big_drop = CostChange {
            score_delta: -11,
            ..cheap
        };
        assert_eq!(
            verdict(&[CaseChange::Regressed], Some(big_drop)),
            ChangeVerdict::Worse
        );
    }

    #[test]
    fn results_compare_only_on_the_same_key() {
        let key = ComparisonKey {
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
