//! What agents' eval runs spend, against the user's budget (docs/mcp-agent-ux-plan.md, 5.4).
//!
//! Settings → Agents keeps a budget per run and per local day ([`AgentEvalBudget`]), in tokens
//! and, optionally, US dollars. Every agent-started run records its running totals in the
//! Library's spend ledger ([`record_spend`]); [`remaining_today`] is the day's budget less what
//! every agent spent that day; and [`check_budget`] decides whether a run's [`estimate`] fits
//! before it starts. A run that does not fit waits for the user (`approval_required` with a
//! `waiting_for_you` entry of kind `eval_budget`, [`OverBudget::waiting_for_you`]).
//!
//! # The estimate
//!
//! A run's cost is not known before it runs; the plan counts its first-pass trials
//! (`EvalRunPlan::first_pass_trials`, docs/evals-plan.md). The estimate multiplies that count by
//! the tokens one trial of this skill used on average in its earlier runs (input plus output, the
//! newest 200 trials that reported tokens, infrastructure failures left out), or by
//! [`FALLBACK_TOKENS_PER_TRIAL`] for a skill with no such trials. Trials that confirm a changed
//! case run after the first pass and are not in the estimate; the per-run dollar cap and the
//! ledger still count them.
//!
//! Days are the user's local calendar days, so the budget refills at local midnight. Every
//! function takes `now`, so tests cross a day boundary without waiting.

use chrono::{DateTime, TimeZone};
use domain::eval_run::EvalRunId;
use domain::identifiers::ResourceId;
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_records::{AgentEvalSpend, AgentEvalSpendEntry};
use engine::operation::Actor;

use crate::evals::{EvalError, execute, unexpected};
use crate::library::LibraryRuntime;
use crate::preferences::{AgentEvalBudget, SpendLimit};

/// Tokens one trial is assumed to use when the skill has no earlier trial that reported tokens.
///
/// That is a short harness session that reads a skill and answers one prompt, with its system prompt and
/// tool definitions. Deliberately high, so a first run errs towards asking the user.
pub const FALLBACK_TOKENS_PER_TRIAL: u64 = 30_000;

/// Micro-dollars in one cent.
const MICROS_PER_CENT: u64 = 10_000;

/// The local calendar day of `now`, `YYYY-MM-DD`: the key of the spend ledger.
#[must_use]
pub fn spend_day<Tz: TimeZone>(now: &DateTime<Tz>) -> String {
    now.date_naive().format("%Y-%m-%d").to_string()
}

/// What is left of a limit: tokens, and micro-dollars when the limit has a dollar part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendLeft {
    pub tokens: u64,
    /// `None` when the limit has no dollar part.
    pub usd_micros: Option<u64>,
}

/// `limit` less `spent`, never below zero. Dollars no harness reported count as nothing spent.
#[must_use]
pub fn remaining(limit: SpendLimit, spent: AgentEvalSpend) -> SpendLeft {
    SpendLeft {
        tokens: limit.tokens.saturating_sub(spent.tokens),
        usd_micros: limit.usd_cents.map(|cents| {
            cents
                .saturating_mul(MICROS_PER_CENT)
                .saturating_sub(spent.usd_micros.unwrap_or(0))
        }),
    }
}

/// What every agent-started run spent on `now`'s local day.
///
/// # Errors
///
/// Returns [`EvalError::Library`] when the ledger cannot be read.
pub fn spent_today<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    now: &DateTime<Tz>,
) -> Result<AgentEvalSpend, EvalError> {
    let day = spend_day(now);
    match execute(runtime, |generation| LibraryCommand::ReadAgentEvalSpend {
        generation,
        day,
    })? {
        CommandResult::AgentEvalSpend { spent } => Ok(spent),
        _ => Err(unexpected("a spend read")),
    }
}

/// The day's budget less what every agent-started run spent on `now`'s local day.
///
/// # Errors
///
/// Returns [`EvalError::Library`] when the ledger cannot be read.
pub fn remaining_today<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    budget: &AgentEvalBudget,
    now: &DateTime<Tz>,
) -> Result<SpendLeft, EvalError> {
    spent_today(runtime, now).map(|spent| remaining(budget.per_day, spent))
}

