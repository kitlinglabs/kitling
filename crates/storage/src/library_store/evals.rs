//! Eval runs (docs/evals-plan.md, Storage): machine-local rows outside authority, never
//! exported or synced, and bounded transcripts under the Library's data folder.
//!
//! A run is written as it goes: its row when it starts (`running`), each trial in one short
//! transaction as it ends, and its status when it ends, so a stopped, crashed or quit run keeps
//! its finished trials. A run found still `running` is marked `interrupted`
//! ([`LibraryStore::interrupt_eval_runs`]). Only the newest transcript per (Resource, arm,
//! harness, case) is kept, and the oldest go first past [`MAX_EVAL_TRANSCRIPT_BYTES`]. The
//! columns a result is reused under are described in engine `eval_records` (Reuse key).

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use domain::eval_result::{Arm, TrialMetrics, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseDigest, CaseId, DeliveredDigest, EvalEffort, SuiteDigest, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_estimate::{TrialStats, TrialStatsRow, TrialSums};
use engine::eval_overview::RecentLoads;
use engine::eval_records::{
    CheckSwitch, EvalArmRecord, EvalChecks, EvalRevision, EvalRunBegin, EvalRunEnd, EvalRunRecord,
    EvalSkill, EvalTrialRecord, EvalTrialWrite, EvalVersion, LatestEvalArm, LatestEvalResults,
    LatestEvalRun, MAX_EVAL_TRANSCRIPT_BYTES, MAX_EVAL_VERSIONS, MAX_TRIALS_PER_RUN, Transcript,
};
use engine::eval_run::EvalCell;
use engine::eval_trial::TryStep;
use rusqlite::{OptionalExtension as _, params};

use super::{LibraryError, LibraryStore, sqlite_error};

/// Which skills a listing includes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Listing {
    /// Skills whose head has `evals/` cases, or that have runs.
    TestedOrRun,
    Every,
}

/// The folder below the data root that holds trial transcripts, one file per trial.
const TRANSCRIPTS_FOLDER: &str = "eval-transcripts";

/// The trial columns every read selects after the run, arm and harness, in [`trial_record`]'s
/// order.
macro_rules! trial_columns {
    () => {
        "trial.run_id, trial.arm, trial.harness, trial.case_id, trial.trial_no,
         trial.outcome_json, trial.input_tokens, trial.output_tokens, trial.commands,
         trial.duration_ms, trial.transcript_file IS NOT NULL, trial.steps_json, trial.kind,
         trial.case_digest, trial.model, trial.judge_model, trial.effort"
    };
}

/// The arm columns every read selects, in [`arm_row`]'s order.
macro_rules! arm_columns {
    () => {
        "arm.run_id, arm.arm, arm.harness, arm.model, arm.harness_version, arm.suite_digest,
         arm.delivered_digest, arm.asked_model, arm.asked_effort"
    };
}

/// The number of columns [`arm_columns`] selects.
const ARM_COLUMNS: usize = 9;

/// Each skill's newest trial per (delivered files, harness, case, trial number), of the skill
/// `?1` or (`NULL`) every skill: the run that recorded it and is the newest to finish, then to
/// start, then has the greatest run id, as the overview always chose among equal finishes. A
/// running or interrupted run's finish is its newest trial's. Arms that delivered the same
/// files share their cells, whichever version recorded them: what results are reused by.
macro_rules! latest_cells {
    () => {
        "WITH latest AS (
             SELECT run_id, arm, harness, case_id, trial_no
             FROM (SELECT trial.run_id, trial.arm, trial.harness, trial.case_id, trial.trial_no,
                          ROW_NUMBER() OVER (
                              PARTITION BY run.resource_id, arm.delivered_digest, trial.harness,
                                           trial.case_id, trial.trial_no
                              ORDER BY run.finished_at_ms DESC, run.started_at_ms DESC,
                                       run.run_id DESC) AS newest
                   FROM eval_trials AS trial
                   JOIN eval_arm_runs AS arm
                     ON arm.run_id = trial.run_id AND arm.arm = trial.arm
                    AND arm.harness = trial.harness
                   JOIN eval_runs AS run ON run.run_id = trial.run_id
                   WHERE ?1 IS NULL OR run.resource_id = ?1)
             WHERE newest = 1)"
    };
}

fn invalid(what: &str, detail: &str) -> LibraryError {
    LibraryError::Invalid(format!("stored {what} is unreadable: {detail}"))
}

fn validation(error: domain::errors::ValidationError) -> LibraryError {
    LibraryError::Validation(Box::new(error))
}

/// `values` as a JSON array, for `json_each`.
fn json_list<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<String, LibraryError> {
    serde_json::to_string(&values.into_iter().collect::<Vec<_>>())
        .map_err(|error| LibraryError::Invalid(error.to_string()))
}

impl LibraryStore {
    fn transcripts_root(&self) -> PathBuf {
        self.data_root.join(TRANSCRIPTS_FOLDER)
    }

