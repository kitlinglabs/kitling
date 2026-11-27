//! The stored shape of eval runs: storage counts, the engine classifies
//! (docs/evals-plan.md, Storage and Engine).

use domain::eval_result::{Arm, CaseCounts, TrialMetrics, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{CaseId, SuiteDigest};
use domain::harness::HarnessId;
use domain::identifiers::{BundleDigest, ResourceId};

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
    /// 1-based within its (arm, harness, case).
    pub trial_no: u32,
    pub outcome: TrialOutcome,
    pub metrics: TrialMetrics,
    pub transcript: Transcript,
    /// What the try did, for the try viewer (bounded).
    pub steps: Vec<crate::eval_trial::TryStep>,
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
    pub model: String,
    pub harness_version: String,
    pub suite_digest: SuiteDigest,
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

/// The newest recorded arm of one skill on one (arm, harness), with when its run finished: what
/// the Evals overview reads, whatever other skills ran since.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LatestEvalArm {
    pub resource_id: ResourceId,
    /// The run it was recorded in.
    pub run_id: EvalRunId,
    /// Who started that run (`agent:<name>`); `None` for the user's own runs.
    pub started_by: Option<String>,
    pub finished_at_ms: i64,
    pub arm: EvalArmRecord,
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
    pub finished_at_ms: i64,
    pub trigger: EvalTrigger,
    /// The agent that started it (`agent:<name>`) for an [`EvalTrigger::Agent`] run, so the
    /// Evals page can say "Started by Claude Code"; `None` for the user's own runs.
    pub started_by: Option<String>,
    pub status: EvalRunStatus,
    pub arms: Vec<EvalArmRecord>,
}

impl EvalRunRecord {
    /// Checks the record's bounds before it is stored.
    ///
    /// # Errors
    ///
    /// Returns what is wrong: times out of order, or too many trials.
    pub fn validate(&self) -> Result<(), InvalidEvalRun> {
        if self.started_at_ms < 0 || self.finished_at_ms < self.started_at_ms {
            return Err(InvalidEvalRun::TimesOutOfOrder);
        }
        let trials: usize = self.arms.iter().map(|arm| arm.trials.len()).sum();
        if trials > MAX_TRIALS_PER_RUN {
            return Err(InvalidEvalRun::TooManyTrials { trials });
        }
        Ok(())
    }
}

/// Why a run can't be stored.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidEvalRun {
    #[error("the run's times are out of order")]
    TimesOutOfOrder,
    #[error("the run has {trials} trials; at most {MAX_TRIALS_PER_RUN} are kept")]
    TooManyTrials { trials: usize },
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
