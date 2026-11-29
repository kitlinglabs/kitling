//! The stored shape of eval runs: storage counts, the engine classifies
//! (docs/evals-plan.md, Storage and Engine).
//!
//! A run is written as it goes: [`EvalRunBegin`] when it starts (status `running`, with the
//! trials it plans), one [`EvalTrialWrite`] as each trial ends, and [`EvalRunEnd`] when it
//! ends. A run still `running` when its app quit or crashed reads as `interrupted` later; its
//! finished trials count either way.
//!
//! # Reuse key
//!
//! A stored trial's result depends only on what its arm delivered, the case, the harness and
//! its version, the model and the effort; each is stored where it is constant:
//!
//! - the arm row: `delivered_digest` ([`domain::eval_suite::DeliveredDigest`]: the files a
//!   harness receives, `evals/` excluded, with the fields that shape the delivered `SKILL.md`;
//!   one fixed value for the arm without the skill), `harness_version`, `asked_model` (the
//!   model the run asked for; `NULL` for the harness's own default), `asked_effort` (the
//!   effort the run asked for; `NULL` for the harness's or model's own default) and `model` (the
//!   model its trials ran on, what results are compared on with `asked_effort`);
//! - the trial row: `case_digest` ([`domain::eval_suite::EvalCase::digest`]), `model` (the
//!   model the trial ran on: the one the harness reported, else the one asked for; `NULL` when
//!   neither is known, never "default"), `effort` (the effort it was asked to run at, else
//!   `NULL`) and `judge_model` (the model that judged a model-judged case, else `NULL`).
//!
//! A result is reused for (resource, harness, harness version, delivered digest, case digest,
//! model asked for, effort asked for, judge model), and only while the model asked for still runs on the model it
//! ran on (`crate::eval_reuse`). Storage reads the newest trial per (resource, delivered digest,
//! harness, case, trial number) for that lookup, the resource coming from the run.

use domain::eval_result::{Arm, CaseCounts, TrialMetrics, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseDigest, CaseId, DeliveredDigest, EvalEffort, SuiteDigest, TrialKind};
use domain::harness::HarnessId;
use domain::identifiers::{BundleDigest, ResourceId};

use crate::eval_run::EvalCell;

/// The most transcript bytes the Library keeps for all eval trials; the oldest are pruned past
/// it. Transcripts are needed to read why a case failed, and are never logged, exported or
/// synced.
pub const MAX_EVAL_TRANSCRIPT_BYTES: u64 = 64 * 1024 * 1024;

/// The most runs one read returns.
pub const MAX_EVAL_RUNS_PER_READ: usize = 200;

/// The most trials one run may record.
pub const MAX_TRIALS_PER_RUN: usize = 5_000;

/// One trial as stored.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalTrialRecord {
    pub case_id: CaseId,
    /// What kind of trial it was, for estimates.
    pub kind: TrialKind,
    /// 1-based within its (arm, harness, case).
    pub trial_no: u32,
    pub outcome: TrialOutcome,
    pub metrics: TrialMetrics,
    pub transcript: Transcript,
    /// What the try did, for the try viewer (bounded).
    pub steps: Vec<crate::eval_trial::TryStep>,
    /// The case as it ran ([`domain::eval_suite::EvalCase::digest`]): part of the reuse key.
    pub case_digest: CaseDigest,
    /// The model the trial ran on: the one the harness reported, else the one asked for;
    /// `None` when neither is known.
    pub model: Option<String>,
    /// The effort the trial was asked to run at; `None` for the harness's or model's default.
    pub effort: Option<EvalEffort>,
    /// The model that judged it, for a model-judged case; `None` otherwise.
    pub judge_model: Option<String>,
}

impl EvalTrialRecord {
    /// Whether the skill loaded in it, read from its try steps.
    #[must_use]
    pub fn skill_load(&self) -> crate::eval_summary::SkillLoad {
        if self
            .steps
            .iter()
            .any(|step| step.kind == domain::eval_run::TryStepKind::SkillLoaded)
        {
            crate::eval_summary::SkillLoad::Loaded
        } else {
            crate::eval_summary::SkillLoad::NotLoaded
        }
    }
}