/// Records what `actor`'s run `run_id` has spent so far on `now`'s local day, replacing what it
/// recorded before that day.
///
/// # Errors
///
/// Returns [`EvalError::Library`] when the actor is not an agent or the ledger refuses the
/// entry.
pub fn record_spend<Tz: TimeZone>(
    runtime: &LibraryRuntime,
    actor: &Actor,
    run_id: &EvalRunId,
    spent: AgentEvalSpend,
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

/// What a run is expected to spend (see the module docs).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpendEstimate {
    /// The plan's first-pass trials.
    pub trials: usize,
    pub tokens_per_trial: u64,
    /// Whether `tokens_per_trial` came from the skill's earlier runs rather than
    /// [`FALLBACK_TOKENS_PER_TRIAL`].
    pub from_earlier_runs: bool,
}

impl SpendEstimate {
    /// `trials` trials at `tokens_per_trial` (or the fallback when `None`).
    #[must_use]
    pub fn new(trials: usize, tokens_per_trial: Option<u64>) -> Self {
        Self {
            trials,
            tokens_per_trial: tokens_per_trial.unwrap_or(FALLBACK_TOKENS_PER_TRIAL),
            from_earlier_runs: tokens_per_trial.is_some(),
        }
    }

    /// The estimated tokens of the whole run.
    #[must_use]
    pub fn tokens(&self) -> u64 {
        u64::try_from(self.trials)
            .unwrap_or(u64::MAX)
            .saturating_mul(self.tokens_per_trial)
    }
}

/// Estimates a run of `trials` first-pass trials of `resource_id` from its earlier runs.
///
/// # Errors
///
/// Returns [`EvalError::Library`] when the skill's trials cannot be read.
pub fn estimate(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    trials: usize,
) -> Result<SpendEstimate, EvalError> {
    match execute(runtime, |generation| {
        LibraryCommand::ReadEvalTokensPerTrial {
            generation,
            resource_id: resource_id.clone(),
        }
    })? {
        CommandResult::EvalTokensPerTrial { tokens } => Ok(SpendEstimate::new(trials, tokens)),
        _ => Err(unexpected("a token estimate")),
    }
}

/// Which limit a run would go over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BudgetLimit {
    PerRun,
    PerDay,
}

impl BudgetLimit {
    /// The wire spelling: `per_run` or `per_day`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PerRun => "per_run",
            Self::PerDay => "per_day",
        }
    }
}

/// A run that does not fit the budget, and what is left today.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OverBudget {
    pub limit: BudgetLimit,
    pub estimate: SpendEstimate,
    pub remaining_today: SpendLeft,
}

impl OverBudget {
    /// What the refusal says to the agent.
    #[must_use]
    pub fn message(&self) -> String {
        let estimate = self.estimate.tokens();
        match self.limit {
            BudgetLimit::PerRun => format!(
                "this run is estimated at {estimate} tokens, over the user's budget per run; \
                 run fewer cases or trials, or ask the user to raise the budget in Kitling → \
                 Settings → Agents"
            ),
            BudgetLimit::PerDay => format!(
                "this run is estimated at {estimate} tokens and {} are left of today's eval \
                 budget; the user can allow it in Kitling",
                self.remaining_today.tokens
            ),
        }
    }

    /// The `waiting_for_you` entry the refusal carries, of kind `eval_budget`.
    #[must_use]
    pub fn waiting_for_you(&self) -> protocol::response::WaitingDto {
        protocol::response::WaitingDto::EvalBudget {
            limit: self.limit.as_str().to_owned(),
            estimate_tokens: self.estimate.tokens(),
            estimate_trials: self.estimate.trials,
            remaining_tokens: self.remaining_today.tokens,
            message: self.message(),
            url: domain::approval_link::ApprovalLink::EvalBudget.url(),
            remaining_usd: self.remaining_today.usd_micros.map(usd_text),
        }
    }
}

/// Whether a run estimated at `estimate` fits: within the budget per run, within the tokens left
/// today, and with dollars left today when the day has a dollar limit.
///
/// # Errors
///
/// Returns [`OverBudget`] naming the limit the run would go over.
pub fn check_budget(
    budget: &AgentEvalBudget,
    remaining_today: SpendLeft,
    estimate: &SpendEstimate,
) -> Result<(), OverBudget> {
    let tokens = estimate.tokens();
    let limit = if tokens > budget.per_run.tokens {
        Some(BudgetLimit::PerRun)
    } else if tokens > remaining_today.tokens || remaining_today.usd_micros == Some(0) {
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

/// Micro-dollars as dollars and cents, rounded down to the cent: `"4.20"`.
#[must_use]
pub fn usd_text(micros: u64) -> String {
    let cents = micros / MICROS_PER_CENT;
    format!("{}.{:02}", cents / 100, cents % 100)
}

#[cfg(test)]
mod tests;
