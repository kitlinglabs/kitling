//! The spend ledger against a real Library, with an injected clock, and the budget check.

use std::sync::Arc;

use chrono::FixedOffset;
use harnesses::{configuration::HarnessConfiguration, inventory::HarnessEnvironment};
use storage::library_location::resolve_library_location;
use tempfile::TempDir;

use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn library() -> TestResult<(TempDir, Arc<LibraryRuntime>)> {
    let folder = TempDir::new()?;
    let root = folder.path().join("library");
    let home = folder.path().join("home");
    std::fs::create_dir_all(&root)?;
    std::fs::create_dir_all(&home)?;
    let runtime = LibraryRuntime::open(
        resolve_library_location(&root)?,
        HarnessConfiguration::default(),
        HarnessEnvironment::for_home(&home),
    )?;
    Ok((folder, Arc::new(runtime)))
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

/// Spend late on one local day counts against that day only: a minute past local midnight the
/// whole budget is back, even though it is still the same day in UTC.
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
        AgentEvalSpend {
            tokens: 40_000,
            usd_micros: None,
        },
        &late,
    )?;
    // The same run reports its running total: it replaces the first, not adds to it.
    record_spend(
        &runtime,
        &agent,
        &run_id("run-1")?,
        AgentEvalSpend {
            tokens: 90_000,
            usd_micros: Some(1_250_000),
        },
        &late,
    )?;
    record_spend(
        &runtime,
        &other,
        &run_id("run-2")?,
        AgentEvalSpend {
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
        }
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

/// Only an agent's run is counted against the agents' budget.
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
        AgentEvalSpend {
            tokens: 1,
            usd_micros: None,
        },
        &now,
    );
    assert!(
        matches!(recorded, Err(EvalError::Library(_))),
        "{recorded:?}"
    );
    assert_eq!(spent_today(&runtime, &now)?, AgentEvalSpend::default());
    Ok(())
}

/// A skill with no earlier trials is estimated at the documented fallback per trial.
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

/// Spending more than a limit leaves nothing, never wraps; a limit without dollars has no
/// dollars left to report.
#[test]
fn remaining_never_goes_below_zero() {
    let spent = AgentEvalSpend {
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
        }
    );
}

/// Each way a run can fit or not fit the budget.
#[test]
fn the_budget_check_names_the_limit_a_run_goes_over() {
    let left = |tokens, usd_micros| SpendLeft { tokens, usd_micros };
    let at = |trials: usize| SpendEstimate {
        trials,
        tokens: 10_000 * u64::try_from(trials).unwrap_or(u64::MAX),
        from_earlier_runs: true,
    };
    let cases = [
        // Fits the run and the day.
        (at(10), left(250_000, Some(1)), None),
        // Exactly the budget per run and exactly what's left today still fit.
        (at(10), left(100_000, None), None),
        // Over the budget per run, whatever is left today.
        (at(11), left(250_000, None), Some(BudgetLimit::PerRun)),
        // Within the run's budget, over what's left today.
        (at(5), left(49_999, None), Some(BudgetLimit::PerDay)),
        // Tokens left, but today's dollars are spent.
        (at(1), left(250_000, Some(0)), Some(BudgetLimit::PerDay)),
    ];
    for (estimate, remaining_today, expected) in cases {
        let checked = check_budget(&BUDGET, remaining_today, &estimate);
        assert_eq!(
            checked.err().map(|over| over.limit),
            expected,
            "{estimate:?} with {remaining_today:?} left"
        );
    }
}

/// A run over the budget waits for the user with an `eval_budget` entry that says what it needs
/// and what is left.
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
