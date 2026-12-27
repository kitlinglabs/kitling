//! The spend ledger against a real Library, with an injected clock, and the budget check.

use std::sync::Arc;

use chrono::FixedOffset;
use harnesses::configuration::HarnessConfiguration;
use tempfile::TempDir;

use super::*;
use crate::test_support::{TestResult, test_library};

fn library() -> TestResult<(TempDir, Arc<LibraryRuntime>)> {
    let (library, runtime) = test_library(HarnessConfiguration::default(), &[])?;
    Ok((library.folder, Arc::new(runtime)))
}

fn run_id(value: &str) -> TestResult<EvalRunId> {
    Ok(EvalRunId::try_new(value)?)
}

const BUDGET: AgentEvalBudget = AgentEvalBudget {
    per_run: SpendLimit {
        tokens: 100_000,
        usd_cents: None,
    },
    per_day: SpendLimit {
        tokens: 250_000,
        usd_cents: Some(500),
    },
};

#[test]
fn remaining_today_refills_at_local_midnight() -> TestResult {
    let (_folder, runtime) = library()?;
    let sydney = FixedOffset::east_opt(10 * 3600).ok_or("offset")?;
    let late = sydney
        .with_ymd_and_hms(2026, 11, 23, 23, 58, 0)
        .single()
        .ok_or("time")?;
    let after_midnight = sydney
        .with_ymd_and_hms(2026, 11, 24, 0, 1, 0)
        .single()
        .ok_or("time")?;
    assert_eq!(
        late.with_timezone(&chrono::Utc).date_naive(),
        after_midnight.with_timezone(&chrono::Utc).date_naive(),
        "both moments are on one UTC day"
    );
    assert_eq!(
        remaining_today(&runtime, &BUDGET, &late)?,
        SpendLeft {
            tokens: 250_000,
            usd_micros: Some(5_000_000)
        }
    );

    let agent = Actor::agent("claude-code")?;
    let other = Actor::agent("codex")?;
    record_spend(
        &runtime,
        &agent,
        &run_id("run-1")?,
        EvalSpend {
            tokens: 40_000,
            usd_micros: None,
        },
        &late,
    )?;
    record_spend(
        &runtime,
        &agent,
        &run_id("run-1")?,
        EvalSpend {
            tokens: 90_000,
            usd_micros: Some(1_250_000),
        },
        &late,
    )?;
    record_spend(
        &runtime,
        &other,
        &run_id("run-2")?,
        EvalSpend {
            tokens: 10_000,
            usd_micros: None,
        },
        &late,
    )?;
    assert_eq!(
        remaining_today(&runtime, &BUDGET, &late)?,
        SpendLeft {
            tokens: 150_000,
            usd_micros: Some(3_750_000)
        },
        "a run's running total replaces its earlier one, not adds to it"
    );
    assert_eq!(
        remaining_today(&runtime, &BUDGET, &after_midnight)?,
        SpendLeft {
            tokens: 250_000,
            usd_micros: Some(5_000_000)
        }
    );
    Ok(())
}

#[test]
fn runs_recording_at_once_each_keep_their_last_total_and_all_count() -> TestResult {
    let (_folder, runtime) = library()?;
    let now = chrono::Utc
        .with_ymd_and_hms(2026, 11, 23, 12, 0, 0)
        .single()
        .ok_or("time")?;
    let agent = Actor::agent("claude-code")?;
    let runs = ["run-1", "run-2", "run-3", "run-4"]
        .map(run_id)
        .into_iter()
        .collect::<TestResult<Vec<_>>>()?;
    let together = std::sync::Barrier::new(runs.len());
    let recorded = std::thread::scope(|scope| {
        let threads = runs
            .iter()
            .map(|run| {
                scope.spawn(|| {
                    together.wait();
                    (1..=10).try_for_each(|total| {
                        let spent = EvalSpend {
                            tokens: total * 1_000,
                            usd_micros: Some(total),
                        };
                        record_spend(&runtime, &agent, run, spent, &now)
                    })
                })
            })
            .collect::<Vec<_>>();
        threads
            .into_iter()
            .map(std::thread::ScopedJoinHandle::join)
            .collect::<Vec<_>>()
    });
    for run in recorded {
        run.map_err(|_| "a run panicked")??;
    }
    assert_eq!(
        spent_today(&runtime, &now)?,
        EvalSpend {
            tokens: 40_000,
            usd_micros: Some(40),
        }
    );
    Ok(())
}

#[test]
fn spend_is_recorded_only_for_agents() -> TestResult {
    let (_folder, runtime) = library()?;
    let now = chrono::Utc
        .with_ymd_and_hms(2026, 11, 23, 12, 0, 0)
        .single()
        .ok_or("time")?;
    let recorded = record_spend(
        &runtime,
        &Actor::cli("terminal")?,
        &run_id("run-1")?,
        EvalSpend {
            tokens: 1,
            usd_micros: None,
        },
        &now,
    );
    assert!(
        matches!(recorded, Err(EvalError::Library(_))),
        "{recorded:?}"
    );
    assert_eq!(spent_today(&runtime, &now)?, EvalSpend::default());
    Ok(())
}