/// A trial's raw transcript: the bytes to keep when a run is recorded, and whether the Library
/// still holds them when it is read back. Transcripts are read one at a time, never with a run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Transcript {
    /// Bytes to write when the run is recorded.
    ToKeep(Vec<u8>),
    /// Read back: the Library holds this trial's transcript.
    Kept,
    /// None was recorded, or a newer run or the size cap released it.
    NotKept,
}

impl Transcript {
    /// The transcript a finished trial leaves: its bytes to keep, or none when it has none.
    #[must_use]
    pub fn recorded(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self::NotKept
        } else {
            Self::ToKeep(bytes)
        }
    }
}

/// One arm's trials on one harness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalArmRecord {
    pub arm: Arm,
    pub harness: HarnessId,
    /// The model the arm's trials ran on (the harness's report, else the one asked for), else
    /// `default`: what results are compared on.
    pub model: String,
    /// The model the run asked for; `None` when the harness ran on its own default.
    pub asked_model: Option<String>,
    /// The effort the run asked for; `None` for the harness's or model's default. Results are
    /// compared and reused only at the same effort.
    pub asked_effort: Option<EvalEffort>,
    pub harness_version: String,
    pub suite_digest: SuiteDigest,
    /// What the arm delivered to the harness: part of the reuse key.
    pub delivered_digest: DeliveredDigest,
    pub trials: Vec<EvalTrialRecord>,
}

impl EvalArmRecord {
    /// Counts per case, infrastructure failures kept apart.
    #[must_use]
    pub fn counts(&self) -> std::collections::BTreeMap<CaseId, CaseCounts> {
        let mut counts: std::collections::BTreeMap<CaseId, CaseCounts> =
            std::collections::BTreeMap::new();
        for trial in &self.trials {
            counts
                .entry(trial.case_id.clone())
                .or_default()
                .record(&trial.outcome);
        }
        counts
    }

    /// Input and output tokens over every trial.
    #[must_use]
    pub fn tokens(&self) -> (u64, u64) {
        self.trials.iter().fold((0, 0), |(input, output), trial| {
            (
                input + trial.metrics.input_tokens.unwrap_or(0),
                output + trial.metrics.output_tokens.unwrap_or(0),
            )
        })
    }
}

/// A skill's newest recorded trials on one (arm, harness), from one run.
///
/// They are the cases that run is the newest to have trials of: a partial run shows its cases,
/// and older runs still show the rest. What the Evals overview reads, whatever other skills ran
/// since.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestEvalArm {
    pub resource_id: ResourceId,
    /// The run it was recorded in.
    pub run_id: EvalRunId,
    /// Who started that run (`agent:<name>`); `None` for the user's own runs.
    pub started_by: Option<String>,
    /// When that run started and finished (see [`EvalRunRecord::finished_at_ms`]).
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    /// The arm with only the trials of the cases this run is the newest for.
    pub arm: EvalArmRecord,
}

/// A skill's newest run, as the Evals page reads it while it runs or once it stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestEvalRun {
    pub resource_id: ResourceId,
    pub run_id: EvalRunId,
    /// `Running`, `Interrupted` and `Cancelled` runs haven't run their whole plan.
    pub status: EvalRunStatus,
    /// Trials it recorded.
    pub recorded: u32,
    /// Trials it planned at its start: the first pass, each (arm, harness, case, trial).
    pub planned: Vec<EvalCell>,
}

/// What the Evals overview reads of the runs: the newest trials per cell, and each skill's
/// newest run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LatestEvalResults {
    pub arms: Vec<LatestEvalArm>,
    pub runs: Vec<LatestEvalRun>,
    /// Every run still recorded `running`, of any skill: the ones no eval lane runs were cut
    /// short by a quit or crash, and are marked interrupted (`InterruptEvalRuns`).
    pub running: Vec<EvalRunId>,
}

/// Where one trial is stored: its run, arm, harness, case and number.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialAddress {
    pub run_id: EvalRunId,
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    pub trial_no: u32,
}

