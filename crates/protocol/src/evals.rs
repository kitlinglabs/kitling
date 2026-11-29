//! The eval loop's requests (docs/mcp-agent-ux-plan.md, Phase 5): plan, start, wait on, stop
//! and read an eval run of a Library skill, and read or change its suite.
//!
//! A run takes minutes, longer than a client's request timeout, so it starts and returns its
//! `run_id` at once, and `eval_status` long-polls it for at most [`MAX_EVAL_WAIT_SECONDS`].
//! Runs execute in the host serving the Library (the Kitling app), never in a short-lived
//! `kitling` process, so a later request from a new process finds the run.

use domain::eval_run::EvalRunId;
use domain::eval_suite::{CaseFixture, CaseId};
use domain::eval_suite_reader::{DraftCase, DraftKind, FileCheck};
use domain::harness::HarnessId;
use domain::identifiers::RevisionId;
use serde::{Deserialize, Serialize};

use crate::response::{ErrorBody, ErrorCode, WaitingDto};

/// The longest `eval_status` waits for a run to move before it answers.
pub const MAX_EVAL_WAIT_SECONDS: u32 = 50;

/// The most trials per case and version a request may ask for.
pub const MAX_EVAL_TRIALS: u32 = 10;

/// The most fixtures one task case an `eval_suite_save` adds may carry.
pub const MAX_CASE_FIXTURES: usize = 20;

/// The most bytes of one fixture's `content` an `eval_suite_save` takes.
pub const MAX_FIXTURE_BYTES: usize = 64 * 1024;

/// The most file checks one task case an `eval_suite_save` adds may carry.
pub const MAX_CASE_CHECKS: usize = 20;

/// What a planned or started run tests: a skill, the version under test, where, and how much.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalRunFields {
    /// The skill, by slug or id.
    pub skill: String,
    /// The version under test: an unpublished version (an attempt), or absent for the
    /// published version. An attempt is compared with the published version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<String>,
    /// The harnesses to run on; the ones set up in Kitling (Set up evals) when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<HarnessId>,
    /// Tuning cases to run; every case when empty. Held-out cases always run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<String>,
    /// Trials per case and version; the suite default when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trials: Option<u32>,
}

/// What a new or changed case checks.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalCaseKind {
    /// The skill should load for this prompt.
    ShouldLoad,
    /// The skill should not load for this prompt.
    ShouldNotLoad,
    /// A task: the skill loads and the reply meets `passes_when` (model-judged), starting from
    /// its `fixtures` and leaving files that pass its `checks`.
    Task,
}

/// A file a task case starts from, copied into the trial workspace before the harness starts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalFixtureDto {
    /// Relative to the workspace, never leaving it.
    pub path: String,
    /// The file's text, at most [`MAX_FIXTURE_BYTES`].
    pub content: String,
}

impl From<&CaseFixture> for EvalFixtureDto {
    fn from(fixture: &CaseFixture) -> Self {
        Self {
            path: fixture.path.as_str().to_owned(),
            content: String::from_utf8_lossy(&fixture.content).into_owned(),
        }
    }
}

/// A check on the files a task trial leaves.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvalFileCheckDto {
    /// The file at `path` (relative to the workspace) exists.
    FileExists { path: String },
    /// Some file's text matches `pattern` (Rust `regex` syntax, unanchored).
    FilesMatch { pattern: String },
}

impl From<&FileCheck> for EvalFileCheckDto {
    fn from(check: &FileCheck) -> Self {
        match check {
            FileCheck::Exists(path) => Self::FileExists {
                path: path.as_str().to_owned(),
            },
            FileCheck::Matches(pattern) => Self::FilesMatch {
                pattern: pattern.as_str().to_owned(),
            },
        }
    }
}

/// One case `eval_cases_draft` drafted: what `eval_suite_save` takes to add it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalDraftedCaseDto {
    pub prompt: String,
    pub kind: EvalCaseKind,
    /// A task's pass criterion, when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes_when: Option<String>,
    /// A task's starting files; none for a `should_load` or `should_not_load` case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<EvalFixtureDto>,
    /// A task's checks on the files it leaves; none for a `should_load` or `should_not_load` case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<EvalFileCheckDto>,
}

