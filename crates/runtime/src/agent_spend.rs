//! What agents' eval runs spend, against the user's budget.
//!
//! Settings → Agents keeps a budget per run and per local day ([`AgentEvalBudget`]), in tokens
//! and, optionally, US dollars. Every agent-started run records its running totals, judges
//! included, in the Library's spend ledger as each trial ends ([`record_spend`]), so a run a
//! quit cuts short still counts; [`remaining_today`] is the day's budget less what
//! every agent spent that day; and [`check_budget`] decides whether a run's [`estimate`] fits
//! before it starts. A run that does not fit waits for the user (`approval_required` with a
//! `waiting_for_you` entry of kind `eval_budget`, [`OverBudget::waiting_for_you`]).
//!
//! # The estimate
//!
//! A run's cost is not known before it runs. The plan counts its first pass per harness, model
//! and kind of trial with its judge calls (`EvalRunPlan::work`), and the engine's run estimate
//! (`engine::eval_estimate::estimate`) turns
//! that into tokens from the skill's measured trials, else the Library's, else
//! [`FALLBACK_TOKENS_PER_TRIAL`] per trial and judge call (deliberately high, so an unmeasured
//! run errs towards asking the user). The budget takes the estimate's own figure, before an
//! unmeasured part widens it to a range. Trials that confirm a changed case
//! run after the first pass and are not in the estimate; the per-run dollar cap and the ledger
//! still count them.
//!
//! # Dollars
//!
//! Dollars are what harnesses say their work cost (Claude Code and Pi do), so nothing estimates
//! them: a run stops once it has spent its budget per run or what was left of the day
//! (`EvalRunRequest::run_budget_usd_micros`), and no run starts on a day with none left. A
//! harness that says nothing is limited by tokens alone.
//!
//! Days are the user's local calendar days, so the budget refills at local midnight. Every
//! function takes `now`, so tests cross a day boundary without waiting.

use chrono::{DateTime, TimeZone};
use domain::eval_run::EvalRunId;
use domain::identifiers::ResourceId;
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_estimate::{
    FALLBACK_TOKENS_PER_TRIAL, Measured, Parallelism, PlannedWork, RunEstimate,
    estimate as run_estimate,
};
use engine::eval_records::{AgentEvalSpendEntry, EvalSpend, MICROS_PER_CENT, usd_text};
use engine::operation::Actor;

use crate::evals::overview::read_trial_stats;
use crate::evals::{EvalError, execute, unexpected};
use crate::library::LibraryRuntime;
use crate::preferences::{AgentEvalBudget, SpendLimit};

#[must_use]
pub fn spend_day<Tz: TimeZone>(now: &DateTime<Tz>) -> String {
    now.date_naive().format("%Y-%m-%d").to_string()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendLeft {
    pub tokens: u64,
    pub usd_micros: Option<u64>,
}

impl SpendLeft {
    /// Whether a dollar limit has less than a cent left.
    #[must_use]
    pub fn out_of_dollars(self) -> bool {
        self.usd_micros.is_some_and(|left| left < MICROS_PER_CENT)
    }
}

/// `limit` less `spent`, never below zero. Dollars no harness reported count as nothing spent.
#[must_use]
pub fn remaining(limit: SpendLimit, spent: EvalSpend) -> SpendLeft {
    SpendLeft {
        tokens: limit.tokens.saturating_sub(spent.tokens),
        usd_micros: limit.usd_cents.map(|cents| {
            cents
                .saturating_mul(MICROS_PER_CENT)
                .saturating_sub(spent.usd_micros.unwrap_or(0))
        }),
    }
}

pub fn spent_today<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    now: &DateTime<Tz>,
) -> Result<EvalSpend, EvalError> {
    let day = spend_day(now);
    match execute(runtime, |generation| LibraryCommand::ReadAgentEvalSpend {
        generation,
        day,
    })? {
        CommandResult::AgentEvalSpend { spent } => Ok(spent),
        _ => Err(unexpected("a spend read")),
    }
}

pub fn remaining_today<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    budget: &AgentEvalBudget,
    now: &DateTime<Tz>,
) -> Result<SpendLeft, EvalError> {
    spent_today(runtime, now).map(|spent| remaining(budget.per_day, spent))
}

