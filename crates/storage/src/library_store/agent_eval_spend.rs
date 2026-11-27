//! What agent-started eval runs spent, per local day (docs/mcp-agent-ux-plan.md, 5.4): a
//! machine-local ledger outside authority, read against the user's daily budget, and the
//! tokens per trial a skill's earlier runs used, which turn a trial count into an estimate.
//!
//! The ledger is not an eval result: clearing results keeps it, so clearing never refills the
//! day's budget.

use domain::identifiers::ResourceId;
use engine::eval_records::{AgentEvalSpend, AgentEvalSpendEntry};
use rusqlite::params;

use super::{LibraryError, LibraryStore, sqlite_error};

/// How many of a skill's newest trials the per-trial estimate averages.
const TOKEN_ESTIMATE_TRIALS: i64 = 200;

fn stored(value: u64, what: &str) -> Result<i64, LibraryError> {
    i64::try_from(value).map_err(|_| LibraryError::Invalid(format!("{what} is too large to store")))
}

fn read(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl LibraryStore {
    /// Records `entry`, replacing what the same (day, actor, run) recorded before.
    ///
    /// # Errors
    ///
    /// Returns invalid for a day that is not `YYYY-MM-DD`, an actor that is not an agent, or a
    /// value too large to store, or a storage error.
    pub fn record_agent_eval_spend(
        &mut self,
        entry: &AgentEvalSpendEntry,
    ) -> Result<(), LibraryError> {
        if chrono::NaiveDate::parse_from_str(&entry.day, "%Y-%m-%d").is_err()
            || entry.day.len() != 10
        {
            return Err(LibraryError::Invalid(format!(
                "an eval spend day is YYYY-MM-DD, not {:?}",
                entry.day
            )));
        }
        let by_an_agent = engine::operation::Actor::parse(&entry.actor)
            .is_ok_and(|actor| actor.kind() == engine::operation::ActorKind::Agent);
        if !by_an_agent {
            return Err(LibraryError::Invalid(
                "only agent-started eval runs are counted against the budget".to_owned(),
            ));
        }
        let tokens = stored(entry.spent.tokens, "an eval spend's tokens")?;
        let usd_micros = entry
            .spent
            .usd_micros
            .map(|usd| stored(usd, "an eval spend's cost"))
            .transpose()?;
        self.connection
            .execute(
                "INSERT INTO agent_eval_spend
                     (day, actor, run_id, tokens, usd_micros, recorded_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(day, actor, run_id) DO UPDATE SET tokens = excluded.tokens,
                     usd_micros = excluded.usd_micros, recorded_at_ms = excluded.recorded_at_ms",
                params![
                    entry.day,
                    entry.actor,
                    entry.run_id.as_str(),
                    tokens,
                    usd_micros,
                    entry.recorded_at_ms.max(0)
                ],
            )
            .map(|_| ())
            .map_err(|source| sqlite_error("record agent eval spend", source))
    }

    /// What every agent-started run spent on `day`: tokens summed, and dollars summed over the
    /// runs that reported a cost (`None` when none did).
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn agent_eval_spend(&self, day: &str) -> Result<AgentEvalSpend, LibraryError> {
        self.connection
            .query_row(
                "SELECT COALESCE(SUM(tokens), 0), SUM(usd_micros)
                 FROM agent_eval_spend WHERE day = ?1",
                params![day],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .map(|(tokens, usd)| AgentEvalSpend {
                tokens: read(tokens),
                usd_micros: usd.map(read),
            })
            .map_err(|source| sqlite_error("read agent eval spend", source))
    }

    /// The average tokens (input plus output, rounded up) of `resource_id`'s newest
    /// [`TOKEN_ESTIMATE_TRIALS`] trials that reported any, leaving out infrastructure failures;
    /// `None` when there are none.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn eval_tokens_per_trial(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Option<u64>, LibraryError> {
        self.connection
            .query_row(
                "SELECT COUNT(*), COALESCE(SUM(tokens), 0) FROM (
                     SELECT COALESCE(trial.input_tokens, 0) + COALESCE(trial.output_tokens, 0)
                         AS tokens
                     FROM eval_trials AS trial
                     JOIN eval_runs AS run ON run.run_id = trial.run_id
                     WHERE run.resource_id = ?1
                       AND trial.outcome != 'infrastructure'
                       AND (trial.input_tokens IS NOT NULL OR trial.output_tokens IS NOT NULL)
                     ORDER BY run.started_at_ms DESC, trial.trial_no
                     LIMIT ?2
                 )",
                params![resource_id.as_str(), TOKEN_ESTIMATE_TRIALS],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .map(|(count, tokens)| {
                let count = read(count);
                (count > 0).then(|| read(tokens).div_ceil(count))
            })
            .map_err(|source| sqlite_error("read eval tokens per trial", source))
    }
}
