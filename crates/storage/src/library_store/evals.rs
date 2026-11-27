//! Eval runs (docs/evals-plan.md, Storage): machine-local rows outside authority, never
//! exported or synced, and bounded transcripts under the Library's data folder.
//!
//! A run is written whole, at its end, in one transaction. Only the last run's transcripts per
//! (Resource, arm, harness, case) are kept, and the oldest go first past
//! [`MAX_EVAL_TRANSCRIPT_BYTES`].

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use domain::eval_result::{Arm, TrialMetrics, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, SuiteDigest};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::eval_records::{
    CheckSwitch, EvalArmRecord, EvalChecks, EvalRevision, EvalRunRecord, EvalSkill,
    EvalTrialRecord, EvalVersion, LatestEvalArm, MAX_EVAL_TRANSCRIPT_BYTES, MAX_EVAL_VERSIONS,
    Transcript,
};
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
         trial.duration_ms, trial.transcript_file IS NOT NULL, trial.steps_json"
    };
}

/// Each skill's newest recorded arm per (arm, harness): the newest run to finish, then to
/// start, then the greatest run id, as the overview always chose among equal finishes.
macro_rules! latest_arms {
    () => {
        "WITH latest AS (
             SELECT run_id, arm, harness, model, harness_version, suite_digest, resource_id,
                    finished_at_ms, started_by
             FROM (SELECT arm.run_id, arm.arm, arm.harness, arm.model, arm.harness_version,
                          arm.suite_digest, run.resource_id, run.finished_at_ms,
                          run.started_by,
                          ROW_NUMBER() OVER (
                              PARTITION BY run.resource_id, arm.arm, arm.harness
                              ORDER BY run.finished_at_ms DESC, run.started_at_ms DESC,
                                       run.run_id DESC) AS newest
                   FROM eval_arm_runs AS arm JOIN eval_runs AS run ON run.run_id = arm.run_id)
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

    /// Records a finished run, writes its transcripts, and prunes old ones. The run is
    /// validated by the command that records it (`RecordEvalRun`); the schema's checks still
    /// refuse rows out of bounds.
    ///
    /// # Errors
    ///
    /// Returns a storage or filesystem error; nothing is recorded when the rows can't be, and
    /// the transcripts written for them are removed.
    pub fn record_eval_run(&mut self, record: &EvalRunRecord) -> Result<(), LibraryError> {
        let root = self.transcripts_root();
        std::fs::create_dir_all(&root).map_err(|source| LibraryError::Write {
            path: root.clone(),
            source,
        })?;
        // Files are written first, so a row never names a missing file. Each is new (a run id
        // names its files), so when the transaction fails every file written is this run's
        // and is removed; one left by a crash before the commit names no row and goes at the
        // next sweep.
        let mut written = Vec::new();
        let recorded = write_transcripts(&root, record, &mut written)
            .and_then(|files| self.commit_eval_run(record, &files));
        if let Err(error) = recorded {
            for path in &written {
                let _ = std::fs::remove_file(path);
            }
            return Err(error);
        }
        self.sweep_transcripts(&root);
        Ok(())
    }

    fn commit_eval_run(
        &mut self,
        record: &EvalRunRecord,
        files: &TranscriptFiles,
    ) -> Result<(), LibraryError> {
        let transaction = self
            .connection
            .transaction()
            .map_err(|source| sqlite_error("begin eval run", source))?;
        transaction
            .execute(
                "INSERT INTO eval_runs
                     (run_id, resource_id, started_at_ms, finished_at_ms, trigger, status, started_by)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    record.run_id.as_str(),
                    record.resource_id.as_str(),
                    record.started_at_ms,
                    record.finished_at_ms,
                    record.trigger.wire_value(),
                    record.status.wire_value(),
                    record.started_by.as_deref()
                ],
            )
            .map_err(|source| sqlite_error("insert eval run", source))?;
        insert_arms(&transaction, record, files)?;
        // Only the newest transcript per (Resource, arm, harness, case) is kept.
        transaction
            .prepare_cached(
                "UPDATE eval_trials SET transcript_file = NULL, transcript_bytes = 0
                 WHERE transcript_file IS NOT NULL AND run_id <> ?2
                   AND run_id IN (SELECT run_id FROM eval_runs WHERE resource_id = ?1)
                   AND EXISTS (SELECT 1 FROM eval_trials AS newer
                               WHERE newer.run_id = ?2 AND newer.arm = eval_trials.arm
                                 AND newer.harness = eval_trials.harness
                                 AND newer.case_id = eval_trials.case_id)",
            )
            .and_then(|mut statement| {
                statement.execute(params![record.resource_id.as_str(), record.run_id.as_str()])
            })
            .map_err(|source| sqlite_error("release superseded eval transcripts", source))?;
        prune_over_cap(&transaction, MAX_EVAL_TRANSCRIPT_BYTES)?;
        transaction
            .commit()
            .map_err(|source| sqlite_error("commit eval run", source))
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
                        started_by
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
                                row.get::<_, String>(0)?,
                                row.get::<_, String>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                                row.get::<_, String>(4)?,
                                row.get::<_, String>(5)?,
                                row.get::<_, Option<String>>(6)?,
                            ))
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read eval runs", source))?;
        let ids = json_list(runs.iter().map(|run| run.0.as_str()))?;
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
            .prepare_cached(
                "SELECT run_id, arm, harness, model, harness_version, suite_digest
                 FROM eval_arm_runs WHERE run_id IN (SELECT value FROM json_each(?1))
                 ORDER BY run_id, harness, arm",
            )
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
                |(run_id, resource, started_at_ms, finished_at_ms, trigger, status, started_by)| {
                    Ok(EvalRunRecord {
                        arms: arms.remove(&run_id).unwrap_or_default(),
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

    /// Each skill's newest recorded arm per (arm, harness), with its trials: everything the
    /// overview reads of the runs, however many other skills ran since. An arm whose harness
    /// or suite digest no longer parses is left out, as the overview always skipped it.
    ///
    /// # Errors
    ///
    /// Returns a storage error, or an invalid-data error for a row that can't be read back.
    pub fn eval_latest_arms(&self) -> Result<Vec<LatestEvalArm>, LibraryError> {
        let mut trials = trials_by_arm(
            &self.connection,
            concat!(
                latest_arms!(),
                " SELECT ",
                trial_columns!(),
                " FROM latest JOIN eval_trials AS trial
                   ON trial.run_id = latest.run_id AND trial.arm = latest.arm
                  AND trial.harness = latest.harness
                 ORDER BY trial.run_id, trial.arm, trial.harness, trial.case_id, trial.trial_no"
            ),
            [],
        )?;
        let rows = self
            .connection
            .prepare_cached(concat!(
                latest_arms!(),
                " SELECT run_id, arm, harness, model, harness_version, suite_digest,
                         resource_id, finished_at_ms, started_by
                  FROM latest ORDER BY resource_id, harness, arm"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([], |row| {
                        Ok((
                            arm_row(row)?,
                            row.get::<_, String>(6)?,
                            row.get::<_, i64>(7)?,
                            row.get::<_, Option<String>>(8)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|source| sqlite_error("read latest eval arms", source))?;
        let mut latest = Vec::with_capacity(rows.len());
        for (row, resource, finished_at_ms, started_by) in rows {
            let run_id = EvalRunId::try_new(row.run_id.clone()).map_err(validation)?;
            if let Some(arm) = arm_record(row, &mut trials)? {
                latest.push(LatestEvalArm {
                    resource_id: ResourceId::try_new(resource).map_err(validation)?,
                    run_id,
                    started_by,
                    finished_at_ms,
                    arm,
                });
            }
        }
        Ok(latest)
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
    /// numbered from 1 among the published ones: an unpublished attempt is not a version yet.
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
                                         WHERE attempt.revision_id = revision.revision_id))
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
}

/// The arm in a row's first six columns: run, arm, harness, model, harness version, digest.
fn arm_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArmRow> {
    Ok(ArmRow {
        run_id: row.get(0)?,
        arm: row.get(1)?,
        harness: row.get(2)?,
        model: row.get(3)?,
        harness_version: row.get(4)?,
        suite_digest: row.get(5)?,
    })
}

/// Trials keyed by their (run, arm, harness).
type TrialsByArm = HashMap<(String, String, String), Vec<EvalTrialRecord>>;

/// `row`'s arm with its trials, taken from `trials`; `None` when its harness or suite digest
/// no longer parses.
fn arm_record(
    row: ArmRow,
    trials: &mut TrialsByArm,
) -> Result<Option<EvalArmRecord>, LibraryError> {
    let (Ok(harness), Ok(suite_digest)) = (
        HarnessId::parse(&row.harness),
        SuiteDigest::try_new(row.suite_digest),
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
        harness_version: row.harness_version,
        suite_digest,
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
                        (
                            row.get::<_, String>(3)?,
                            row.get::<_, u32>(4)?,
                            row.get::<_, String>(5)?,
                            row.get::<_, Option<i64>>(6)?,
                            row.get::<_, Option<i64>>(7)?,
                            row.get::<_, u32>(8)?,
                            row.get::<_, i64>(9)?,
                            row.get::<_, bool>(10)?,
                            row.get::<_, String>(11)?,
                        ),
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

/// One stored trial row: case, trial number, outcome JSON, input and output tokens, commands,
/// duration, whether its transcript is kept, and its steps' JSON.
type TrialRow = (
    String,
    u32,
    String,
    Option<i64>,
    Option<i64>,
    u32,
    i64,
    bool,
    String,
);

fn trial_record(
    (case_id, trial_no, outcome, input, output, commands, duration, kept, steps): TrialRow,
) -> Result<EvalTrialRecord, LibraryError> {
    let tokens = |value: Option<i64>| value.and_then(|value| u64::try_from(value).ok());
    Ok(EvalTrialRecord {
        case_id: CaseId::try_new(case_id).map_err(validation)?,
        trial_no,
        outcome: serde_json::from_str::<TrialOutcome>(&outcome)
            .map_err(|error| invalid("eval outcome", &error.to_string()))?,
        metrics: TrialMetrics {
            input_tokens: tokens(input),
            output_tokens: tokens(output),
            commands,
            duration_ms: u64::try_from(duration).unwrap_or(0),
        },
        transcript: if kept {
            Transcript::Kept
        } else {
            Transcript::NotKept
        },
        steps: serde_json::from_str::<Vec<TryStep>>(&steps)
            .map_err(|error| invalid("eval steps", &error.to_string()))?,
    })
}

/// Each kept transcript's file name and size, by (arm, trial) index.
type TranscriptFiles = BTreeMap<(usize, usize), (String, u64)>;

/// Writes `record`'s transcripts under `root`, each to a new file, and pushes each path to
/// `written` as it is created; returns each file's name and size by (arm, trial) index.
fn write_transcripts(
    root: &Path,
    record: &EvalRunRecord,
    written: &mut Vec<PathBuf>,
) -> Result<TranscriptFiles, LibraryError> {
    let mut files = BTreeMap::new();
    for (arm_index, arm) in record.arms.iter().enumerate() {
        for (trial_index, trial) in arm.trials.iter().enumerate() {
            let Transcript::ToKeep(transcript) = &trial.transcript else {
                continue;
            };
            if transcript.is_empty() {
                continue;
            }
            let name = format!("{}-{arm_index}-{trial_index}.jsonl", record.run_id);
            let path = root.join(&name);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|source| LibraryError::Write {
                    path: path.clone(),
                    source,
                })?;
            written.push(path.clone());
            file.write_all(transcript)
                .and_then(|()| file.sync_all())
                .map_err(|source| LibraryError::Write { path, source })?;
            files.insert((arm_index, trial_index), (name, transcript.len() as u64));
        }
    }
    // The run's row names these files: they and their directory entries are durable before it
    // commits, so a power loss never leaves a row naming an empty or missing file.
    if !files.is_empty() {
        crate::durability::sync_directory(root).map_err(|source| LibraryError::Write {
            path: root.to_path_buf(),
            source,
        })?;
    }
    Ok(files)
}

/// Inserts `record`'s arms and trials; `files` names each kept transcript by (arm, trial) index.
fn insert_arms(
    transaction: &rusqlite::Connection,
    record: &EvalRunRecord,
    files: &TranscriptFiles,
) -> Result<(), LibraryError> {
    let mut insert_arm = transaction
        .prepare_cached(
            "INSERT INTO eval_arm_runs (run_id, arm, harness, model, harness_version, suite_digest)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .map_err(|source| sqlite_error("prepare eval arm insert", source))?;
    let mut insert_trial = transaction
        .prepare_cached(
            "INSERT INTO eval_trials (run_id, arm, harness, case_id, trial_no, outcome,
                 outcome_json, input_tokens, output_tokens, commands, duration_ms,
                 transcript_file, transcript_bytes, steps_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )
        .map_err(|source| sqlite_error("prepare eval trial insert", source))?;
    let stored = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    for (arm_index, arm) in record.arms.iter().enumerate() {
        insert_arm
            .execute(params![
                record.run_id.as_str(),
                arm.arm.wire_value(),
                arm.harness.wire_value(),
                arm.model,
                arm.harness_version,
                arm.suite_digest.as_str()
            ])
            .map_err(|source| sqlite_error("insert eval arm", source))?;
        for (trial_index, trial) in arm.trials.iter().enumerate() {
            let outcome_json = serde_json::to_string(&trial.outcome)
                .map_err(|error| LibraryError::Invalid(error.to_string()))?;
            let steps_json = serde_json::to_string(&trial.steps)
                .map_err(|error| LibraryError::Invalid(error.to_string()))?;
            let file = files.get(&(arm_index, trial_index));
            insert_trial
                .execute(params![
                    record.run_id.as_str(),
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
                ])
                .map_err(|source| sqlite_error("insert eval trial", source))?;
        }
    }
    Ok(())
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
}

#[cfg(any(test, feature = "test-support"))]
impl LibraryStore {
    /// Records `run` against its skill's head with deterministic ids and times (the `index`th
    /// run starts an hour after the one before, from 2026-01-01).
    ///
    /// # Errors
    ///
    /// Returns an invalid-data error for an unknown skill, case id or outcome word, or a
    /// storage error when the run can't be written.
    pub fn record_fixture_eval_run(
        &mut self,
        index: usize,
        run: &FixtureEvalRun,
    ) -> Result<(), LibraryError> {
        use domain::eval_result::{GraderFailure, InfrastructureReason};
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
        let mut trials = Vec::new();
        for (case, outcomes) in &run.cases {
            for (trial, outcome) in outcomes.iter().enumerate() {
                let outcome_word = outcome.clone();
                let outcome = match outcome.as_str() {
                    "pass" => TrialOutcome::Pass,
                    "fail" => TrialOutcome::Fail {
                        failed: vec![GraderFailure {
                            check: "the skill loads".to_owned(),
                            observed: "the skill didn't load".to_owned(),
                        }],
                    },
                    "infrastructure" => TrialOutcome::Infrastructure {
                        reason: InfrastructureReason::TimedOut { seconds: 300 },
                    },
                    other => {
                        return Err(LibraryError::Invalid(format!(
                            "unknown trial outcome {other:?}"
                        )));
                    }
                };
                trials.push(EvalTrialRecord {
                    case_id: CaseId::try_new(case.as_str()).map_err(validation)?,
                    trial_no: u32::try_from(trial + 1).unwrap_or(u32::MAX),
                    outcome,
                    metrics: TrialMetrics {
                        input_tokens: Some(18_000),
                        output_tokens: Some(400),
                        commands: 0,
                        duration_ms: 12_000,
                    },
                    transcript: Transcript::NotKept,
                    steps: fixture_steps(&run.resource, &outcome_word),
                });
            }
        }
        let started_at_ms =
            1_767_225_600_000 + i64::try_from(index).unwrap_or(0).saturating_mul(3_600_000);
        let run_id = EvalRunId::try_new(format!("fixture-run-{index}")).map_err(validation)?;
        let suite_digest =
            SuiteDigest::try_new(format!("sha256:{}", "0".repeat(64))).map_err(validation)?;
        self.record_eval_run(&EvalRunRecord {
            run_id,
            resource_id,
            started_at_ms,
            finished_at_ms: started_at_ms + 180_000,
            trigger: EvalTrigger::Manual,
            started_by: None,
            status: EvalRunStatus::Done,
            arms: vec![EvalArmRecord {
                arm: Arm::Revision(head),
                harness: run.harness,
                model: run.model.clone(),
                harness_version: run.harness_version.clone(),
                suite_digest,
                trials,
            }],
        })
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