pub fn record_spend<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    actor: &Actor,
    run_id: &EvalRunId,
    spent: EvalSpend,
    now: &DateTime<Tz>,
) -> Result<(), EvalError> {
    let entry = AgentEvalSpendEntry {
        day: spend_day(now),
        actor: actor.as_str().to_owned(),
        run_id: run_id.clone(),
        spent,
        recorded_at_ms: now.timestamp_millis(),
    };
    match execute(runtime, |generation| LibraryCommand::RecordAgentEvalSpend {
        generation,
        entry,
    })? {
        CommandResult::AgentEvalSpendRecorded {} => Ok(()),
        _ => Err(unexpected("a spend record")),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendEstimate {
    pub trials: usize,
    pub tokens: u64,
    /// Whether any of it came from measured trials rather than [`FALLBACK_TOKENS_PER_TRIAL`].
    pub from_earlier_runs: bool,
}

impl SpendEstimate {
    #[must_use]
    pub fn of(estimate: &RunEstimate) -> Self {
        Self {
            trials: usize::try_from(estimate.trials).unwrap_or(usize::MAX),
            tokens: estimate.tokens.low,
            from_earlier_runs: estimate.measured != Measured::None,
        }
    }

    #[must_use]
    pub fn at_fallback(trials: usize) -> Self {
        Self {
            trials,
            tokens: u64::try_from(trials)
                .unwrap_or(u64::MAX)
                .saturating_mul(FALLBACK_TOKENS_PER_TRIAL),
            from_earlier_runs: false,
        }
    }

    #[must_use]
    pub fn tokens_per_trial(&self) -> u64 {
        match u64::try_from(self.trials) {
            Ok(0) | Err(_) => 0,
            Ok(trials) => self.tokens.div_ceil(trials),
        }
    }
}

pub fn estimate(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    work: &PlannedWork,
    parallelism: Parallelism,
) -> Result<RunEstimate, EvalError> {
    let stats = read_trial_stats(runtime)?;
    Ok(run_estimate(work, &stats, resource_id, parallelism))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetLimit {
    PerRun,
    PerDay,
}

impl BudgetLimit {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PerRun => "per_run",
            Self::PerDay => "per_day",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverBudget {
    pub limit: BudgetLimit,
    pub estimate: SpendEstimate,
    pub remaining_today: SpendLeft,
}

impl OverBudget {
    #[must_use]
    pub fn message(&self) -> String {
        let estimate = self.estimate.tokens;
        match self.limit {
            BudgetLimit::PerRun => format!(
                "this run is estimated at {estimate} tokens, over the user's budget per run; \
                 run fewer cases or trials, or ask the user to raise the budget in Kitling → \
                 Settings → Agents"
            ),
            BudgetLimit::PerDay if self.remaining_today.out_of_dollars() => {
                "agents have spent today's eval dollars; the user can raise the budget in \
                 Kitling → Settings → Agents"
                    .to_owned()
            }
            BudgetLimit::PerDay => format!(
                "this run is estimated at {estimate} tokens and {} are left of today's eval \
                 budget; the user can allow it in Kitling",
                self.remaining_today.tokens
            ),
        }
    }

    #[must_use]
    pub fn waiting_for_you(&self) -> protocol::response::WaitingDto {
        protocol::response::WaitingDto::EvalBudget {
            limit: self.limit.as_str().to_owned(),
            estimate_tokens: self.estimate.tokens,
            estimate_trials: self.estimate.trials,
            remaining_tokens: self.remaining_today.tokens,
            message: self.message(),
            url: domain::approval_link::ApprovalLink::EvalBudget.url(),
            remaining_usd: self.remaining_today.usd_micros.map(usd_text),
        }
    }
}

pub fn check_budget(
    budget: &AgentEvalBudget,
    remaining_today: SpendLeft,
    estimate: &SpendEstimate,
) -> Result<(), OverBudget> {
    let tokens = estimate.tokens;
    let limit = if tokens > budget.per_run.tokens {
        Some(BudgetLimit::PerRun)
    } else if tokens > remaining_today.tokens || remaining_today.out_of_dollars() {
        Some(BudgetLimit::PerDay)
    } else {
        None
    };
    limit.map_or(Ok(()), |limit| {
        Err(OverBudget {
            limit,
            estimate: *estimate,
            remaining_today,
        })
    })
}

#[cfg(test)]
mod tests;
