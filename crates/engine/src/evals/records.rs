//! The stored shape of eval runs: storage counts, the engine classifies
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
//! model asked for, effort asked for, judge model), and only while the model asked for still
//! runs on the model it ran on (`crate::eval_reuse`). Storage reads the newest trial per
//! (resource, delivered digest, harness, case, trial number) for that lookup, the resource
//! coming from the run.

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

pub const MAX_EVAL_RUNS_PER_READ: usize = 200;

pub const MAX_TRIALS_PER_RUN: usize = 5_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalTrialRecord {
    pub case_id: CaseId,
    pub kind: TrialKind,
    pub trial_no: u32,
    pub outcome: TrialOutcome,
    pub metrics: TrialMetrics,
    pub transcript: Transcript,
    pub steps: Vec<crate::eval_trial::TryStep>,
    pub case_digest: CaseDigest,
    pub model: Option<String>,
    pub effort: Option<EvalEffort>,
    /// The model that judged it, for a model-judged case; `None` otherwise.
    pub judge_model: Option<String>,
}

impl EvalTrialRecord {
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
    ToKeep(Vec<u8>),
    Kept,
    NotKept,
}

impl Transcript {
    #[must_use]
    pub fn recorded(bytes: Vec<u8>) -> Self {
        if bytes.is_empty() {
            Self::NotKept
        } else {
            Self::ToKeep(bytes)
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalArmRecord {
    pub arm: Arm,
    pub harness: HarnessId,
    pub model: String,
    pub asked_model: Option<String>,
    pub asked_effort: Option<EvalEffort>,
    pub harness_version: String,
    pub suite_digest: SuiteDigest,
    pub delivered_digest: DeliveredDigest,
    pub trials: Vec<EvalTrialRecord>,
}

impl EvalArmRecord {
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
    pub run_id: EvalRunId,
    pub started_by: Option<String>,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub arm: EvalArmRecord,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestEvalRun {
    pub resource_id: ResourceId,
    pub run_id: EvalRunId,
    pub status: EvalRunStatus,
    pub recorded: u32,
    pub planned: Vec<EvalCell>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LatestEvalResults {
    pub arms: Vec<LatestEvalArm>,
    pub runs: Vec<LatestEvalRun>,
    /// Every run still recorded `running`, of any skill: the ones no eval lane runs were cut
    /// short by a quit or crash, and are marked interrupted (`InterruptEvalRuns`).
    pub running: Vec<EvalRunId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrialAddress {
    pub run_id: EvalRunId,
    pub arm: Arm,
    pub harness: HarnessId,
    pub case_id: CaseId,
    pub trial_no: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunRecord {
    pub run_id: EvalRunId,
    pub resource_id: ResourceId,
    pub started_at_ms: i64,
    pub finished_at_ms: i64,
    pub trigger: EvalTrigger,
    pub started_by: Option<String>,
    pub status: EvalRunStatus,
    pub arms: Vec<EvalArmRecord>,
    /// The cells the run reused from earlier runs instead of running ([`EvalRunBegin::reused`]):
    /// its results count them, read from the stored results by what each arm delivered.
    pub reused: Vec<EvalCell>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunBegin {
    pub run_id: EvalRunId,
    pub resource_id: ResourceId,
    pub started_at_ms: i64,
    pub trigger: EvalTrigger,
    pub started_by: Option<String>,
    pub planned: Vec<EvalCell>,
    /// The cells it reuses from earlier runs instead of running them (`engine::eval_reuse`):
    /// what its results count besides its own trials, such as a baseline it didn't run again.
    pub reused: Vec<EvalCell>,
}

impl EvalRunBegin {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalArmKey {
    pub arm: Arm,
    pub harness: HarnessId,
    pub model: String,
    pub asked_model: Option<String>,
    pub asked_effort: Option<EvalEffort>,
    pub harness_version: String,
    pub suite_digest: SuiteDigest,
    pub delivered_digest: DeliveredDigest,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalTrialWrite {
    pub run_id: EvalRunId,
    pub ended_at_ms: i64,
    pub arm: EvalArmKey,
    pub trial: EvalTrialRecord,
}

impl EvalTrialWrite {
    pub const fn validate(&self) -> Result<(), InvalidEvalRun> {
        if self.ended_at_ms < 0 {
            return Err(InvalidEvalRun::TimesOutOfOrder);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRunEnd {
    pub run_id: EvalRunId,
    pub finished_at_ms: i64,
    pub status: EvalRunStatus,
}

impl EvalRunEnd {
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
    pub has_suite: bool,
    pub ran: bool,
    pub versions: Vec<EvalVersion>,
    pub checks: EvalChecks,
    pub update_waiting: Option<crate::upstream::PauseReason>,
    /// Whether it came from a source: an `evals/` folder Kitling can't read is then not the
    /// person's to fix.
    pub from_source: bool,
}

impl EvalSkill {
    #[must_use]
    pub const fn listed(&self) -> bool {
        self.has_suite || self.ran
    }

    #[must_use]
    pub fn head(&self) -> Option<&EvalVersion> {
        self.versions.first()
    }

    #[must_use]
    pub fn previous(&self) -> Option<&EvalVersion> {
        self.versions.get(1)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalVersion {
    pub revision_id: domain::identifiers::RevisionId,
    pub number: u32,
}

pub const MAX_EVAL_VERSIONS: usize = 12;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalRevision {
    pub revision: domain::revision::ResourceRevision,
    pub files: Vec<(domain::resource::ResourceFile, Vec<u8>)>,
}

pub type EvalRevisionBatch = Vec<(
    domain::identifiers::RevisionId,
    Result<EvalRevision, String>,
)>;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CheckSwitch {
    #[default]
    Off,
    On,
}

impl CheckSwitch {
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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvalChecks {
    /// Run the regression tests on the new head after a save.
    pub on_save: CheckSwitch,
    pub before_update: CheckSwitch,
    pub kept_revision: Option<domain::identifiers::RevisionId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalIncoming {
    pub baseline_digest: BundleDigest,
    pub paused: Option<crate::upstream::PauseReason>,
    pub files: Vec<domain::upstream::UpstreamFile>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct EvalSpend {
    pub tokens: u64,
    /// What harnesses said it cost; `None` when none did.
    pub usd_micros: Option<u64>,
}

pub const MICROS_PER_CENT: u64 = 10_000;

/// Millionths of a dollar in dollars and whole cents, rounded down: "2.50".
#[must_use]
pub fn usd_text(micros: u64) -> String {
    let cents = micros / MICROS_PER_CENT;
    format!("{}.{:02}", cents / 100, cents % 100)
}

impl std::ops::AddAssign for EvalSpend {
    fn add_assign(&mut self, other: Self) {
        self.tokens = self.tokens.saturating_add(other.tokens);
        if let Some(cost) = other.usd_micros {
            self.usd_micros = Some(self.usd_micros.unwrap_or(0).saturating_add(cost));
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentEvalSpendEntry {
    pub day: String,
    pub actor: String,
    pub run_id: EvalRunId,
    pub spent: EvalSpend,
    pub recorded_at_ms: i64,
}