impl From<&DraftCase> for EvalDraftedCaseDto {
    fn from(case: &DraftCase) -> Self {
        let trigger = |kind| Self {
            prompt: case.prompt.clone(),
            kind,
            passes_when: None,
            fixtures: Vec::new(),
            checks: Vec::new(),
        };
        match &case.kind {
            DraftKind::ShouldLoad => trigger(EvalCaseKind::ShouldLoad),
            DraftKind::ShouldNotLoad => trigger(EvalCaseKind::ShouldNotLoad),
            DraftKind::Task {
                passes_when,
                fixtures,
                checks,
            } => Self {
                prompt: case.prompt.clone(),
                kind: EvalCaseKind::Task,
                passes_when: passes_when.clone(),
                fixtures: fixtures.iter().map(EvalFixtureDto::from).collect(),
                checks: checks.iter().map(EvalFileCheckDto::from).collect(),
            },
        }
    }
}

/// One case an `eval_suite_save` adds (no `id`) or changes (`id`: its prompt only).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalCaseInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub prompt: String,
    #[serde(default = "should_load")]
    pub kind: EvalCaseKind,
    /// A task's pass criterion, one sentence a model judges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes_when: Option<String>,
    /// A new task's starting files, at most [`MAX_CASE_FIXTURES`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<EvalFixtureDto>,
    /// A new task's checks on the files it leaves, at most [`MAX_CASE_CHECKS`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<EvalFileCheckDto>,
    /// Asks for the case to be held out; only the user marks held-out cases.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

const fn should_load() -> EvalCaseKind {
    EvalCaseKind::ShouldLoad
}

/// Which run `eval_results` reads.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResultsOf {
    Run(EvalRunId),
    /// The newest run of the skill, by slug or id.
    Skill(String),
}

/// An eval request, checked: what the host runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRequest {
    /// Plans a run and starts nothing.
    Plan(CheckedRun),
    /// Starts a run and answers with its id.
    Start(CheckedRun),
    /// Waits up to `wait_seconds` for the run to finish, or with `after`, for more than
    /// `after` trials to have started.
    Status {
        run_id: EvalRunId,
        wait_seconds: u32,
        after: Option<u64>,
    },
    Cancel {
        run_id: EvalRunId,
    },
    Results {
        of: ResultsOf,
        detailed: bool,
    },
    /// One page of a trial's transcript.
    Trial {
        run_id: EvalRunId,
        trial_id: String,
        offset: usize,
    },
    SuiteGet {
        skill: String,
    },
    SuiteSave {
        skill: String,
        if_match: RevisionId,
        cases: Vec<EvalCaseInput>,
        remove: Vec<CaseId>,
    },
    CasesDraft {
        skill: String,
    },
}

/// [`EvalRunFields`] with its ids and counts checked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedRun {
    pub skill: String,
    pub revision_id: Option<RevisionId>,
    pub harnesses: Vec<HarnessId>,
    pub cases: Vec<CaseId>,
    pub trials: Option<u32>,
}

fn usage(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Usage, message)
}

/// A skill selector, which must name something.
///
/// # Errors
///
/// Returns `usage` for an empty selector.
pub fn skill(value: String) -> Result<String, ErrorBody> {
    if value.trim().is_empty() {
        return Err(usage("skill must name a skill by slug or id"));
    }
    Ok(value)
}

/// A run id as a request carries it.
///
/// # Errors
///
/// Returns `usage` for an id that is not a plain identifier.
pub fn run_id(value: String) -> Result<EvalRunId, ErrorBody> {
    EvalRunId::try_new(value).map_err(|error| usage(format!("invalid run_id: {}", error.message)))
}

impl EvalRunFields {
    /// Checks the fields.
    ///
    /// # Errors
    ///
    /// Returns `usage` for an empty skill, a malformed revision or case id, or trials outside
    /// 1 to [`MAX_EVAL_TRIALS`].
    pub fn check(self) -> Result<CheckedRun, ErrorBody> {
        if let Some(trials) = self.trials
            && !(1..=MAX_EVAL_TRIALS).contains(&trials)
        {
            return Err(usage(format!(
                "trials is 1 to {MAX_EVAL_TRIALS}; got {trials}"
            )));
        }
        Ok(CheckedRun {
            skill: skill(self.skill)?,
            revision_id: self
                .revision_id
                .map(|revision| {
                    RevisionId::try_new(revision)
                        .map_err(|error| usage(format!("invalid revision_id: {}", error.message)))
                })
                .transpose()?,
            harnesses: self.harnesses,
            cases: self
                .cases
                .into_iter()
                .map(|case| {
                    CaseId::try_new(case)
                        .map_err(|error| usage(format!("invalid case id: {}", error.message)))
                })
                .collect::<Result<_, _>>()?,
            trials: self.trials,
        })
    }
}

