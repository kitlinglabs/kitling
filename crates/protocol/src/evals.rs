//! The eval loop's requests: plan, start, wait on, stop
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

use crate::response::{ErrorBody, WaitingDto};

pub const MAX_EVAL_WAIT_SECONDS: u32 = 50;

pub const MAX_EVAL_TRIALS: u32 = 10;

pub const MAX_CASE_FIXTURES: usize = 20;

pub const MAX_FIXTURE_BYTES: usize = 64 * 1024;

pub const MAX_CASE_CHECKS: usize = 20;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalRunFields {
    pub skill: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<HarnessId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trials: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalCaseKind {
    ShouldLoad,
    ShouldNotLoad,
    Task,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalFixtureDto {
    /// Relative to the workspace, never leaving it.
    pub path: String,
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvalFileCheckDto {
    FileExists { path: String },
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalDraftedCaseDto {
    pub prompt: String,
    pub kind: EvalCaseKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes_when: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<EvalFixtureDto>,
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalCaseInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub prompt: String,
    #[serde(default = "should_load")]
    pub kind: EvalCaseKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passes_when: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fixtures: Vec<EvalFixtureDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<EvalFileCheckDto>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

const fn should_load() -> EvalCaseKind {
    EvalCaseKind::ShouldLoad
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResultsOf {
    Run(EvalRunId),
    Skill(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvalRequest {
    Plan(CheckedRun),
    Start(CheckedRun),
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedRun {
    pub skill: String,
    pub revision_id: Option<RevisionId>,
    pub harnesses: Vec<HarnessId>,
    pub cases: Vec<CaseId>,
    pub trials: Option<u32>,
}

pub fn skill(value: String) -> Result<String, ErrorBody> {
    if value.trim().is_empty() {
        return Err(ErrorBody::usage("skill must name a skill by slug or id"));
    }
    Ok(value)
}

pub fn run_id(value: String) -> Result<EvalRunId, ErrorBody> {
    EvalRunId::try_new(value)
        .map_err(|error| ErrorBody::usage(format!("invalid run_id: {}", error.message)))
}

impl EvalRunFields {
    pub fn check(self) -> Result<CheckedRun, ErrorBody> {
        if let Some(trials) = self.trials
            && !(1..=MAX_EVAL_TRIALS).contains(&trials)
        {
            return Err(ErrorBody::usage(format!(
                "trials is 1 to {MAX_EVAL_TRIALS}; got {trials}"
            )));
        }
        Ok(CheckedRun {
            skill: skill(self.skill)?,
            revision_id: self
                .revision_id
                .map(|revision| {
                    RevisionId::try_new(revision).map_err(|error| {
                        ErrorBody::usage(format!("invalid revision_id: {}", error.message))
                    })
                })
                .transpose()?,
            harnesses: self.harnesses,
            cases: self
                .cases
                .into_iter()
                .map(|case| {
                    CaseId::try_new(case).map_err(|error| {
                        ErrorBody::usage(format!("invalid case id: {}", error.message))
                    })
                })
                .collect::<Result<_, _>>()?,
            trials: self.trials,
        })
    }
}

pub fn wait_seconds(seconds: u32) -> Result<u32, ErrorBody> {
    if seconds > MAX_EVAL_WAIT_SECONDS {
        return Err(ErrorBody::usage(format!(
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalNoHarnessDto {
    pub cannot_run: Vec<CannotRunDto>,
    pub harnesses: Vec<HarnessId>,
    pub first_pass_trials: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalCasesDto {
    pub tuning: usize,
    pub held_out: usize,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalEstimateDto {
    pub tokens: u64,
    pub tokens_per_trial: u64,
    pub from_earlier_runs: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RemainingTodayDto {
    pub tokens: u64,
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for_you: Vec<WaitingDto>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalStartedState {
    Running,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalStartedDto {
    #[serde(flatten)]
    pub plan: EvalPlanDto,
    pub run_id: String,
    pub state: EvalStartedState,
    pub budget_usd: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum EvalFinishedDto {
    Ran {
        status: String,
        trials: usize,
        check: String,
    },
    Failed {
        status: String,
        error: String,
    },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalStatusDto {
    pub run_id: String,
    pub skill: String,
    pub started_by: String,
    pub state: String,
    pub trials_started: u64,
    pub started_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trial: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub of: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<EvalFinishedDto>,
    pub next: String,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct OldNewDto<T> {
    pub old: T,
    pub new: T,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalMeasureDto {
    pub pct: OldNewDto<Option<u32>>,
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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraderMissDto {
    pub grader: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FailingTrialDto {
    pub trial_id: String,
    pub failed: Vec<GraderMissDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalResultCaseDto {
    pub case_id: String,
    pub kind: String,
    pub harness: HarnessId,
    pub baseline: Option<String>,
    pub candidate: Option<String>,
    pub change: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing: Vec<FailingTrialDto>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub more_failing: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HeldOutResultDto {
    pub cases: usize,
    pub baseline: Option<String>,
    pub candidate: Option<String>,
    pub verdict: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InfrastructureFailureDto {
    pub harness: HarnessId,
    pub version: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_out: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalSpendDto {
    pub run_tokens: u64,
    pub spent_today_tokens: u64,
    pub remaining_today_tokens: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TradeoffDto {
    pub score_delta: i32,
    pub tokens_per_task_change_pct: i32,
    pub idle_tokens_delta: i32,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalArmDto {
    pub version: String,
    pub harness: HarnessId,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub harness_version: String,
    pub trials: usize,
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arms: Option<Vec<EvalArmDto>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suite_digest: Option<Option<String>>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct EvalSuiteSavedDto {
    pub skill: String,
    pub saved: bool,
    pub added: Vec<String>,
    pub changed: Vec<String>,
    pub removed: Vec<String>,
    pub etag: String,
    pub waiting_for_you: Vec<WaitingDto>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunningEvalDto {
    pub started_by: String,
    pub skill: String,
    pub trial: Option<usize>,
    pub of: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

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