/// One run of a skill's suite.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunRecord {
    pub run_id: EvalRunId,
    pub resource_id: ResourceId,
    pub started_at_ms: i64,
    /// When it ended; while it runs, or once interrupted, when its newest trial ended (its
    /// start before any did).
    pub finished_at_ms: i64,
    pub trigger: EvalTrigger,
    /// The agent that started it (`agent:<name>`) for an [`EvalTrigger::Agent`] run, so the
    /// Evals page can say "Started by Claude Code"; `None` for the user's own runs.
    pub started_by: Option<String>,
    pub status: EvalRunStatus,
    pub arms: Vec<EvalArmRecord>,
    /// The cells the run reused from earlier runs instead of running ([`EvalRunBegin::reused`]):
    /// its results count them, read from the stored results by what each arm delivered.
    pub reused: Vec<EvalCell>,
}

/// A run as it starts (`BeginEvalRun`): recorded `running`, with the trials it plans.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunBegin {
    pub run_id: EvalRunId,
    pub resource_id: ResourceId,
    pub started_at_ms: i64,
    pub trigger: EvalTrigger,
    /// The agent that started it (`agent:<name>`); `None` for the user's own runs.
    pub started_by: Option<String>,
    /// The first pass's trials, in the order they run.
    pub planned: Vec<EvalCell>,
    /// The cells it reuses from earlier runs instead of running them (`engine::eval_reuse`):
    /// what its results count besides its own trials, such as a baseline it didn't run again.
    pub reused: Vec<EvalCell>,
}

impl EvalRunBegin {
    /// Checks the start's bounds before it is stored.
    ///
    /// # Errors
    ///
    /// Returns what is wrong: a time before 1970, or too many planned or reused trials.
    pub const fn validate(&self) -> Result<(), InvalidEvalRun> {
        if self.started_at_ms < 0 {
            return Err(InvalidEvalRun::TimesOutOfOrder);
        }
        if self.planned.len() > MAX_TRIALS_PER_RUN {
            return Err(InvalidEvalRun::TooManyTrials {
                trials: self.planned.len(),
            });
        }
        if self.reused.len() > MAX_TRIALS_PER_RUN {
            return Err(InvalidEvalRun::TooManyTrials {
                trials: self.reused.len(),
            });
        }
        Ok(())
    }
}

/// The arm a trial ran in, as its arm row stores it: constant for the run's (arm, harness).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalArmKey {
    pub arm: Arm,
    pub harness: HarnessId,
    /// The model its first trial ran on, else `default`.
    pub model: String,
    /// The model the run asked for; `None` for the harness's own default.
    pub asked_model: Option<String>,
    /// The effort the run asked for; `None` for the harness's or model's default.
    pub asked_effort: Option<EvalEffort>,
    pub harness_version: String,
    pub suite_digest: SuiteDigest,
    pub delivered_digest: DeliveredDigest,
}

/// One finished trial of a running run (`RecordEvalTrial`), with its arm: stored at once,
/// with its transcript, so a stopped, crashed or quit run keeps it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalTrialWrite {
    pub run_id: EvalRunId,
    /// When the trial ended.
    pub ended_at_ms: i64,
    pub arm: EvalArmKey,
    pub trial: EvalTrialRecord,
}

impl EvalTrialWrite {
    /// Checks the trial's bounds before it is stored; storage checks it against its run (still
    /// running, started before it ended, under [`MAX_TRIALS_PER_RUN`]).
    ///
    /// # Errors
    ///
    /// Returns [`InvalidEvalRun::TimesOutOfOrder`] for a time before 1970.
    pub const fn validate(&self) -> Result<(), InvalidEvalRun> {
        if self.ended_at_ms < 0 {
            return Err(InvalidEvalRun::TimesOutOfOrder);
        }
        Ok(())
    }
}

/// How a running run ended (`FinishEvalRun`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunEnd {
    pub run_id: EvalRunId,
    pub finished_at_ms: i64,
    /// `Done`, `Cancelled` or `Failed`.
    pub status: EvalRunStatus,
}

impl EvalRunEnd {
    /// Checks the end before it is stored; storage checks it ends after its run started.
    ///
    /// # Errors
    ///
    /// Returns what is wrong: a time before 1970, or a status that isn't an end.
    pub const fn validate(&self) -> Result<(), InvalidEvalRun> {
        if self.finished_at_ms < 0 {
            return Err(InvalidEvalRun::TimesOutOfOrder);
        }
        match self.status {
            EvalRunStatus::Done | EvalRunStatus::Cancelled | EvalRunStatus::Failed => Ok(()),
            EvalRunStatus::Running | EvalRunStatus::Interrupted => {
                Err(InvalidEvalRun::NotAnEnd(self.status))
            }
        }
    }
}

