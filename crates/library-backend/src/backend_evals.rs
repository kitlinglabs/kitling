//! [`LibraryEvalPort`] implementation for [`SqliteLibraryBackend`].

use domain::harness::HarnessId;
use engine::{
    applications::{LibraryEvalPort, OperationResult},
    operation::OperationContext,
};
use storage::library_store::LibraryStore;

use super::SqliteLibraryBackend;

impl LibraryEvalPort for SqliteLibraryBackend {
    fn read_eval_runs(
        &mut self,
        resource_id: Option<&domain::identifiers::ResourceId>,
        limit: usize,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::EvalRunRecord>>, Self::Error> {
        self.with_index_store(|store| store.eval_runs(resource_id, limit))
            .map(OperationResult::Completed)
    }

    fn read_eval_latest_results(
        &mut self,
        _operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::LatestEvalResults>, Self::Error> {
        self.with_index_store(|store| store.eval_latest_results())
            .map(OperationResult::Completed)
    }

    fn read_eval_stored_results(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::LatestEvalArm>>, Self::Error> {
        self.with_index_store(|store| store.eval_stored_results(resource_id))
            .map(OperationResult::Completed)
    }

    fn read_eval_skills(
        &mut self,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Vec<engine::eval_records::EvalSkill>>, Self::Error> {
        // Every skill: the Evals page lists those with an eval or runs, and offers the rest
        // an eval.
        self.with_index_store(|store| store.eval_skills_including_untested())
            .map(OperationResult::Completed)
    }

    fn read_eval_revision(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        revision_id: &domain::identifiers::RevisionId,
        _operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::EvalRevision>, Self::Error> {
        self.with_index_store(|store| store.eval_revision(resource_id, revision_id))
            .map(OperationResult::Completed)
    }

    fn read_eval_revisions(
        &mut self,
        revisions: &[(
            domain::identifiers::ResourceId,
            domain::identifiers::RevisionId,
        )],
        _operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::EvalRevisionBatch>, Self::Error> {
        self.with_index_store(|store| Ok(store.eval_revisions(revisions)))
            .map(OperationResult::Completed)
    }

    fn read_eval_incoming(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Option<engine::eval_records::EvalIncoming>>, Self::Error> {
        storage::authoring::upstream::eval_incoming(&self.data_root, resource_id)
            .map(OperationResult::Completed)
            .map_err(Into::into)
    }

    fn set_eval_checks(
        &mut self,
        resource_id: &domain::identifiers::ResourceId,
        checks: &engine::eval_records::EvalChecks,
        _operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        self.with_index_store(|store| store.set_eval_checks(resource_id, checks))
            .map(OperationResult::Completed)
    }

    fn begin_eval_run(
        &mut self,
        begin: &engine::eval_records::EvalRunBegin,
        _operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        self.with_index_store(|store| store.begin_eval_run(begin))
            .map(OperationResult::Completed)
    }

    fn record_eval_trial(
        &mut self,
        trial: &engine::eval_records::EvalTrialWrite,
        _operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        self.with_index_store(|store| store.record_eval_trial(trial))
            .map(OperationResult::Completed)
    }

    fn finish_eval_run(
        &mut self,
        end: &engine::eval_records::EvalRunEnd,
        _operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        self.with_index_store(|store| store.finish_eval_run(end))
            .map(OperationResult::Completed)
    }

    fn interrupt_eval_runs(
        &mut self,
        runs: &[domain::eval_run::EvalRunId],
        _operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error> {
        self.with_index_store(|store| store.interrupt_eval_runs(runs))
            .map(OperationResult::Completed)
    }

    fn read_agent_eval_spend(
        &mut self,
        day: &str,
        _operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_records::AgentEvalSpend>, Self::Error> {
        self.with_index_store(|store| store.agent_eval_spend(day))
            .map(OperationResult::Completed)
    }

    fn record_agent_eval_spend(
        &mut self,
        entry: &engine::eval_records::AgentEvalSpendEntry,
        _operation: &OperationContext,
    ) -> Result<OperationResult<()>, Self::Error> {
        self.with_index_store(|store| store.record_agent_eval_spend(entry))
            .map(OperationResult::Completed)
    }

    fn read_eval_trial_stats(
        &mut self,
        _operation: &OperationContext,
    ) -> Result<OperationResult<engine::eval_estimate::TrialStats>, Self::Error> {
        self.with_index_store(|store| store.eval_trial_stats())
            .map(OperationResult::Completed)
    }

    fn read_recent_loads(
        &mut self,
        now_ms: i64,
        _operation: &OperationContext,
    ) -> Result<
        OperationResult<
            std::collections::BTreeMap<
                domain::identifiers::ResourceId,
                engine::eval_overview::RecentLoads,
            >,
        >,
        Self::Error,
    > {
        self.with_index_store(|store| store.recent_loads(now_ms))
            .map(OperationResult::Completed)
    }

    fn read_most_used_harness(
        &mut self,
        since_ms: i64,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Option<HarnessId>>, Self::Error> {
        self.with_index_store(|store| store.most_used_harness(since_ms))
            .map(OperationResult::Completed)
    }

    fn read_eval_transcript(
        &mut self,
        trial: &engine::eval_records::TrialAddress,
        _operation: &OperationContext,
    ) -> Result<OperationResult<Option<Vec<u8>>>, Self::Error> {
        self.with_index_store(|store| {
            store.eval_transcript(
                &trial.run_id,
                &trial.arm,
                trial.harness,
                &trial.case_id,
                trial.trial_no,
            )
        })
        .map(OperationResult::Completed)
    }

    fn clear_eval_results(
        &mut self,
        _operation: &OperationContext,
    ) -> Result<OperationResult<usize>, Self::Error> {
        self.with_index_store(LibraryStore::clear_eval_results)
            .map(OperationResult::Completed)
    }
}