#[test]
fn a_skill_without_earlier_runs_is_estimated_at_the_fallback() -> TestResult {
    use domain::eval_suite::{CaseId, TrialKind};
    use domain::harness::HarnessId;
    use engine::eval_estimate::{CaseShape, RunArms, WithoutSkill};
    let (_folder, runtime) = library()?;
    let cases = (0..12)
        .map(|index| {
            Ok(CaseShape {
                id: CaseId::try_new(format!("case-{index}"))?,
                kind: TrialKind::ShouldLoad,
                judge_calls: 0,
            })
        })
        .collect::<Result<Vec<_>, domain::errors::ValidationError>>()?;
    let work = PlannedWork::new(
        &[(HarnessId::ClaudeCode, Some("haiku".to_owned()))],
        RunArms {
            versions: 1,
            without_skill: WithoutSkill::Skipped,
        },
        &cases,
        engine::eval_run::RunDepth::QuickCheck,
    );
    let estimate = SpendEstimate::of(&estimate(
        &runtime,
        &ResourceId::try_new("never-run")?,
        &work,
        engine::eval_estimate::Parallelism::ONE_PER_HARNESS,
    )?);
    assert_eq!(estimate, SpendEstimate::at_fallback(12));
    assert_eq!(estimate.tokens, 12 * FALLBACK_TOKENS_PER_TRIAL);
    assert_eq!(estimate.tokens_per_trial(), FALLBACK_TOKENS_PER_TRIAL);
    Ok(())
}

#[test]
fn remaining_never_goes_below_zero() {
    let spent = EvalSpend {
        tokens: 300_000,
        usd_micros: Some(9_000_000),
    };
    assert_eq!(
        remaining(BUDGET.per_day, spent),
        SpendLeft {
            tokens: 0,
            usd_micros: Some(0)
        }
    );
    assert_eq!(
        remaining(BUDGET.per_run, spent),
        SpendLeft {
            tokens: 0,
            usd_micros: None
        },
        "a limit without dollars has no dollars left to report"
    );
}

#[test]
fn the_budget_check_names_the_limit_a_run_goes_over() {
    let left = |tokens, usd_micros| SpendLeft { tokens, usd_micros };
    let at = |trials: usize| SpendEstimate {
        trials,
        tokens: 10_000 * u64::try_from(trials).unwrap_or(u64::MAX),
        from_earlier_runs: true,
    };
    let cases = [
        (
            "fits the run and the day",
            at(10),
            left(250_000, Some(MICROS_PER_CENT)),
            None,
        ),
        (
            "exactly the budget per run and exactly what's left today still fit",
            at(10),
            left(100_000, None),
            None,
        ),
        (
            "over the budget per run, whatever is left today",
            at(11),
            left(250_000, None),
            Some(BudgetLimit::PerRun),
        ),
        (
            "within the run's budget, over what's left today",
            at(5),
            left(49_999, None),
            Some(BudgetLimit::PerDay),
        ),
        (
            "tokens left, but today's dollars are spent",
            at(1),
            left(250_000, Some(MICROS_PER_CENT - 1)),
            Some(BudgetLimit::PerDay),
        ),
    ];
    for (case, estimate, remaining_today, expected) in cases {
        let checked = check_budget(&BUDGET, remaining_today, &estimate);
        assert_eq!(
            checked.err().map(|over| over.limit),
            expected,
            "{case}: {estimate:?} with {remaining_today:?} left"
        );
    }
}

proptest::proptest! {
    #[test]
    fn a_larger_estimate_is_never_allowed_where_a_smaller_one_is_refused(
        per_run in 0..1_000_u64,
        left in 0..1_000_u64,
        usd_left in proptest::option::of(0..2 * MICROS_PER_CENT),
        smaller in 0..1_500_u64,
        more in 0..1_500_u64,
    ) {
        let budget = AgentEvalBudget {
            per_run: SpendLimit { tokens: per_run, usd_cents: None },
            ..BUDGET
        };
        let allowed = |tokens: u64| {
            let estimate = SpendEstimate { trials: 1, tokens, from_earlier_runs: false };
            check_budget(&budget, SpendLeft { tokens: left, usd_micros: usd_left }, &estimate)
                .is_ok()
        };
        proptest::prop_assert!(allowed(smaller) || !allowed(smaller + more));
        proptest::prop_assert_eq!(
            allowed(smaller),
            smaller <= per_run.min(left) && usd_left.is_none_or(|left| left >= MICROS_PER_CENT)
        );
    }
}

#[test]
fn an_over_budget_run_waits_for_the_user() {
    let estimate = SpendEstimate::at_fallback(3);
    let over = check_budget(
        &BUDGET,
        SpendLeft {
            tokens: 20_000,
            usd_micros: Some(1_234_567),
        },
        &estimate,
    );
    let Err(over) = over else {
        panic!("3 trials at the fallback do not fit 20,000 tokens: {over:?}");
    };
    assert_eq!(
        serde_json::to_value(over.waiting_for_you()).ok(),
        Some(serde_json::json!({
            "kind": "eval_budget",
            "limit": "per_day",
            "estimate_tokens": 90_000,
            "estimate_trials": 3,
            "remaining_tokens": 20_000,
            "remaining_usd": "1.23",
            "message": "this run is estimated at 90000 tokens and 20000 are left of today's \
                        eval budget; the user can allow it in Kitling",
            "url": "kitling://approval/eval-budget",
        }))
    );
}