    /// Records a run as it starts: `running`, with the trials it plans. The start is
    /// validated by the command that records it (`BeginEvalRun`); the schema's checks still
    /// refuse rows out of bounds.
    ///
    /// # Errors
    ///
    /// Returns a storage error, such as for a run id already recorded or an unknown Resource.
    pub fn begin_eval_run(&mut self, begin: &EvalRunBegin) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "INSERT INTO eval_runs (run_id, resource_id, started_at_ms, finished_at_ms,
                     trigger, status, started_by, planned_json, reused_json)
                 VALUES (?1, ?2, ?3, ?3, ?4, 'running', ?5, ?6, ?7)",
                params![
                    begin.run_id.as_str(),
                    begin.resource_id.as_str(),
                    begin.started_at_ms,
                    begin.trigger.wire_value(),
                    begin.started_by.as_deref(),
                    planned_json(&begin.planned)?,
                    planned_json(&begin.reused)?
                ],
            )
            .map(|_| ())
            .map_err(|source| sqlite_error("begin eval run", source))
    }

    /// Records one finished trial of a running run, with its arm and transcript, in one short
    /// transaction; releases the transcripts older runs kept for the same (arm, harness, case)
    /// and prunes past the cap. Released files go at the run's end.
    ///
    /// # Errors
    ///
    /// Returns not-found for an unknown run; invalid for a run that isn't running, a trial that
    /// ended before its run started, or a run that already holds [`MAX_TRIALS_PER_RUN`]
    /// trials; or a storage or filesystem error. Nothing is recorded then, and a transcript
    /// written for it is removed.
    pub fn record_eval_trial(&mut self, write: &EvalTrialWrite) -> Result<(), LibraryError> {
        let (started_at_ms, status, recorded) = self.running_run(&write.run_id)?;
        if status != EvalRunStatus::Running {
            return Err(LibraryError::Invalid(format!(
                "eval run {} is {}, not running",
                write.run_id,
                status.wire_value()
            )));
        }
        if write.ended_at_ms < started_at_ms {
            return Err(LibraryError::Invalid(
                "the trial ended before its run started".to_owned(),
            ));
        }
        if recorded >= MAX_TRIALS_PER_RUN {
            return Err(LibraryError::Invalid(format!(
                "eval run {} already has {MAX_TRIALS_PER_RUN} trials",
                write.run_id
            )));
        }
        let root = self.transcripts_root();
        std::fs::create_dir_all(&root).map_err(|source| LibraryError::Write {
            path: root.clone(),
            source,
        })?;
        // The file is written first, so a row never names a missing file. Its name is new (the
        // run's id and the trial's place in it), so when the transaction fails it is removed;
        // one left by a crash before the commit names no row and goes at the next sweep.
        let file = match &write.trial.transcript {
            Transcript::ToKeep(bytes) if !bytes.is_empty() => Some(write_transcript(
                &root,
                &format!("{}-{recorded}.jsonl", write.run_id),
                bytes,
            )?),
            Transcript::ToKeep(_) | Transcript::Kept | Transcript::NotKept => None,
        };
        let committed = self.commit_eval_trial(write, file.as_ref());
        if committed.is_err()
            && let Some((name, _)) = &file
        {
            let _ = std::fs::remove_file(root.join(name));
        }
        committed
    }

    /// `run_id`'s start, status and how many trials it recorded.
    fn running_run(&self, run_id: &EvalRunId) -> Result<(i64, EvalRunStatus, usize), LibraryError> {
        let row = self
            .connection
            .prepare_cached(
                "SELECT started_at_ms, status,
                        (SELECT COUNT(*) FROM eval_trials WHERE eval_trials.run_id = run.run_id)
                 FROM eval_runs AS run WHERE run_id = ?1",
            )
            .and_then(|mut statement| {
                statement
                    .query_row([run_id.as_str()], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })
                    .optional()
            })
            .map_err(|source| sqlite_error("read eval run", source))?;
        let (started_at_ms, status, recorded) =
            row.ok_or_else(|| LibraryError::NotFound(format!("eval run {run_id} was not found")))?;
        let status =
            EvalRunStatus::from_wire(&status).ok_or_else(|| invalid("eval status", &status))?;
        Ok((
            started_at_ms,
            status,
            usize::try_from(recorded).unwrap_or(usize::MAX),
        ))
    }

    fn commit_eval_trial(
        &mut self,
        write: &EvalTrialWrite,
        file: Option<&(String, u64)>,
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .map_err(|source| sqlite_error("begin eval trial", source))?;
        let arm = &write.arm;
        transaction
            .prepare_cached(
                "INSERT INTO eval_arm_runs (run_id, arm, harness, model, harness_version,
                     suite_digest, delivered_digest, asked_model, asked_effort)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (run_id, arm, harness) DO NOTHING",
            )
            .and_then(|mut statement| {
                statement.execute(params![
                    write.run_id.as_str(),
                    arm.arm.wire_value(),
                    arm.harness.wire_value(),
                    arm.model,
                    arm.harness_version,
                    arm.suite_digest.as_str(),
                    arm.delivered_digest.as_str(),
                    arm.asked_model.as_deref(),
                    arm.asked_effort.as_ref().map(EvalEffort::as_str)
                ])
            })
            .map_err(|source| sqlite_error("insert eval arm", source))?;
        let trial = &write.trial;
        let outcome_json = serde_json::to_string(&trial.outcome)
            .map_err(|error| LibraryError::Invalid(error.to_string()))?;
        let steps_json = serde_json::to_string(&trial.steps)
            .map_err(|error| LibraryError::Invalid(error.to_string()))?;
        let stored = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
        transaction
            .prepare_cached(
                "INSERT INTO eval_trials (run_id, arm, harness, case_id, trial_no, outcome,
                     outcome_json, input_tokens, output_tokens, commands, duration_ms,
                     transcript_file, transcript_bytes, steps_json, kind, case_digest, model,
                     judge_model, effort)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                         ?17, ?18, ?19)",
            )
            .and_then(|mut statement| {
                statement.execute(params![
                    write.run_id.as_str(),
                    arm.arm.wire_value(),
                    arm.harness.wire_value(),
                    trial.case_id.as_str(),
                    trial.trial_no,
                    trial.outcome.wire_value(),
                    outcome_json,
                    trial.metrics.input_tokens.map(stored),
                    trial.metrics.output_tokens.map(stored),
                    trial.metrics.commands,
                    stored(trial.metrics.duration_ms),
                    file.map(|(name, _)| name.as_str()),
                    file.map_or(0, |(_, bytes)| stored(*bytes)),
                    steps_json,
                    trial.kind.wire_value(),
                    trial.case_digest.as_str(),
                    trial.model.as_deref(),
                    trial.judge_model.as_deref(),
                    trial.effort.as_ref().map(EvalEffort::as_str),
                ])
            })
            .map_err(|source| sqlite_error("insert eval trial", source))?;
        transaction
            .prepare_cached(
                "UPDATE eval_runs SET finished_at_ms = MAX(finished_at_ms, ?2) WHERE run_id = ?1",
            )
            .and_then(|mut statement| {
                statement.execute(params![write.run_id.as_str(), write.ended_at_ms])
            })
            .map_err(|source| sqlite_error("record eval trial time", source))?;
        // Only the newest transcript per (Resource, arm, harness, case) is kept.
        transaction
            .prepare_cached(
                "UPDATE eval_trials SET transcript_file = NULL, transcript_bytes = 0
                 WHERE transcript_file IS NOT NULL AND run_id <> ?1
                   AND arm = ?2 AND harness = ?3 AND case_id = ?4
                   AND run_id IN (SELECT run_id FROM eval_runs
                                  WHERE resource_id = (SELECT resource_id FROM eval_runs
                                                       WHERE run_id = ?1))",
            )
            .and_then(|mut statement| {
                statement.execute(params![
                    write.run_id.as_str(),
                    arm.arm.wire_value(),
                    arm.harness.wire_value(),
                    trial.case_id.as_str()
                ])
            })
            .map_err(|source| sqlite_error("release superseded eval transcripts", source))?;
        prune_over_cap(&transaction, MAX_EVAL_TRANSCRIPT_BYTES)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit eval trial", source))
    }

    /// Records how a running run ended, then removes the transcripts nothing names any more.
    /// A run that recorded no trial is removed: it measured nothing.
    ///
    /// # Errors
    ///
    /// Returns not-found for an unknown run, invalid for one that isn't running or an end
    /// before its start, or a storage error.
    pub fn finish_eval_run(&mut self, end: &EvalRunEnd) -> Result<(), LibraryError> {
        let (started_at_ms, status, recorded) = self.running_run(&end.run_id)?;
        if status != EvalRunStatus::Running {
            return Err(LibraryError::Invalid(format!(
                "eval run {} is {}, not running",
                end.run_id,
                status.wire_value()
            )));
        }
        if end.finished_at_ms < started_at_ms {
            return Err(LibraryError::Invalid(
                "the eval run ended before it started".to_owned(),
            ));
        }
        let written = if recorded == 0 {
            self.connection.execute(
                "DELETE FROM eval_runs WHERE run_id = ?1",
                [end.run_id.as_str()],
            )
        } else {
            self.connection.execute(
                "UPDATE eval_runs SET status = ?2, finished_at_ms = MAX(finished_at_ms, ?3)
                 WHERE run_id = ?1",
                params![
                    end.run_id.as_str(),
                    end.status.wire_value(),
                    end.finished_at_ms
                ],
            )
        };
        written.map_err(|source| sqlite_error("finish eval run", source))?;
        self.sweep_transcripts(&self.transcripts_root());
        Ok(())
    }

    /// Marks each of `runs` still `running` as `interrupted`: the app that ran it quit or
    /// crashed (the caller lists runs it found running that no eval lane runs). One that
    /// recorded no trial is removed instead. Returns how many runs were marked.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn interrupt_eval_runs(&mut self, runs: &[EvalRunId]) -> Result<usize, LibraryError> {
        let runs = json_list(runs.iter().map(EvalRunId::as_str))?;
        let transaction = self
            .connection
            .transaction()
            .map_err(|source| sqlite_error("begin interrupting eval runs", source))?;
        transaction
            .execute(
                "DELETE FROM eval_runs
                 WHERE status = 'running' AND run_id IN (SELECT value FROM json_each(?1))
                   AND NOT EXISTS (SELECT 1 FROM eval_trials
                                   WHERE eval_trials.run_id = eval_runs.run_id)",
                [&runs],
            )
            .map_err(|source| sqlite_error("remove empty eval runs", source))?;
        let interrupted = transaction
            .execute(
                "UPDATE eval_runs SET status = 'interrupted'
                 WHERE status = 'running' AND run_id IN (SELECT value FROM json_each(?1))",
                [&runs],
            )
            .map_err(|source| sqlite_error("interrupt eval runs", source))?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit interrupted eval runs", source))?;
        Ok(interrupted)
    }

    /// Removes every file in `root` that no trial names: the ones a newer run or the size cap
    /// released, and any a crash left before its run was recorded. Best effort, after the run
    /// is recorded: a file that can't be listed or removed waits for the next sweep.
    fn sweep_transcripts(&self, root: &Path) {
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        let names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        if names.is_empty() {
            return;
        }
        let unreferenced = json_list(names.iter().map(String::as_str)).and_then(|names| {
            self.connection
                .prepare_cached(
                    "SELECT value FROM json_each(?1)
                     WHERE NOT EXISTS (SELECT 1 FROM eval_trials WHERE transcript_file = value)",
                )
                .and_then(|mut statement| {
                    statement
                        .query_map([&names], |row| row.get::<_, String>(0))?
                        .collect::<Result<Vec<_>, _>>()
                })
                .map_err(|source| sqlite_error("read unreferenced eval transcripts", source))
        });
        match unreferenced {
            Ok(unreferenced) => {
                for name in unreferenced {
                    let _ = std::fs::remove_file(root.join(name));
                }
            }
            Err(error) => tracing::warn!(%error, "could not sweep the eval transcripts"),
        }
    }

    /// The newest `limit` runs, for `resource_id` or every Resource, with their trials.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that can't be read back.
    pub fn eval_runs(
        &self,
        resource_id: Option<&ResourceId>,
        limit: usize,
    ) -> Result<Vec<EvalRunRecord>, LibraryError> {
        let runs = self
            .connection
            .prepare_cached(
                "SELECT run_id, resource_id, started_at_ms, finished_at_ms, trigger, status,
                        started_by, reused_json
                 FROM eval_runs WHERE ?1 IS NULL OR resource_id = ?1
                 ORDER BY started_at_ms DESC, run_id DESC LIMIT ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(
                        params![
                            resource_id.map(ResourceId::as_str),
                            i64::try_from(limit).unwrap_or(i64::MAX)
                        ],
                        |row| {
                            Ok((
                                (
                                    row.get::<_, String>(0)?,
                                    row.get::<_, String>(1)?,
                                    row.get::<_, i64>(2)?,
                                    row.get::<_, i64>(3)?,
                                    row.get::<_, String>(4)?,
                                    row.get::<_, String>(5)?,
                                    row.get::<_, Option<String>>(6)?,
                                ),
                                row.get::<_, String>(7)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval runs", source))?;
        let ids = json_list(runs.iter().map(|run| run.0.0.as_str()))?;
        let mut trials = trials_by_arm(
            &self.connection,
            concat!(
                "SELECT ",
                trial_columns!(),
                " FROM eval_trials AS trial
                 WHERE trial.run_id IN (SELECT value FROM json_each(?1))
                 ORDER BY trial.run_id, trial.arm, trial.harness, trial.case_id, trial.trial_no"
            ),
            [&ids],
        )?;
        let mut arms: HashMap<String, Vec<EvalArmRecord>> = HashMap::new();
        let rows = self
            .connection
            .prepare_cached(concat!(
                "SELECT ",
                arm_columns!(),
                " FROM eval_arm_runs AS arm WHERE arm.run_id IN (SELECT value FROM json_each(?1))
                 ORDER BY arm.run_id, arm.harness, arm.arm"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([&ids], arm_row)?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval arms", source))?;
        for row in rows {
            let run_id = row.run_id.clone();
            if let Some(arm) = arm_record(row, &mut trials)? {
                arms.entry(run_id).or_default().push(arm);
            }
        }
        runs.into_iter()
            .map(
                |(
                    (run_id, resource, started_at_ms, finished_at_ms, trigger, status, started_by),
                    reused,
                )| {
                    Ok(EvalRunRecord {
                        arms: arms.remove(&run_id).unwrap_or_default(),
                        reused: planned_cells(&reused)?,
                        run_id: EvalRunId::try_new(run_id).map_err(validation)?,
                        resource_id: ResourceId::try_new(resource).map_err(validation)?,
                        started_at_ms,
                        finished_at_ms,
                        trigger: EvalTrigger::from_wire(&trigger)
                            .ok_or_else(|| invalid("eval trigger", &trigger))?,
                        started_by,
                        status: EvalRunStatus::from_wire(&status)
                            .ok_or_else(|| invalid("eval status", &status))?,
                    })
                },
            )
            .collect()
    }

    /// Each skill's newest trials per (delivered files, harness, case, trial number), grouped
    /// by the run and arm that recorded them, and each skill's newest run: everything the
    /// overview reads of the runs, however many other skills ran since. A partial run hides
    /// only the cells it ran. An arm whose harness or digests no longer parse is left out, as
    /// the overview always skipped it.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that can't be read back.
    pub fn eval_latest_results(&self) -> Result<LatestEvalResults, LibraryError> {
        Ok(LatestEvalResults {
            arms: self.latest_eval_arms(None)?,
            runs: self.latest_eval_runs()?,
            running: self.running_eval_runs()?,
        })
    }

    /// `resource_id`'s newest trials per (delivered files, harness, case, trial number), as
    /// [`Self::eval_latest_results`] reads them: what a run's plan reuses.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that can't be read back.
    pub fn eval_stored_results(
        &self,
        resource_id: &ResourceId,
    ) -> Result<Vec<LatestEvalArm>, LibraryError> {
        self.latest_eval_arms(Some(resource_id))
    }

    /// The newest trials per cell of `resource_id`, or of every skill.
    fn latest_eval_arms(
        &self,
        resource_id: Option<&ResourceId>,
    ) -> Result<Vec<LatestEvalArm>, LibraryError> {
        let resource = resource_id.map(ResourceId::as_str);
        let mut trials = trials_by_arm(
            &self.connection,
            concat!(
                latest_cells!(),
                " SELECT ",
                trial_columns!(),
                " FROM latest JOIN eval_trials AS trial
                   ON trial.run_id = latest.run_id AND trial.arm = latest.arm
                  AND trial.harness = latest.harness AND trial.case_id = latest.case_id
                  AND trial.trial_no = latest.trial_no
                 ORDER BY trial.run_id, trial.arm, trial.harness, trial.case_id, trial.trial_no"
            ),
            [resource],
        )?;
        let rows = self
            .connection
            .prepare_cached(concat!(
                latest_cells!(),
                " SELECT ",
                arm_columns!(),
                ", run.resource_id, run.started_at_ms, run.finished_at_ms, run.started_by
                  FROM (SELECT DISTINCT run_id, arm, harness FROM latest) AS cell
                  JOIN eval_arm_runs AS arm
                    ON arm.run_id = cell.run_id AND arm.arm = cell.arm
                   AND arm.harness = cell.harness
                  JOIN eval_runs AS run ON run.run_id = arm.run_id
                  ORDER BY run.resource_id, arm.harness, arm.arm, run.finished_at_ms,
                           arm.run_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([resource], |row| {
                        Ok((
                            arm_row(row)?,
                            row.get::<_, String>(ARM_COLUMNS)?,
                            (
                                row.get::<_, i64>(ARM_COLUMNS + 1)?,
                                row.get::<_, i64>(ARM_COLUMNS + 2)?,
                            ),
                            row.get::<_, Option<String>>(ARM_COLUMNS + 3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read latest eval arms", source))?;
        let mut arms = Vec::with_capacity(rows.len());
        for (row, resource, (started_at_ms, finished_at_ms), started_by) in rows {
            let run_id = EvalRunId::try_new(row.run_id.clone()).map_err(validation)?;
            if let Some(arm) = arm_record(row, &mut trials)? {
                arms.push(LatestEvalArm {
                    resource_id: ResourceId::try_new(resource).map_err(validation)?,
                    run_id,
                    started_by,
                    started_at_ms,
                    finished_at_ms,
                    arm,
                });
            }
        }
        Ok(arms)
    }

    /// Every run still recorded `running`.
    fn running_eval_runs(&self) -> Result<Vec<EvalRunId>, LibraryError> {
        let ids = self
            .connection
            .prepare_cached("SELECT run_id FROM eval_runs WHERE status = 'running' ORDER BY run_id")
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read running eval runs", source))?;
        ids.into_iter()
            .map(|id| EvalRunId::try_new(id).map_err(validation))
            .collect()
    }

    /// Each skill's newest run, by the same order its newest cells are chosen, with how many
    /// trials it recorded and what it planned.
    fn latest_eval_runs(&self) -> Result<Vec<LatestEvalRun>, LibraryError> {
        let rows = self
            .connection
            .prepare_cached(
                "SELECT run_id, resource_id, status, planned_json,
                        (SELECT COUNT(*) FROM eval_trials WHERE eval_trials.run_id = run.run_id)
                 FROM (SELECT run_id, resource_id, status, planned_json,
                              ROW_NUMBER() OVER (
                                  PARTITION BY resource_id
                                  ORDER BY finished_at_ms DESC, started_at_ms DESC,
                                           run_id DESC) AS newest
                       FROM eval_runs) AS run
                 WHERE newest = 1
                 ORDER BY resource_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, i64>(4)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read latest eval runs", source))?;
        rows.into_iter()
            .map(|(run_id, resource, status, planned, recorded)| {
                Ok(LatestEvalRun {
                    resource_id: ResourceId::try_new(resource).map_err(validation)?,
                    run_id: EvalRunId::try_new(run_id).map_err(validation)?,
                    status: EvalRunStatus::from_wire(&status)
                        .ok_or_else(|| invalid("eval status", &status))?,
                    recorded: u32::try_from(recorded).unwrap_or(u32::MAX),
                    planned: planned_cells(&planned)?,
                })
            })
            .collect()
    }

    /// Every skill's measured trials, summed per (skill, harness, model, kind of trial):
    /// infrastructure failures are left out, and tokens are summed over the trials that
    /// reported any. The model is the one the run asked for (what a person chooses and an
    /// estimate is asked about), else the one it ran on.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that can't be read back.
    pub fn eval_trial_stats(&self) -> Result<TrialStats, LibraryError> {
        let rows = self
            .connection
            .prepare_cached(
                "SELECT run.resource_id, trial.harness, COALESCE(arm.asked_model, arm.model),
                        trial.kind, COUNT(*),
                        SUM(trial.duration_ms),
                        COUNT(CASE WHEN trial.input_tokens IS NOT NULL
                                     OR trial.output_tokens IS NOT NULL THEN 1 END),
                        SUM(COALESCE(trial.input_tokens, 0) + COALESCE(trial.output_tokens, 0))
                 FROM eval_trials AS trial
                 JOIN eval_arm_runs AS arm ON arm.run_id = trial.run_id AND arm.arm = trial.arm
                     AND arm.harness = trial.harness
                 JOIN eval_runs AS run ON run.run_id = trial.run_id
                 WHERE trial.outcome != 'infrastructure'
                 GROUP BY 1, 2, 3, 4
                 ORDER BY 1, 2, 3, 4",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                            row.get::<_, String>(3)?,
                            [
                                row.get::<_, i64>(4)?,
                                row.get::<_, i64>(5)?,
                                row.get::<_, i64>(6)?,
                                row.get::<_, i64>(7)?,
                            ],
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval trial stats", source))?;
        let count = |value: i64| u32::try_from(value).unwrap_or(u32::MAX);
        let sum = |value: i64| u64::try_from(value).unwrap_or(0);
        let mut stats = TrialStats::default();
        for (resource, harness, model, kind, [trials, duration, token_trials, tokens]) in rows {
            // A harness Kitling no longer knows estimates nothing, as its arms read nothing.
            let Ok(harness) = HarnessId::parse(&harness) else {
                continue;
            };
            stats.rows.push(TrialStatsRow {
                resource_id: ResourceId::try_new(resource).map_err(validation)?,
                harness,
                kind: TrialKind::from_wire(&kind)
                    .ok_or_else(|| invalid("eval trial kind", &kind))?,
                model,
                sums: TrialSums {
                    trials: count(trials),
                    duration_ms: sum(duration),
                    token_trials: count(token_trials),
                    tokens: sum(tokens),
                },
            });
        }
        Ok(stats)
    }

    /// How many times each Resource was seen loaded (`resource_activity_events`) in the 7 and
    /// the 30 days up to `now_ms`, as Usage counts a window ([`super::ActivityWindow`]: from
    /// its cutoff to `now_ms`, both included). A Resource with no load in the 30 days is left
    /// out.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a malformed identity.
    pub fn recent_loads(
        &self,
        now_ms: i64,
    ) -> Result<BTreeMap<ResourceId, RecentLoads>, LibraryError> {
        let week = super::ActivityWindow::Days7.cutoff_ms(now_ms);
        let month = super::ActivityWindow::Days30.cutoff_ms(now_ms);
        let rows = self
            .connection
            .prepare_cached(
                "SELECT resource_id,
                        SUM(CASE WHEN observed_at_ms >= ?1 THEN 1 ELSE 0 END), COUNT(*)
                 FROM resource_activity_events
                 WHERE observed_at_ms >= ?2 AND observed_at_ms <= ?3
                 GROUP BY resource_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(params![week, month, now_ms], |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read recent loads", source))?;
        let count = |value: i64| u32::try_from(value).unwrap_or(u32::MAX);
        rows.into_iter()
            .map(|(resource, week, month)| {
                Ok((
                    ResourceId::try_new(resource).map_err(validation)?,
                    RecentLoads {
                        week: count(week),
                        month: count(month),
                    },
                ))
            })
            .collect()
    }

    /// The skills whose head Revision has `evals/` cases or that have runs, by name, each with
    /// its newest versions.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a malformed identity.
    pub fn eval_skills(&self) -> Result<Vec<EvalSkill>, LibraryError> {
        self.list_eval_skills(Listing::TestedOrRun)
    }

    /// Every skill, tested or not, as [`Self::eval_skills`] lists them.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a malformed identity.
    pub fn eval_skills_including_untested(&self) -> Result<Vec<EvalSkill>, LibraryError> {
        self.list_eval_skills(Listing::Every)
    }

    /// Two queries for the whole listing: the skills with their suite, runs, checks and waiting
    /// update, then their newest versions. Whether the head has `evals/` cases is read from its
    /// Revision's file list, once per head: a column derived at write time would live in the
    /// authority table every Revision writer, import and the authority digest go through.
    fn list_eval_skills(&self, listing: Listing) -> Result<Vec<EvalSkill>, LibraryError> {
        let rows = self
            .connection
            .prepare_cached(
                "SELECT resource.id, resource.name,
                        EXISTS (SELECT 1 FROM json_each(head_revision.payload_json, '$.files') AS file
                                WHERE json_extract(file.value, '$.relativePath') LIKE 'evals/%'),
                        EXISTS (SELECT 1 FROM eval_runs WHERE eval_runs.resource_id = resource.id),
                        checks.on_save, checks.before_update, checks.kept_revision_id,
                        updates.paused, member.resource_id IS NOT NULL
                 FROM resources AS resource
                 JOIN resource_heads AS head ON head.resource_id = resource.id
                 JOIN resource_revisions AS head_revision ON head_revision.revision_id = head.revision_id
                 LEFT JOIN eval_checks AS checks ON checks.resource_id = resource.id
                 LEFT JOIN upstream_members AS member ON member.resource_id = resource.id
                 LEFT JOIN upstream_member_updates AS updates
                   ON updates.resource_id = member.resource_id
                  AND updates.held_digest = member.baseline_digest
                 WHERE resource.kind = 'skill'
                 ORDER BY resource.name COLLATE NOCASE, resource.id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok(SkillRow {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            has_suite: row.get(2)?,
                            ran: row.get(3)?,
                            on_save: row.get(4)?,
                            before_update: row.get(5)?,
                            kept_revision: row.get(6)?,
                            paused: row.get(7)?,
                            from_source: row.get(8)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval skills", source))?;
        let rows: Vec<SkillRow> = rows
            .into_iter()
            .filter(|row| listing == Listing::Every || row.has_suite || row.ran)
            .collect();
        let mut versions = self.eval_versions(rows.iter().map(|row| row.id.as_str()))?;
        rows.into_iter()
            .map(|row| {
                let switch = |on: Option<bool>| CheckSwitch::from(on.unwrap_or(false));
                Ok(EvalSkill {
                    versions: versions.remove(&row.id).unwrap_or_default(),
                    checks: EvalChecks {
                        on_save: switch(row.on_save),
                        before_update: switch(row.before_update),
                        kept_revision: row
                            .kept_revision
                            .map(RevisionId::try_new)
                            .transpose()
                            .map_err(validation)?,
                    },
                    update_waiting: row
                        .paused
                        .map(|paused| {
                            engine::upstream::PauseReason::parse(&paused).ok_or_else(|| {
                                LibraryError::Invalid(format!("unknown pause reason {paused}"))
                            })
                        })
                        .transpose()?,
                    resource_id: ResourceId::try_new(row.id).map_err(validation)?,
                    name: row.name,
                    has_suite: row.has_suite,
                    ran: row.ran,
                    from_source: row.from_source,
                })
            })
            .collect()
    }

    /// The newest [`MAX_EVAL_VERSIONS`] published versions of each of `resources`, newest first,
    /// numbered from 1 among the published ones: unpublished attempts and saved copies are not
    /// published versions.
    fn eval_versions<'a>(
        &self,
        resources: impl IntoIterator<Item = &'a str>,
    ) -> Result<HashMap<String, Vec<EvalVersion>>, LibraryError> {
        let resources = json_list(resources)?;
        let rows = self
            .connection
            .prepare_cached(
                "SELECT resource_id, revision_id, number
                 FROM (SELECT revision.resource_id, revision.revision_id,
                              revision.publication_order,
                              ROW_NUMBER() OVER (PARTITION BY revision.resource_id
                                                 ORDER BY revision.publication_order)
                                  AS number,
                              ROW_NUMBER() OVER (PARTITION BY revision.resource_id
                                                 ORDER BY revision.publication_order DESC)
                                  AS newest
                       FROM resource_revisions AS revision
                       WHERE revision.resource_id IN (SELECT value FROM json_each(?1))
                         AND NOT EXISTS (SELECT 1 FROM unpublished_revisions AS attempt
                                         WHERE attempt.revision_id = revision.revision_id)
                         AND NOT EXISTS (SELECT 1 FROM saved_copy_revisions AS saved
                                         WHERE saved.revision_id = revision.revision_id))
                 WHERE newest <= ?2
                 ORDER BY resource_id, publication_order DESC",
            )
            .and_then(|mut statement| {
                statement
                    .query_map(
                        params![
                            resources,
                            i64::try_from(MAX_EVAL_VERSIONS).unwrap_or(i64::MAX)
                        ],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval versions", source))?;
        let mut versions: HashMap<String, Vec<EvalVersion>> = HashMap::new();
        for (resource, revision_id, number) in rows {
            versions.entry(resource).or_default().push(EvalVersion {
                revision_id: RevisionId::try_new(revision_id).map_err(validation)?,
                number: u32::try_from(number).unwrap_or(u32::MAX),
            });
        }
        Ok(versions)
    }

    /// The user's checks for `resource_id`; all off when none were chosen.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a malformed kept revision.
    pub fn eval_checks(&self, resource_id: &ResourceId) -> Result<EvalChecks, LibraryError> {
        let row = self
            .connection
            .prepare_cached(
                "SELECT on_save, before_update, kept_revision_id FROM eval_checks
                 WHERE resource_id = ?1",
            )
            .and_then(|mut statement| {
                statement
                    .query_row([resource_id.as_str()], |row| {
                        Ok((
                            row.get::<_, bool>(0)?,
                            row.get::<_, bool>(1)?,
                            row.get::<_, Option<String>>(2)?,
                        ))
                    })
                    .optional()
            })
            .map_err(|source| sqlite_error("read eval checks", source))?;
        let Some((on_save, before_update, kept)) = row else {
            return Ok(EvalChecks::default());
        };
        Ok(EvalChecks {
            on_save: CheckSwitch::from(on_save),
            before_update: CheckSwitch::from(before_update),
            kept_revision: kept
                .map(RevisionId::try_new)
                .transpose()
                .map_err(validation)?,
        })
    }

    /// Records the user's checks for `resource_id`.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn set_eval_checks(
        &mut self,
        resource_id: &ResourceId,
        checks: &EvalChecks,
    ) -> Result<(), LibraryError> {
        self.connection
            .execute(
                "INSERT INTO eval_checks (resource_id, on_save, before_update, kept_revision_id)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(resource_id) DO UPDATE SET on_save = excluded.on_save,
                     before_update = excluded.before_update,
                     kept_revision_id = excluded.kept_revision_id",
                params![
                    resource_id.as_str(),
                    checks.on_save.is_on(),
                    checks.before_update.is_on(),
                    checks.kept_revision.as_ref().map(RevisionId::as_str)
                ],
            )
            .map(|_| ())
            .map_err(|source| sqlite_error("record eval checks", source))
    }

    /// One Revision of `resource_id` with its verified bytes.
    ///
    /// # Errors
    ///
    /// Returns not-found for an unknown Revision, invalid for one of another Resource or
    /// without local bytes, or a digest error when the bytes fail verification.
    pub fn eval_revision(
        &self,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
    ) -> Result<EvalRevision, LibraryError> {
        match self.revision_owner(revision_id)? {
            None => {
                return Err(LibraryError::NotFound(format!(
                    "resource revision {revision_id} was not found"
                )));
            }
            Some(owner) if owner != *resource_id => {
                return Err(LibraryError::Invalid(
                    "the revision belongs to another Resource".to_owned(),
                ));
            }
            Some(_) => {}
        }
        let revision = self.resource_revision(revision_id)?;
        let files = self.revision_file_bytes(&revision)?;
        Ok(EvalRevision { revision, files })
    }

    /// One kept transcript, by run, arm, harness, case and trial.
    ///
    /// # Errors
    ///
    /// Returns a storage or filesystem error; `None` when it isn't kept.
    pub fn eval_transcript(
        &self,
        run_id: &EvalRunId,
        arm: &Arm,
        harness: HarnessId,
        case_id: &CaseId,
        trial_no: u32,
    ) -> Result<Option<Vec<u8>>, LibraryError> {
        let name = self
            .connection
            .prepare_cached(
                "SELECT transcript_file FROM eval_trials
                 WHERE run_id = ?1 AND arm = ?2 AND harness = ?3 AND case_id = ?4 AND trial_no = ?5
                   AND transcript_file IS NOT NULL",
            )
            .and_then(|mut statement| {
                statement
                    .query_row(
                        params![
                            run_id.as_str(),
                            arm.wire_value(),
                            harness.wire_value(),
                            case_id.as_str(),
                            trial_no
                        ],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
            })
            .map_err(|source| sqlite_error("read eval transcript", source))?;
        let Some(name) = name else {
            return Ok(None);
        };
        let path = self.transcripts_root().join(name);
        std::fs::read(&path)
            .map(Some)
            .map_err(|source| LibraryError::Read { path, source })
    }

    /// Deletes every eval run and transcript. Check choices stay: they are decisions.
    ///
    /// # Errors
    ///
    /// Returns a storage error.
    pub fn clear_eval_results(&mut self) -> Result<usize, LibraryError> {
        let removed = self
            .connection
            .execute("DELETE FROM eval_runs", [])
            .map_err(|source| sqlite_error("clear eval runs", source))?;
        let root = self.transcripts_root();
        if let Err(error) = std::fs::remove_dir_all(&root)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %root.display(), %error, "eval transcripts were not removed");
        }
        Ok(removed)
    }
}

/// One listed skill as stored: the checks are `NULL` when none were chosen, and `paused` is
/// the reason a waiting update waits.
struct SkillRow {
    id: String,
    name: String,
    has_suite: bool,
    ran: bool,
    on_save: Option<bool>,
    before_update: Option<bool>,
    kept_revision: Option<String>,
    paused: Option<String>,
    from_source: bool,
}

/// One stored arm, as read.
struct ArmRow {
    run_id: String,
    arm: String,
    harness: String,
    model: String,
    harness_version: String,
    suite_digest: String,
    delivered_digest: String,
    asked_model: Option<String>,
    asked_effort: Option<String>,
}

/// The arm in a row's first [`ARM_COLUMNS`] columns ([`arm_columns`]).
fn arm_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArmRow> {
    Ok(ArmRow {
        run_id: row.get(0)?,
        arm: row.get(1)?,
        harness: row.get(2)?,
        model: row.get(3)?,
        harness_version: row.get(4)?,
        suite_digest: row.get(5)?,
        delivered_digest: row.get(6)?,
        asked_model: row.get(7)?,
        asked_effort: row.get(8)?,
    })
}

/// Trials keyed by their (run, arm, harness).
type TrialsByArm = HashMap<(String, String, String), Vec<EvalTrialRecord>>;

/// `row`'s arm with its trials, taken from `trials`; `None` when its harness or a digest no
/// longer parses.
fn arm_record(
    row: ArmRow,
    trials: &mut TrialsByArm,
) -> Result<Option<EvalArmRecord>, LibraryError> {
    let (Ok(harness), Ok(suite_digest), Ok(delivered_digest)) = (
        HarnessId::parse(&row.harness),
        SuiteDigest::try_new(row.suite_digest),
        DeliveredDigest::try_new(row.delivered_digest),
    ) else {
        return Ok(None);
    };
    let arm = Arm::parse(&row.arm).map_err(validation)?;
    Ok(Some(EvalArmRecord {
        trials: trials
            .remove(&(row.run_id, row.arm, row.harness))
            .unwrap_or_default(),
        arm,
        harness,
        model: row.model,
        asked_model: row.asked_model,
        asked_effort: row
            .asked_effort
            .and_then(|effort| EvalEffort::new(effort).ok()),
        harness_version: row.harness_version,
        suite_digest,
        delivered_digest,
    }))
}

/// The trials `sql` selects ([`trial_columns`], ordered by run, arm, harness, case and trial),
/// grouped by arm in that order.
fn trials_by_arm(
    connection: &rusqlite::Connection,
    sql: &str,
    parameters: impl rusqlite::Params,
) -> Result<TrialsByArm, LibraryError> {
    let rows = connection
        .prepare_cached(sql)
        .and_then(|mut statement| {
            statement
                .query_map(parameters, |row| {
                    Ok((
                        (
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ),
                        TrialRow {
                            case_id: row.get(3)?,
                            trial_no: row.get(4)?,
                            outcome: row.get(5)?,
                            input_tokens: row.get(6)?,
                            output_tokens: row.get(7)?,
                            commands: row.get(8)?,
                            duration_ms: row.get(9)?,
                            kept: row.get(10)?,
                            steps: row.get(11)?,
                            kind: row.get(12)?,
                            case_digest: row.get(13)?,
                            model: row.get(14)?,
                            judge_model: row.get(15)?,
                            effort: row.get(16)?,
                        },
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|source| sqlite_error("read eval trials", source))?;
    let mut trials = TrialsByArm::new();
    for (key, row) in rows {
        trials.entry(key).or_default().push(trial_record(row)?);
    }
    Ok(trials)
}

/// One stored trial row after its run, arm and harness, as [`trial_columns`] selects it.
struct TrialRow {
    case_id: String,
    trial_no: u32,
    /// The outcome's JSON.
    outcome: String,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    commands: u32,
    duration_ms: i64,
    /// Whether its transcript is kept.
    kept: bool,
    /// The steps' JSON.
    steps: String,
    kind: String,
    case_digest: String,
    model: Option<String>,
    judge_model: Option<String>,
    effort: Option<String>,
}

fn trial_record(row: TrialRow) -> Result<EvalTrialRecord, LibraryError> {
    let tokens = |value: Option<i64>| value.and_then(|value| u64::try_from(value).ok());
    Ok(EvalTrialRecord {
        case_id: CaseId::try_new(row.case_id).map_err(validation)?,
        kind: TrialKind::from_wire(&row.kind)
            .ok_or_else(|| invalid("eval trial kind", &row.kind))?,
        trial_no: row.trial_no,
        outcome: serde_json::from_str::<TrialOutcome>(&row.outcome)
            .map_err(|error| invalid("eval outcome", &error.to_string()))?,
        metrics: TrialMetrics {
            input_tokens: tokens(row.input_tokens),
            output_tokens: tokens(row.output_tokens),
            commands: row.commands,
            duration_ms: u64::try_from(row.duration_ms).unwrap_or(0),
        },
        transcript: if row.kept {
            Transcript::Kept
        } else {
            Transcript::NotKept
        },
        steps: serde_json::from_str::<Vec<TryStep>>(&row.steps)
            .map_err(|error| invalid("eval steps", &error.to_string()))?,
        case_digest: CaseDigest::try_new(row.case_digest).map_err(validation)?,
        model: row.model,
        judge_model: row.judge_model,
        effort: row.effort.and_then(|effort| EvalEffort::new(effort).ok()),
    })
}

/// Writes `transcript` under `root` as `name`, a new file, durable with its directory entry
/// before the row naming it commits, so a power loss never leaves a row naming an empty or
/// missing file. Returns its name and size.
fn write_transcript(
    root: &Path,
    name: &str,
    transcript: &[u8],
) -> Result<(String, u64), LibraryError> {
    let path = root.join(name);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|source| LibraryError::Write {
            path: path.clone(),
            source,
        })?;
    let written = file
        .write_all(transcript)
        .and_then(|()| file.sync_all())
        .and_then(|()| crate::durability::sync_directory(root));
    if let Err(source) = written {
        let _ = std::fs::remove_file(&path);
        return Err(LibraryError::Write { path, source });
    }
    Ok((name.to_owned(), transcript.len() as u64))
}

/// `planned` as stored: one `[arm, harness, case, [trial, ...]]` entry per (arm, harness,
/// case), in that order.
fn planned_json(planned: &[EvalCell]) -> Result<String, LibraryError> {
    let mut grouped: BTreeMap<(&Arm, HarnessId, &CaseId), Vec<u32>> = BTreeMap::new();
    for cell in planned {
        grouped
            .entry((&cell.arm, cell.harness, &cell.case_id))
            .or_default()
            .push(cell.trial_no);
    }
    let entries: Vec<(&str, &str, &str, Vec<u32>)> = grouped
        .into_iter()
        .map(|((arm, harness, case_id), mut trials)| {
            trials.sort_unstable();
            (
                arm.wire_value(),
                harness.wire_value(),
                case_id.as_str(),
                trials,
            )
        })
        .collect();
    serde_json::to_string(&entries).map_err(|error| LibraryError::Invalid(error.to_string()))
}

/// The cells [`planned_json`] stored, ordered by arm, harness, case and trial. An entry whose
/// harness Kitling no longer knows is left out, as its arms are.
fn planned_cells(json: &str) -> Result<Vec<EvalCell>, LibraryError> {
    let entries: Vec<(String, String, String, Vec<u32>)> =
        serde_json::from_str(json).map_err(|error| invalid("eval plan", &error.to_string()))?;
    let mut cells = Vec::new();
    for (arm, harness, case_id, trials) in entries {
        let Ok(harness) = HarnessId::parse(&harness) else {
            continue;
        };
        let arm = Arm::parse(&arm).map_err(validation)?;
        let case_id = CaseId::try_new(case_id).map_err(validation)?;
        cells.extend(trials.into_iter().map(|trial_no| EvalCell {
            arm: arm.clone(),
            harness,
            case_id: case_id.clone(),
            trial_no,
        }));
    }
    Ok(cells)
}

/// Releases the oldest transcripts past `cap` bytes ([`MAX_EVAL_TRANSCRIPT_BYTES`]): newest run
/// first, a running total over the kept files, and every file once the total passes the cap.
/// The sweep after the commit removes the files.
pub(super) fn prune_over_cap(
    connection: &rusqlite::Connection,
    cap: u64,
) -> Result<(), LibraryError> {
    connection
        .prepare_cached(
            "UPDATE eval_trials SET transcript_file = NULL, transcript_bytes = 0
             WHERE transcript_file IN (
                 SELECT transcript_file FROM (
                     SELECT trial.transcript_file,
                            SUM(trial.transcript_bytes) OVER (
                                ORDER BY run.started_at_ms DESC, trial.run_id DESC, trial.arm,
                                         trial.harness, trial.case_id, trial.trial_no
                                ROWS UNBOUNDED PRECEDING) AS kept_bytes
                     FROM eval_trials AS trial JOIN eval_runs AS run ON run.run_id = trial.run_id
                     WHERE trial.transcript_file IS NOT NULL)
                 WHERE kept_bytes > ?1)",
        )
        .and_then(|mut statement| statement.execute([i64::try_from(cap).unwrap_or(i64::MAX)]))
        .map(|_| ())
        .map_err(|source| sqlite_error("prune eval transcripts", source))
}

/// One recorded eval run of a fixture skill's head, on one harness, as the desktop fixture's
/// `fixture.json` lists it, so the Evals page has rows to show.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixtureEvalRun {
    /// The skill's display name.
    pub resource: String,
    pub harness: HarnessId,
    pub model: String,
    #[serde(rename = "harnessVersion")]
    pub harness_version: String,
    /// Each case's trials, in order: `pass`, `fail` or `infrastructure`.
    pub cases: BTreeMap<String, Vec<String>>,
    /// Each case's kind of trial (`should-load`, `should-not-load` or `task`); a case left
    /// out is a task.
    #[serde(default)]
    pub kinds: BTreeMap<String, TrialKind>,
    /// A run interrupted after this many of its trials (cases in name order, each case's
    /// trials in order): it planned them all, recorded these, and its app quit. `None`: it
    /// finished.
    #[serde(default, rename = "interruptedAfter")]
    pub interrupted_after: Option<usize>,
}

#[cfg(any(test, feature = "test-support"))]
impl LibraryStore {
    /// Records `run` against its skill's head with deterministic ids and times (the `index`th
    /// run starts an hour after the one before, from 2026-01-01).
    ///
    /// `read` reads the head as a run would (the runtime's `loaded_head`), so the run is stored
    /// under what the head really delivers and its cases' real digests, and the overview and
    /// reuse find it; a head it can't read gets stand-in digests.
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for an unknown skill, case id or outcome word, or a
    /// storage error when the run can't be written.
    pub fn record_fixture_eval_run(
        &mut self,
        index: usize,
        run: &FixtureEvalRun,
        read: &dyn Fn(EvalRevision) -> Option<engine::eval_overview::LoadedHead>,
    ) -> Result<(), LibraryError> {
        let (resource_id, head) = self
            .connection
            .query_row(
                "SELECT resource.id, head.revision_id FROM resources AS resource
                 JOIN resource_heads AS head ON head.resource_id = resource.id
                 WHERE resource.kind = 'skill' AND resource.name = ?1
                 ORDER BY resource.id LIMIT 1",
                [&run.resource],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()
            .map_err(|source| sqlite_error("read fixture skill", source))?
            .ok_or_else(|| LibraryError::Invalid(format!("no skill is named {}", run.resource)))?;
        let resource_id = ResourceId::try_new(resource_id).map_err(validation)?;
        let head = RevisionId::try_new(head).map_err(validation)?;
        let digest = |text: &str| format!("sha256:{}", domain::digest::sha256_hex(text));
        let content = read(self.eval_revision(&resource_id, &head)?);
        let case_digests: BTreeMap<&str, CaseDigest> = content
            .as_ref()
            .and_then(|content| content.suite.as_ref())
            .map_or_default(|suite| {
                suite
                    .cases()
                    .iter()
                    .map(|case| (case.id.as_str(), case.digest()))
                    .collect()
            });
        let mut trials = Vec::new();
        for (case, outcomes) in &run.cases {
            for (trial, word) in outcomes.iter().enumerate() {
                let outcome = fixture_outcome(word)?;
                trials.push(EvalTrialRecord {
                    effort: None,
                    case_id: CaseId::try_new(case.as_str()).map_err(validation)?,
                    kind: run.kinds.get(case).copied().unwrap_or(TrialKind::Task),
                    trial_no: u32::try_from(trial + 1).unwrap_or(u32::MAX),
                    outcome,
                    metrics: TrialMetrics {
                        input_tokens: Some(18_000),
                        output_tokens: Some(400),
                        commands: 0,
                        duration_ms: 12_000,
                    },
                    transcript: Transcript::NotKept,
                    steps: fixture_steps(&run.resource, word),
                    case_digest: match case_digests.get(case.as_str()) {
                        Some(digest) => digest.clone(),
                        None => CaseDigest::try_new(digest(case)).map_err(validation)?,
                    },
                    model: Some(run.model.clone()),
                    judge_model: None,
                });
            }
        }
        let started_at_ms =
            1_767_225_600_000 + i64::try_from(index).unwrap_or(0).saturating_mul(3_600_000);
        let run_id = EvalRunId::try_new(format!("fixture-run-{index}")).map_err(validation)?;
        let suite_digest =
            SuiteDigest::try_new(format!("sha256:{}", "0".repeat(64))).map_err(validation)?;
        let mut arm = EvalArmRecord {
            asked_effort: None,
            arm: Arm::Revision(head.clone()),
            harness: run.harness,
            model: run.model.clone(),
            asked_model: Some(run.model.clone()),
            harness_version: run.harness_version.clone(),
            suite_digest,
            delivered_digest: match content.and_then(|content| content.delivered) {
                Some(delivered) => delivered,
                None => DeliveredDigest::try_new(digest(head.as_str())).map_err(validation)?,
            },
            trials,
        };
        let planned = planned_of(&arm);
        let status = match run.interrupted_after {
            Some(recorded) => {
                arm.trials.truncate(recorded);
                EvalRunStatus::Interrupted
            }
            None => EvalRunStatus::Done,
        };
        self.record_whole_eval_run(
            &EvalRunRecord {
                run_id,
                resource_id,
                started_at_ms,
                finished_at_ms: started_at_ms + 180_000,
                trigger: EvalTrigger::Manual,
                started_by: None,
                status,
                arms: vec![arm],
                reused: Vec::new(),
            },
            planned,
        )
    }

    /// Records `run` as a run records itself, all at once: its start planning `planned`, each
    /// trial ending when the run finished, and its status (`running` left as it is,
    /// `interrupted` as a later read finds it).
    pub(crate) fn record_whole_eval_run(
        &mut self,
        run: &EvalRunRecord,
        planned: Vec<EvalCell>,
    ) -> Result<(), LibraryError> {
        self.begin_eval_run(&EvalRunBegin {
            run_id: run.run_id.clone(),
            resource_id: run.resource_id.clone(),
            started_at_ms: run.started_at_ms,
            trigger: run.trigger,
            started_by: run.started_by.clone(),
            planned,
            reused: Vec::new(),
        })?;
        for arm in &run.arms {
            for trial in &arm.trials {
                self.record_eval_trial(&EvalTrialWrite {
                    run_id: run.run_id.clone(),
                    ended_at_ms: run.finished_at_ms,
                    arm: engine::eval_records::EvalArmKey {
                        asked_effort: arm.asked_effort.clone(),
                        arm: arm.arm.clone(),
                        harness: arm.harness,
                        model: arm.model.clone(),
                        asked_model: arm.asked_model.clone(),
                        harness_version: arm.harness_version.clone(),
                        suite_digest: arm.suite_digest.clone(),
                        delivered_digest: arm.delivered_digest.clone(),
                    },
                    trial: trial.clone(),
                })?;
            }
        }
        match run.status {
            EvalRunStatus::Running => Ok(()),
            EvalRunStatus::Interrupted => self
                .connection
                .execute(
                    "UPDATE eval_runs SET status = 'interrupted' WHERE run_id = ?1",
                    [run.run_id.as_str()],
                )
                .map(|_| ())
                .map_err(|source| sqlite_error("interrupt eval run", source)),
            status @ (EvalRunStatus::Done | EvalRunStatus::Cancelled | EvalRunStatus::Failed) => {
                self.finish_eval_run(&EvalRunEnd {
                    run_id: run.run_id.clone(),
                    finished_at_ms: run.finished_at_ms,
                    status,
                })
            }
        }
    }
}

/// Every trial of `arm` as a planned cell.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn planned_of(arm: &EvalArmRecord) -> Vec<EvalCell> {
    arm.trials
        .iter()
        .map(|trial| EvalCell {
            arm: arm.arm.clone(),
            harness: arm.harness,
            case_id: trial.case_id.clone(),
            trial_no: trial.trial_no,
        })
        .collect()
}

/// A fixture trial's outcome from its word: `pass`, `fail` (the skill didn't load) or
/// `infrastructure` (a timeout).
#[cfg(any(test, feature = "test-support"))]
fn fixture_outcome(word: &str) -> Result<TrialOutcome, LibraryError> {
    use domain::eval_result::{GraderFailure, InfrastructureReason};
    match word {
        "pass" => Ok(TrialOutcome::Pass),
        "fail" => Ok(TrialOutcome::Fail {
            failed: vec![GraderFailure {
                check: "the skill loads".to_owned(),
                observed: "the skill didn't load".to_owned(),
            }],
        }),
        "infrastructure" => Ok(TrialOutcome::Infrastructure {
            reason: InfrastructureReason::TimedOut { seconds: 300 },
        }),
        other => Err(LibraryError::Invalid(format!(
            "unknown trial outcome {other:?}"
        ))),
    }
}

/// A fixture try's steps: a load and a reply when it passed, a reply alone when it didn't.
#[cfg(any(test, feature = "test-support"))]
fn fixture_steps(skill: &str, outcome: &str) -> Vec<TryStep> {
    use domain::eval_run::TryStepKind;
    let step = |kind, text: &str| TryStep {
        kind,
        text: text.to_owned(),
        exit_code: None,
    };
    match outcome {
        "pass" => vec![
            step(TryStepKind::SkillLoaded, skill),
            step(
                TryStepKind::Reply,
                "Here is the result, following the skill.",
            ),
        ],
        "fail" => vec![step(
            TryStepKind::Reply,
            "Here is an answer, without the skill.",
        )],
        _ => vec![step(TryStepKind::Error, "No answer within 300s")],
    }
}