/// Why a run, a trial or an end can't be stored.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidEvalRun {
    #[error("the run's times are out of order")]
    TimesOutOfOrder,
    #[error("the run has {trials} trials; at most {MAX_TRIALS_PER_RUN} are kept")]
    TooManyTrials { trials: usize },
    #[error("a run doesn't end as {}", .0.wire_value())]
    NotAnEnd(EvalRunStatus),
}

/// A skill of the Library, as the Evals page reads it: a card when its head Revision has
/// `evals/` cases or it has runs ([`Self::listed`]), otherwise a skill an eval can be added to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalSkill {
    pub resource_id: ResourceId,
    pub name: String,
    /// Whether the head Revision has an `evals/` folder.
    pub has_suite: bool,
    /// Whether any run of it was recorded.
    pub ran: bool,
    /// The skill's Revisions, newest first, each with its version number ("v6"); at most
    /// [`MAX_EVAL_VERSIONS`].
    pub versions: Vec<EvalVersion>,
    /// The user's checks.
    pub checks: EvalChecks,
    /// Whether an update from its source waits, and why.
    pub update_waiting: Option<crate::upstream::PauseReason>,
    /// Whether it came from a source: an `evals/` folder Kitling can't read is then the
    /// source's own format, not the person's to fix.
    pub from_source: bool,
}

impl EvalSkill {
    /// Whether the Evals page lists it as a card: its head has `evals/` cases, or it ran.
    #[must_use]
    pub const fn listed(&self) -> bool {
        self.has_suite || self.ran
    }

    /// The head Revision.
    #[must_use]
    pub fn head(&self) -> Option<&EvalVersion> {
        self.versions.first()
    }

    /// The Revision before the head, the default baseline.
    #[must_use]
    pub fn previous(&self) -> Option<&EvalVersion> {
        self.versions.get(1)
    }
}

/// One Revision of a listed skill.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalVersion {
    pub revision_id: domain::identifiers::RevisionId,
    /// 1 for the first Revision.
    pub number: u32,
}

/// The most versions listed per skill (the sparkline's points).
pub const MAX_EVAL_VERSIONS: usize = 12;

/// A Revision with its verified bytes, to deliver into a trial home.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRevision {
    pub revision: domain::revision::ResourceRevision,
    pub files: Vec<(domain::resource::ResourceFile, Vec<u8>)>,
}

/// Whether one of the user's per-skill checks is on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CheckSwitch {
    #[default]
    Off,
    On,
}

impl CheckSwitch {
    /// Whether it is on.
    #[must_use]
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

impl From<bool> for CheckSwitch {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// The user's checks for one skill: decisions, so Clear eval results keeps them.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvalChecks {
    /// Run the regression tests on the new head after a save.
    pub on_save: CheckSwitch,
    /// Test an incoming update before it becomes the head.
    pub before_update: CheckSwitch,
    /// The head the user chose to keep after a check found it worse.
    pub kept_revision: Option<domain::identifiers::RevisionId>,
}

/// A followed skill's update that waits: the source's files at its pin, not yet the head.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalIncoming {
    /// The bundle digest of the incoming files, which names this version until it applies.
    pub baseline_digest: BundleDigest,
    /// Why it waits.
    pub paused: Option<crate::upstream::PauseReason>,
    pub files: Vec<domain::upstream::UpstreamFile>,
}

/// What agent-started eval runs spent: tokens, and US dollars in millionths where a harness
/// reported a cost (docs/mcp-agent-ux-plan.md, 5.4).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AgentEvalSpend {
    pub tokens: u64,
    /// `None` when no harness reported a cost.
    pub usd_micros: Option<u64>,
}

/// One agent-started run's spend so far on one local day, keyed by (day, actor, run). Recording
/// it again replaces it, so a run reports its running totals and a retry counts once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentEvalSpendEntry {
    /// The local calendar day, `YYYY-MM-DD`.
    pub day: String,
    /// Who started the run, such as `agent:claude-code`.
    pub actor: String,
    pub run_id: EvalRunId,
    pub spent: AgentEvalSpend,
    pub recorded_at_ms: i64,
}