/// A `wait_seconds` within [`MAX_EVAL_WAIT_SECONDS`].
///
/// # Errors
///
/// Returns `usage` past the maximum.
pub fn wait_seconds(seconds: u32) -> Result<u32, ErrorBody> {
    if seconds > MAX_EVAL_WAIT_SECONDS {
        return Err(usage(format!(
            "wait_seconds is at most {MAX_EVAL_WAIT_SECONDS}; got {seconds}"
        )));
    }
    Ok(seconds)
}

/// A harness a run can't use, and why.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CannotRunDto {
    pub harness: HarnessId,
    pub reason: String,
}

/// `data` for `eval_plan` when no harness here can run trials: why each can't.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalNoHarnessDto {
    pub cannot_run: Vec<CannotRunDto>,
    /// Always empty: no harness can run.
    pub harnesses: Vec<HarnessId>,
    /// Always 0.
    pub first_pass_trials: usize,
}

/// How many of a suite's cases a run takes from each split.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalCasesDto {
    pub tuning: usize,
    pub held_out: usize,
}

/// What a run is estimated to spend.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalEstimateDto {
    pub tokens: u64,
    pub tokens_per_trial: u64,
    /// Whether `tokens_per_trial` came from the skill's earlier runs.
    pub from_earlier_runs: bool,
}

/// What the day's agent eval budget has left.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemainingTodayDto {
    pub tokens: u64,
}

/// `data` for `eval_plan`: what a run would test, on which harnesses, and what it would cost.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalPlanDto {
    pub skill: String,
    pub revision_id: String,
    pub baseline_revision_id: Option<String>,
    pub harnesses: Vec<HarnessId>,
    pub cannot_run: Vec<CannotRunDto>,
    pub cases: EvalCasesDto,
    pub trials: u32,
    pub first_pass_trials: usize,
    pub estimate: EvalEstimateDto,
    pub fits_budget: bool,
    pub remaining_today: RemainingTodayDto,
    pub notes: Vec<String>,
    /// What the user has to do in Kitling before an agent can run it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for_you: Vec<WaitingDto>,
}

/// The state of a run `eval_start` just started.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalStartedState {
    Running,
}

/// `data` for `eval_start`: the plan it started, and the run to follow with `eval_status`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalStartedDto {
    #[serde(flatten)]
    pub plan: EvalPlanDto,
    pub run_id: String,
    pub state: EvalStartedState,
    /// The per-run dollar limit (`"2.50"`), `null` when the budget has none.
    pub budget_usd: Option<String>,
}

/// How a finished run ended, in `eval_status`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum EvalFinishedDto {
    /// It ran: its status, trials, and whether it passed the check.
    Ran {
        status: String,
        trials: usize,
        check: String,
    },
    /// It could not be recorded or run (`status` is `failed`).
    Failed { status: String, error: String },
}

/// `data` for `eval_status` of an agent-started run.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalStatusDto {
    pub run_id: String,
    pub skill: String,
    pub started_by: String,
    /// `running`, `failed`, or the finished run's status.
    pub state: String,
    pub trials_started: u64,
    pub started_at: String,
    pub updated_at: String,
    /// The latest trial in words: "trial 3 of 8 · Claude Code".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<EvalFinishedDto>,
    /// What to call next.
    pub next: String,
}

/// A value for the baseline (`old`) and the candidate (`new`).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OldNewDto<T> {
    pub old: T,
    pub new: T,
}

/// One measure of the score (Triggers or Task): the share of graded trials that passed, and
/// how it moved by its own test.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalMeasureDto {
    pub pct: OldNewDto<Option<u32>>,
    /// `same`, `better`, `worse` or `too_close`; `null` when the versions weren't compared.
    pub change: Option<String>,
}

/// The parts a run's score is built from: Triggers and Task, half each. Quality is advice
/// beside the score, never part of it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalScorePartsDto {
    pub triggers: EvalMeasureDto,
    pub task: EvalMeasureDto,
    pub quality_pct: OldNewDto<Option<u32>>,
}

/// One grader a failing trial missed, and what happened instead.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraderMissDto {
    pub grader: String,
    pub reason: String,
}

/// One failing candidate trial of a case.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FailingTrialDto {
    pub trial_id: String,
    pub failed: Vec<GraderMissDto>,
    /// The transcript's tail, in detailed results when transcripts are readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

/// One case of `eval_results` on one harness.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalResultCaseDto {
    pub case_id: String,
    pub kind: String,
    pub harness: HarnessId,
    /// "2 of 3", or `null` when nothing was graded.
    pub baseline: Option<String>,
    pub candidate: Option<String>,
    pub change: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<FailingTrialDto>,
    /// Failing trials left out of `failing`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more_failing: usize,
}

/// The held-out split's totals.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HeldOutResultDto {
    pub cases: usize,
    pub baseline: Option<String>,
    pub candidate: Option<String>,
    pub verdict: String,
}

/// One trial the harness, its login, or Kitling broke.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InfrastructureFailureDto {
    pub harness: HarnessId,
    pub version: String,
    pub reason: String,
    /// The case, unless it is held out from the reader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

/// What a run spent and what the day has left.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalSpendDto {
    pub run_tokens: u64,
    pub spent_today_tokens: u64,
    pub remaining_today_tokens: u64,
}

/// What a tradeoff verdict gave up for its gain.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TradeoffDto {
    pub score_delta: i32,
    pub tokens_per_task_change_pct: i32,
    pub idle_tokens_delta: i32,
}

/// One arm of a run, in detailed results.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalArmDto {
    pub version: String,
    pub harness: HarnessId,
    pub model: String,
    /// The effort the run asked for; absent for the harness's or model's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub harness_version: String,
    pub trials: usize,
}

/// `data` for `eval_results`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalResultsDto {
    pub run_id: String,
    pub skill: String,
    pub status: String,
    pub verdict: String,
    pub check: String,
    pub comparable_with_previous_run: bool,
    pub suite_changed: bool,
    pub revision_id: Option<String>,
    pub baseline_revision_id: Option<String>,
    pub score: OldNewDto<Option<u32>>,
    pub parts: EvalScorePartsDto,
    pub tokens_per_task: OldNewDto<Option<u64>>,
    pub idle_tokens: OldNewDto<Option<u64>>,
    pub tuning_verdict: String,
    pub cases: Vec<EvalResultCaseDto>,
    pub held_out: Option<HeldOutResultDto>,
    pub infrastructure_failures: Vec<InfrastructureFailureDto>,
    pub spend: EvalSpendDto,
    pub notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tradeoff: Option<TradeoffDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_run_id: Option<String>,
    /// Detailed results only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arms: Option<Vec<EvalArmDto>>,
    /// Detailed results only; the inner `None` is the wire `null` of a run with no suite digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite_digest: Option<Option<String>>,
}

/// `data` for `eval_suite_save`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalSuiteSavedDto {
    pub skill: String,
    /// Whether anything was written.
    pub saved: bool,
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    pub etag: String,
    pub waiting_for_you: Vec<WaitingDto>,
}

/// The run holding the eval lane, in a `busy` refusal.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunningEvalDto {
    /// The actor who started it, or `user`.
    pub started_by: String,
    pub skill: String,
    pub trial: Option<usize>,
    pub of: Option<usize>,
    /// Only to the actor who started it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

/// `data` of a `busy` refusal while another eval run holds the lane.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalBusyDto {
    pub running: RunningEvalDto,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_fields_are_checked_before_anything_runs() {
        let fields = |trials, revision: Option<&str>, case: &str| EvalRunFields {
            skill: "haiku-writer".to_owned(),
            revision_id: revision.map(str::to_owned),
            harnesses: Vec::new(),
            cases: vec![case.to_owned()],
            trials,
        };
        let refused = |fields: EvalRunFields| fields.check().err().map(|error| error.message);
        assert_eq!(
            refused(fields(Some(0), None, "asks")).as_deref(),
            Some("trials is 1 to 10; got 0")
        );
        assert_eq!(
            refused(fields(Some(11), None, "asks")).as_deref(),
            Some("trials is 1 to 10; got 11")
        );
        assert!(
            refused(fields(None, Some(" "), "asks"))
                .is_some_and(|message| message.starts_with("invalid revision_id")),
        );
        assert!(
            refused(fields(None, None, "../up"))
                .is_some_and(|message| message.starts_with("invalid case id")),
        );
        assert_eq!(
            refused(EvalRunFields {
                skill: " ".to_owned(),
                ..fields(None, None, "asks")
            })
            .as_deref(),
            Some("skill must name a skill by slug or id")
        );
        assert_eq!(
            fields(Some(3), None, "asks").check().map(|run| run.trials),
            Ok(Some(3))
        );
        assert_eq!(wait_seconds(50), Ok(50));
        assert_eq!(
            wait_seconds(51).err().map(|error| error.message).as_deref(),
            Some("wait_seconds is at most 50; got 51")
        );
    }
}
