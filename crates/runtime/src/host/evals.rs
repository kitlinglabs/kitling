//! The eval loop on the protocol (docs/mcp-agent-ux-plan.md, Phase 5): plan, start, wait on,
//! stop and read eval runs, and read or change a skill's suite, for agents and the CLI.
//!
//! # Where runs run
//!
//! A run executes in the host serving the Library, the Kitling app ([`Host::eval_environment`]
//! is set there), never in a short-lived `kitling` process, which would take the run with it.
//! Agent-started runs are kept in [`crate::agent_runs`], so `eval_status` from a new MCP
//! process finds one. A host without an environment (the CLI's own) answers `app_unavailable`
//! for anything that starts harnesses; results and suites read the same everywhere.
//!
//! # Keeping the loop honest (5.3)
//!
//! - An agent sees tuning cases only. Held-out cases run and count toward the verdict, but no
//!   prompt, grader, case id, failure or transcript of one is ever in a reply to an `agent:*`
//!   caller: they appear as counts and a verdict.
//! - The suite always comes from the published version, and both versions of a run use it.
//! - A result says whether the suite changed since the agent's previous run on the skill, and
//!   then that its verdict is not comparable with the earlier one.
//! - An agent may add tuning cases and change or remove the ones it added; held-out cases,
//!   other cases and new held-out cases wait for the user, and a suite an agent wrote alone
//!   runs only once the user holds some cases out.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use domain::eval_result::{Arm, CaseCounts, TrialOutcome};
use domain::eval_run::{EvalRunId, EvalRunStatus, EvalTrigger};
use domain::eval_suite::{
    CaseFixture, CaseId, CaseKind, CaseSplit, DeliveredDigest, EvalCase, EvalSuite, RegexPattern,
    SuiteDigest, TriggerExpectation, WorkspacePath,
};
use domain::eval_suite_reader::{
    DraftCase, DraftKind, FileCheck, SuiteFile, case_added_by, suite_files, with_added_by,
};
use domain::harness::HarnessId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::eval_checks::{CheckResult, EvalRunStart, RunSubject, check_result};
use engine::eval_records::{
    AgentEvalSpend, EvalArmRecord, EvalRevision, EvalRunRecord, TrialAddress,
};
use engine::eval_run::{EvalCell, RunDepth};
use engine::eval_scoring::{RevisionFacts, SecurityLevel, quality_pct};
use engine::eval_statistics::{CaseChange, ChangeVerdict, ComparisonKey, Measure, MeasureChange};
use engine::eval_summary::{
    ArmCounts, CaseMeasures, Comparison, EvalSummary, HarnessRun, SummaryInput, case_measures,
    summarize,
};
use engine::mutations::{LibraryMutation, MutationOutcome};
use engine::operation::{Actor, ActorKind};
use engine::queries::ResourceSelector;
use engine::read_models::ResolvedResource;
use eval_runner::arm::{SkillUnderEval, from_revision, revision_facts};
use protocol::evals::{
    CannotRunDto, CheckedRun, EvalArmDto, EvalBusyDto, EvalCaseInput, EvalCaseKind, EvalCasesDto,
    EvalDraftedCaseDto, EvalEstimateDto, EvalFileCheckDto, EvalFinishedDto, EvalFixtureDto,
    EvalMeasureDto, EvalNoHarnessDto, EvalPlanDto, EvalRequest, EvalResultCaseDto, EvalResultsDto,
    EvalScorePartsDto, EvalSpendDto, EvalStartedDto, EvalStartedState, EvalStatusDto,
    EvalSuiteSavedDto, FailingTrialDto, GraderMissDto, HeldOutResultDto, InfrastructureFailureDto,
    MAX_CASE_CHECKS, MAX_CASE_FIXTURES, MAX_FIXTURE_BYTES, OldNewDto, RemainingTodayDto, ResultsOf,
    RunningEvalDto, TradeoffDto,
};
use protocol::response::{ErrorBody, ErrorCode, Response, WaitingDto, resolved, to_data};
use serde_json::{Value, json};

use super::{Access, Handled, Host, HostError, admit};
use crate::agent_runs::{AgentRun, RunProgress};
use crate::agent_spend::{self, SpendEstimate};
use crate::evals::{EvalError, EvalRunPlan, SkippedHarness};
use crate::preferences::eval_setup::EvalSetup;
use crate::scheduling::eval_lane::{EvalLaneRefusal, RunningRun};

/// Bytes of transcript around a failure that a detailed result carries per failing trial.
pub const EXCERPT_BYTES: usize = 4 * 1024;

/// Bytes of transcript one `eval_trial` page carries.
pub const TRIAL_PAGE_BYTES: usize = 16 * 1024;

/// Failing trials a concise result lists per case; detailed lists them all.
const CONCISE_FAILURES: usize = 2;

/// The runs a result looks through for a run id or an agent's previous run.
const RUNS_READ: usize = engine::eval_records::MAX_EVAL_RUNS_PER_READ;

/// Why an agent reads a held-out case only as counts.
const TUNING_ONLY: &str = "This suite has no held-out cases, so the verdict is on tuning cases \
    only, which you can see; the user can hold some cases out in Kitling → Evals.";

/// The note every result with infrastructure failures carries (docs/evals-plan.md).
const BROKEN_CASE: &str = "Trials that could not run are left out of every count. A case at \
    0% is most often a broken case or harness, not a bad skill: fix the case or the harness \
    before changing the skill.";

/// Whether `actor` is an agent, whom held-out cases are sealed from.
fn is_agent(actor: &Actor) -> bool {
    actor.kind() == ActorKind::Agent
}

/// Whether a recorded `added_by` actor is an agent.
fn added_by_an_agent(by: &str) -> bool {
    Actor::parse(by).is_ok_and(|actor| is_agent(&actor))
}

fn failed(code: ErrorCode, message: impl Into<String>) -> HostError {
    HostError::Failed(ErrorBody::new(code, message))
}

fn answered(code: ErrorCode, message: impl Into<String>, data: Value) -> HostError {
    HostError::Answered(Box::new(Response::failure(
        ErrorBody::new(code, message),
        Some(data),
    )))
}

/// The plain name of a harness: "Claude Code".
fn harness_name(harness: HarnessId) -> &'static str {
    harnesses::spec::display_name(harness)
}

/// What a draft or run before Set up evals is refused with.
pub const NOT_SET_UP: &str = "Set up evals in Kitling first: the user chooses the AI harnesses \
    evals run in and a model for each, in Kitling → Evals";

/// Refuses a run that asks for harnesses Set up evals didn't choose, naming them.
fn refuse_not_set_up(requested: &[HarnessId], setup: &EvalSetup) -> Result<(), HostError> {
    let missing: Vec<&str> = requested
        .iter()
        .filter(|harness| setup.model_for(**harness).is_none())
        .map(|harness| harness_name(*harness))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(failed(
        ErrorCode::SetupRequired,
        format!(
            "{} isn't set up for evals in Kitling; evals here run in {}. Leave harnesses out to \
             use those, or ask the user to add it in Kitling → Evals",
            missing.join(" and "),
            setup
                .harnesses()
                .map(harness_name)
                .collect::<Vec<_>>()
                .join(" and ")
        ),
    ))
}

/// The cases a run asks for, with every held-out case, so the verdict always covers them; none
/// (every case) when it asks for none.
fn run_cases(requested: &[CaseId], held_out: &[&EvalCase]) -> Vec<CaseId> {
    if requested.is_empty() {
        return Vec::new();
    }
    let mut cases = requested.to_vec();
    cases.extend(
        held_out
            .iter()
            .map(|case| case.id.clone())
            .filter(|id| !requested.contains(id)),
    );
    cases
}

/// The first of `requested` that `actor` can't run: a case `suite` lacks, or for an agent, from
/// whom held-out cases are sealed, any case but the `tuning` ones.
fn unknown_case<'a>(
    requested: &'a [CaseId],
    suite: &EvalSuite,
    tuning: &[&EvalCase],
    actor: &Actor,
) -> Option<&'a CaseId> {
    let sealed = is_agent(actor);
    requested.iter().find(|case| {
        let known = if sealed {
            tuning.iter().any(|tuning| &tuning.id == *case)
        } else {
            suite.case(case).is_some()
        };
        !known
    })
}

/// What each harness of a run's `arms` ran on, its version, asked model and asked effort: a
/// reused trial was stored under the same.
type RanOn = (
    String,
    Option<String>,
    Option<domain::eval_suite::EvalEffort>,
);

fn ran_on(arms: &[EvalArmRecord]) -> BTreeMap<HarnessId, RanOn> {
    arms.iter()
        .map(|arm| {
            (
                arm.harness,
                (
                    arm.harness_version.clone(),
                    arm.asked_model.clone(),
                    arm.asked_effort.clone(),
                ),
            )
        })
        .collect()
}

/// Passes out of tries: "2 of 3".
fn counts_text(counts: CaseCounts) -> String {
    format!("{} of {}", counts.passes(), counts.tries())
}

const fn verdict_word(verdict: ChangeVerdict) -> &'static str {
    match verdict {
        ChangeVerdict::Better => "better",
        ChangeVerdict::Worse => "worse",
        ChangeVerdict::Same => "same",
        ChangeVerdict::TooClose => "too_close",
        ChangeVerdict::Tradeoff(_) => "tradeoff",
    }
}

const fn comparison_word(comparison: Comparison) -> &'static str {
    match comparison {
        Comparison::Compared(verdict) => verdict_word(verdict),
        Comparison::NoBaseline => "not_compared",
        Comparison::NotComparable(_) => "not_comparable",
    }
}

const fn measure_word(change: MeasureChange) -> &'static str {
    match change {
        MeasureChange::Same => "same",
        MeasureChange::Better => "better",
        MeasureChange::Worse => "worse",
        MeasureChange::TooClose => "too_close",
    }
}

/// One measure of `summary` for `parts`: its pass rate in each version, and how it moved.
fn measure_dto(summary: &EvalSummary, measure: Measure) -> EvalMeasureDto {
    let part = summary.measure(measure);
    EvalMeasureDto {
        pct: OldNewDto {
            old: part
                .and_then(|part| part.baseline)
                .map(engine::eval_scoring::PassRate::pct),
            new: part.map(|part| part.head.pct()),
        },
        change: part
            .and_then(|part| part.change)
            .map(|change| measure_word(change).to_owned()),
    }
}

const fn change_word(change: CaseChange) -> &'static str {
    match change {
        CaseChange::Improved => "improved",
        CaseChange::Regressed => "regressed",
        CaseChange::Same => "unchanged",
        CaseChange::ChangedNotCertain { .. } => "too_close",
        CaseChange::NotEnoughData => "not_enough_data",
        CaseChange::NoBaseline => "no_baseline",
    }
}

const fn check_word(check: CheckResult) -> &'static str {
    match check {
        CheckResult::NoRegression => "no_regression",
        CheckResult::Regressed => "regressed",
        CheckResult::TooCloseDown { .. } => "too_close_down",
        CheckResult::Unfinished(_) => "unfinished",
        CheckResult::NotCompared => "not_compared",
    }
}

const fn kind_word(case: &EvalCase) -> &'static str {
    match case.kind {
        CaseKind::Trigger {
            expect: TriggerExpectation::ShouldLoad,
        } => "should_load",
        CaseKind::Trigger {
            expect: TriggerExpectation::ShouldNotLoad,
        } => "should_not_load",
        CaseKind::Task { .. } => "task",
    }
}

/// A trial's id as `eval_trial` takes it: `<harness>/<case>/<c|b|n><number>`, for the version
/// under test, the published version it is compared with, or the run without the skill.
fn trial_id(harness: HarnessId, case: &CaseId, role: Role, trial_no: u32) -> String {
    let letter = match role {
        Role::Candidate => 'c',
        Role::Baseline => 'b',
        Role::NoSkill => 'n',
    };
    format!(
        "{}/{}/{letter}{trial_no}",
        harness.wire_value(),
        case.as_str()
    )
}

/// Which version an arm of a run is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Role {
    Candidate,
    Baseline,
    NoSkill,
}

impl Role {
    const fn word(self) -> &'static str {
        match self {
            Self::Candidate => "candidate",
            Self::Baseline => "baseline",
            Self::NoSkill => "no_skill",
        }
    }
}

/// The tail of `bytes` past `start`, as text cut at a character boundary.
fn text_from(bytes: &[u8], start: usize, len: usize) -> (String, usize) {
    let start = start.min(bytes.len());
    let end = (start + len).min(bytes.len());
    let text = String::from_utf8_lossy(&bytes[start..end]).into_owned();
    (text, end)
}

/// A version's files: `(path, bytes)`.
type SkillFiles = Vec<(String, Vec<u8>)>;

/// A plan an agent's request made, with what its reply says.
struct Planned {
    plan: EvalRunPlan,
    resolved: ResolvedResource,
    subject: RevisionId,
    baseline: Option<RevisionId>,
    tuning: usize,
    held_out: usize,
    /// Every case was added by an agent and none is held out: the user has to hold some out
    /// before an agent may run it.
    written_by_agents_alone: bool,
    estimate: SpendEstimate,
    notes: Vec<String>,
}

/// A run read back, with the suite it ran and which arm is which.
struct RunView {
    record: EvalRunRecord,
    skill: String,
    suite: Option<EvalSuite>,
    candidate: Option<RevisionId>,
    baseline: Option<RevisionId>,
    candidate_facts: Option<RevisionFacts>,
    baseline_facts: Option<RevisionFacts>,
    /// The run each of `record`'s reused trials was recorded in: where its transcript is.
    reused_from: BTreeMap<EvalCell, EvalRunId>,
}

impl RunView {
    fn role(&self, arm: &Arm) -> Role {
        match arm {
            Arm::NoSkill => Role::NoSkill,
            Arm::Revision(revision) if Some(revision) == self.baseline.as_ref() => Role::Baseline,
            Arm::Revision(_) => Role::Candidate,
        }
    }

    /// A case's split in the suite it ran; a case the suite no longer explains is held out,
    /// so nothing unknown reaches an agent.
    fn split(&self, case: &CaseId) -> CaseSplit {
        self.suite
            .as_ref()
            .and_then(|suite| suite.case(case))
            .map_or(CaseSplit::HeldOut, |case| case.split)
    }

    fn digest(&self) -> Option<&SuiteDigest> {
        self.record.arms.first().map(|arm| &arm.suite_digest)
    }

    /// Each case's measure: its kind in the suite it ran, else the kind its trials were
    /// recorded as.
    fn measures(&self) -> CaseMeasures {
        let mut measures: CaseMeasures = self
            .record
            .arms
            .iter()
            .flat_map(|arm| &arm.trials)
            .map(|trial| (trial.case_id.clone(), Measure::of(trial.kind)))
            .collect();
        if let Some(suite) = &self.suite {
            measures.extend(case_measures(suite.cases()));
        }
        measures
    }

    /// The summary of the cases `keep` admits: per harness, the candidate against the
    /// baseline, under each arm's own key.
    fn summary(&self, keep: &dyn Fn(&CaseId) -> bool, initial_trials: u32) -> EvalSummary {
        let arm_counts = |role: Role, harness: HarnessId| -> Option<(ComparisonKey, ArmCounts)> {
            let arm = self
                .record
                .arms
                .iter()
                .find(|arm| arm.harness == harness && self.role(&arm.arm) == role)?;
            let mut counts = ArmCounts::default();
            for trial in arm.trials.iter().filter(|trial| keep(&trial.case_id)) {
                counts.record(
                    &trial.case_id,
                    &trial.outcome,
                    &trial.metrics,
                    trial.skill_load(),
                );
            }
            let key = ComparisonKey {
                harness,
                model: arm.model.clone(),
                effort: arm.asked_effort.clone(),
                harness_version: arm.harness_version.clone(),
            };
            (!counts.cases.is_empty()).then_some((key, counts))
        };
        let mut harnesses: Vec<HarnessId> =
            self.record.arms.iter().map(|arm| arm.harness).collect();
        harnesses.dedup();
        let runs = harnesses
            .into_iter()
            .filter_map(|harness| {
                let (key, current) = arm_counts(Role::Candidate, harness)?;
                Some(HarnessRun {
                    key,
                    current,
                    baseline: arm_counts(Role::Baseline, harness),
                    without_skill: arm_counts(Role::NoSkill, harness).map(|(_, counts)| counts),
                })
            })
            .collect();
        summarize(&SummaryInput {
            quality: self
                .candidate_facts
                .as_ref()
                .map(|facts| facts.quality.clone())
                .unwrap_or_default(),
            security: self
                .candidate_facts
                .as_ref()
                .map_or(SecurityLevel::None, |facts| facts.security),
            idle_tokens: self
                .candidate_facts
                .as_ref()
                .and_then(|facts| facts.idle_tokens),
            baseline_idle_tokens: self
                .baseline_facts
                .as_ref()
                .and_then(|facts| facts.idle_tokens),
            runs,
            measures: self.measures(),
            initial_trials,
        })
    }

    /// Trials per case in the first pass: the fewest any candidate case ran.
    fn initial_trials(&self) -> u32 {
        self.record
            .arms
            .iter()
            .flat_map(|arm| arm.counts().into_values())
            .map(|counts| counts.tries() + counts.infrastructure())
            .min()
            .unwrap_or(RunDepth::Standard.most_per_case())
            .max(1)
    }

    /// The run `arm`'s trial `trial_no` of `case_id` on `harness` was recorded in: this one,
    /// or for a reused trial the earlier run it came from.
    fn trial_run(
        &self,
        arm: &Arm,
        harness: HarnessId,
        case_id: &CaseId,
        trial_no: u32,
    ) -> &EvalRunId {
        self.reused_from
            .get(&EvalCell {
                arm: arm.clone(),
                harness,
                case_id: case_id.clone(),
                trial_no,
            })
            .unwrap_or(&self.record.run_id)
    }

    /// Tokens the run spent itself: its reused trials were paid for by earlier runs.
    fn tokens(&self) -> u64 {
        self.record
            .arms
            .iter()
            .flat_map(|arm| arm.trials.iter().map(move |trial| (arm, trial)))
            .filter(|(arm, trial)| {
                self.trial_run(&arm.arm, arm.harness, &trial.case_id, trial.trial_no)
                    == &self.record.run_id
            })
            .map(|(_, trial)| {
                trial.metrics.input_tokens.unwrap_or(0) + trial.metrics.output_tokens.unwrap_or(0)
            })
            .sum()
    }
}

impl Host {
    /// Runs one eval request as `actor`.
    pub(super) fn eval(
        &self,
        request: EvalRequest,
        actor: &Actor,
    ) -> Handled<(Value, Option<String>)> {
        let data = match request {
            EvalRequest::Plan(run) => self.eval_plan(&run, actor)?,
            EvalRequest::Start(run) => self.eval_start(&run, actor)?,
            EvalRequest::Status {
                run_id,
                wait_seconds,
                after,
            } => self.eval_status(&run_id, wait_seconds, after)?,
            EvalRequest::Cancel { run_id } => self.eval_cancel(&run_id, actor)?,
            EvalRequest::Results { of, detailed } => self.eval_results(&of, detailed, actor)?,
            EvalRequest::Trial {
                run_id,
                trial_id,
                offset,
            } => self.eval_trial(&run_id, &trial_id, offset, actor)?,
            EvalRequest::SuiteGet { skill } => self.eval_suite_get(&skill, actor)?,
            EvalRequest::SuiteSave {
                skill,
                if_match,
                cases,
                remove,
            } => self.eval_suite_save(&skill, &if_match, cases, &remove, actor)?,
            EvalRequest::CasesDraft { skill } => self.eval_cases_draft(&skill, actor)?,
        };
        Ok((data, None))
    }

    /// The environment runs start harnesses in, or why this host runs none.
    fn environment(&self) -> Handled<&crate::evals::EvalEnvironment> {
        self.eval_environment.as_ref().ok_or_else(|| {
            failed(
                ErrorCode::AppUnavailable,
                "eval runs happen in the Kitling app, which keeps them going between requests; \
                 open this Library in Kitling, then try again",
            )
        })
    }

    /// Set up evals, or the refusal every draft and run gets before it is saved.
    fn eval_setup(&self) -> Handled<EvalSetup> {
        (self.eval_setup)().ok_or_else(|| failed(ErrorCode::SetupRequired, NOT_SET_UP))
    }

    fn eval_error(error: EvalError) -> HostError {
        match error {
            EvalError::Lane(EvalLaneRefusal::Closed) => {
                failed(ErrorCode::Busy, "the Library is closing; try again")
            }
            EvalError::Library(detail) | EvalError::NotSaved(detail) => {
                failed(ErrorCode::Internal, detail)
            }
            EvalError::NoTests => failed(
                ErrorCode::NotFound,
                "this skill has no eval cases yet: draft some with eval_cases_draft and add \
                 them with eval_suite_save",
            ),
            EvalError::UnknownCase(case) => failed(
                ErrorCode::NotFound,
                format!("there is no tuning case {case}"),
            ),
            EvalError::NoHarness { skipped } => answered(
                ErrorCode::Usage,
                "no harness here can run eval trials",
                json!({ "cannot_run": cannot_run(&skipped) }),
            ),
            other => failed(ErrorCode::Usage, other.to_string()),
        }
    }

    /// The skill `selector` names.
    fn eval_skill(&self, selector: &str, actor: &Actor) -> Handled<ResolvedResource> {
        let resolution = self.command(
            LibraryCommand::ResolveResource {
                generation: self.generation()?,
                selector: ResourceSelector {
                    kind: domain::resource::ResourceKind::Skill,
                    value: selector.to_owned(),
                },
            },
            actor,
        )?;
        let CommandResult::ResourceResolution { resolution, .. } = resolution else {
            return Err(HostError::internal(
                "the engine answered a resolution with another result",
            ));
        };
        Ok(resolved(resolution, selector)?)
    }

    /// One version of a skill with its files.
    fn eval_revision(
        &self,
        resource_id: &ResourceId,
        revision_id: &RevisionId,
        actor: &Actor,
    ) -> Handled<EvalRevision> {
        match self.command(
            LibraryCommand::ReadEvalRevision {
                generation: self.generation()?,
                resource_id: resource_id.clone(),
                revision_id: revision_id.clone(),
            },
            actor,
        )? {
            CommandResult::EvalRevision { revision } => Ok(*revision),
            _ => Err(HostError::internal(
                "the engine answered a revision read with another result",
            )),
        }
    }

    /// The published version's suite, its files, and which of its cases agents added.
    fn published_suite(
        &self,
        resolved: &ResolvedResource,
        actor: &Actor,
    ) -> Handled<(Option<EvalSuite>, SkillFiles)> {
        let revision =
            self.eval_revision(&resolved.resource_id, &resolved.head_revision_id, actor)?;
        let files: Vec<(String, Vec<u8>)> = revision
            .files
            .iter()
            .map(|(file, bytes)| (file.relative_path.clone(), bytes.clone()))
            .collect();
        let skill = from_revision(revision).map_err(|error| {
            failed(
                ErrorCode::Usage,
                format!("the published version's eval cases can't be read: {error}"),
            )
        })?;
        Ok((skill.suite, files))
    }

    fn eval_plan(&self, run: &CheckedRun, actor: &Actor) -> Handled<Value> {
        let planned = match self.plan_for(run, actor)? {
            Ok(planned) => planned,
            // A dry run answers which harnesses can't run rather than failing.
            Err(skipped) => {
                return Ok(to_data(&EvalNoHarnessDto {
                    cannot_run: cannot_run(&skipped),
                    harnesses: Vec::new(),
                    first_pass_trials: 0,
                })?);
            }
        };
        let mut data = self.plan_data(&planned)?;
        if planned.written_by_agents_alone {
            data.waiting_for_you
                .push(held_out_waiting(&planned.resolved.slug));
        }
        Ok(to_data(&data)?)
    }

    /// Plans `run` for `actor`: the version under test (an attempt, or the published version)
    /// against the published version, on the published version's suite. `Ok(Err(_))` names
    /// the harnesses that can't run when none can.
    fn plan_for(
        &self,
        run: &CheckedRun,
        actor: &Actor,
    ) -> Handled<Result<Planned, Vec<SkippedHarness>>> {
        let environment = self.environment()?;
        let setup = self.eval_setup()?;
        refuse_not_set_up(&run.harnesses, &setup)?;
        let resolved = self.eval_skill(&run.skill, actor)?;
        let published = resolved.head_revision_id.clone();
        let subject = run.revision_id.clone().unwrap_or_else(|| published.clone());
        let (suite, files) = self.published_suite(&resolved, actor)?;
        let suite = suite.ok_or_else(|| Self::eval_error(EvalError::NoTests))?;
        let tuning: Vec<&EvalCase> = suite
            .cases()
            .iter()
            .filter(|case| case.split == CaseSplit::Tuning)
            .collect();
        let held_out: Vec<&EvalCase> = suite
            .cases()
            .iter()
            .filter(|case| case.split == CaseSplit::HeldOut)
            .collect();
        if let Some(case) = unknown_case(&run.cases, &suite, &tuning, actor) {
            return Err(Self::eval_error(EvalError::UnknownCase(case.clone())));
        }
        let cases = run_cases(&run.cases, &held_out);
        let views = suite_views(&files);
        let written_by_agents_alone = held_out.is_empty()
            && suite.cases().iter().all(|case| {
                case_added_by(&views, &case.id).is_some_and(|by| added_by_an_agent(&by))
            });
        let start = EvalRunStart {
            resource_id: resolved.resource_id.clone(),
            head: subject.clone(),
            baseline: (subject != published).then(|| published.clone()),
            harnesses: if run.harnesses.is_empty() {
                setup.harnesses().collect()
            } else {
                run.harnesses.clone()
            },
            uplift: false,
            // An agent's explicit `trials` runs exactly that many; without it, a standard run.
            depth: run
                .trials
                .and_then(std::num::NonZeroU32::new)
                .map_or(RunDepth::Standard, RunDepth::Trials),
            trigger: if is_agent(actor) {
                EvalTrigger::Agent
            } else {
                EvalTrigger::Manual
            },
            cases,
            subject: RunSubject::Head,
            cells: engine::eval_run::RunCells::All,
            models: domain::eval_suite::ModelPins::default(),
            stored: engine::eval_checks::StoredResults::Reuse,
        };
        let mut plan = match crate::evals::plan_library_with_suite_of(
            &self.runtime,
            &start,
            &published,
            &setup,
            environment,
        ) {
            Ok(plan) => plan,
            Err(EvalError::NoHarness { skipped }) => return Ok(Err(skipped)),
            Err(other) => return Err(Self::eval_error(other)),
        };
        if let Some(library) = plan.library.as_mut() {
            library.started_by = is_agent(actor).then(|| actor.as_str().to_owned());
        }
        let settings = (self.eval_settings)();
        plan.request.budget_usd = settings
            .budget
            .per_run
            .usd_cents
            .map(|cents| agent_spend::usd_text(cents.saturating_mul(10_000)));
        let estimate = agent_spend::estimate(
            &self.runtime,
            &resolved.resource_id,
            &plan.work,
            plan.request.parallelism,
        )
        .map(|estimate| SpendEstimate::of(&estimate))
        .map_err(Self::eval_error)?;
        let mut notes = Vec::new();
        if held_out.is_empty() {
            notes.push(TUNING_ONLY.to_owned());
        }
        Ok(Ok(Planned {
            baseline: start.baseline,
            plan,
            resolved,
            subject,
            tuning: tuning.len(),
            held_out: held_out.len(),
            written_by_agents_alone,
            estimate,
            notes,
        }))
    }

    fn plan_data(&self, planned: &Planned) -> Handled<EvalPlanDto> {
        let settings = (self.eval_settings)();
        let left = agent_spend::remaining_today(&self.runtime, &settings.budget, &(self.clock)())
            .map_err(Self::eval_error)?;
        let fits = agent_spend::check_budget(&settings.budget, left, &planned.estimate).is_ok();
        Ok(EvalPlanDto {
            skill: planned.resolved.slug.clone(),
            revision_id: planned.subject.as_str().to_owned(),
            baseline_revision_id: planned
                .baseline
                .as_ref()
                .map(|baseline| baseline.as_str().to_owned()),
            harnesses: planned
                .plan
                .request
                .harnesses
                .iter()
                .map(|setup| setup.harness)
                .collect(),
            cannot_run: cannot_run(&planned.plan.skipped),
            cases: EvalCasesDto {
                tuning: planned.tuning,
                held_out: planned.held_out,
            },
            trials: planned.plan.request.depth.first_pass(),
            first_pass_trials: planned.estimate.trials,
            estimate: EvalEstimateDto {
                tokens: planned.estimate.tokens,
                tokens_per_trial: planned.estimate.tokens_per_trial(),
                from_earlier_runs: planned.estimate.from_earlier_runs,
            },
            fits_budget: fits,
            remaining_today: RemainingTodayDto {
                tokens: left.tokens,
            },
            notes: planned.notes.clone(),
            waiting_for_you: Vec::new(),
        })
    }

    fn eval_start(&self, run: &CheckedRun, actor: &Actor) -> Handled<Value> {
        let planned = self
            .plan_for(run, actor)?
            .map_err(|skipped| Self::eval_error(EvalError::NoHarness { skipped }))?;
        if planned.written_by_agents_alone && is_agent(actor) {
            return Err(answered(
                ErrorCode::ApprovalRequired,
                "every case of this suite was written by an agent and none is held out; the \
                 user has to hold some cases out in Kitling before an agent can run it",
                json!({ "waiting_for_you": [held_out_waiting(&planned.resolved.slug)] }),
            ));
        }
        let settings = (self.eval_settings)();
        if is_agent(actor) {
            let left =
                agent_spend::remaining_today(&self.runtime, &settings.budget, &(self.clock)())
                    .map_err(Self::eval_error)?;
            if let Err(over) = agent_spend::check_budget(&settings.budget, left, &planned.estimate)
            {
                return Err(answered(
                    ErrorCode::ApprovalRequired,
                    over.message(),
                    json!({ "waiting_for_you": [over.waiting_for_you()] }),
                ));
            }
        }
        let plan = self.plan_data(&planned)?;
        let budget_usd = planned.plan.request.budget_usd.clone();
        let environment = self.environment()?.clone();
        let handle = crate::evals::start(
            Arc::clone(&self.runtime),
            planned.plan,
            environment,
            crate::evals::WhenBusy::Refuse,
        )
        .map_err(|error| match error {
            EvalError::Lane(EvalLaneRefusal::Busy { running }) => busy(&running, actor),
            other => Self::eval_error(other),
        })?;
        let run_id = handle.run_id.clone();
        let runtime = Arc::clone(&self.runtime);
        let clock = Arc::clone(&self.clock);
        let spender = actor.clone();
        let resource_id = planned.resolved.resource_id.clone();
        let recorded_resource = resource_id.clone();
        let followed = self
            .agent_runs
            .follow(
                handle,
                resource_id,
                planned.resolved.slug.clone(),
                actor.clone(),
                (planned.subject, planned.baseline),
                move |_| {
                    if is_agent(&spender) {
                        record_run_spend(&runtime, &spender, &recorded_resource, &run_id, &clock);
                    }
                },
            )
            .map_err(|error| {
                HostError::internal(format!("the run couldn't be followed: {error}"))
            })?;
        Ok(to_data(&EvalStartedDto {
            plan,
            run_id: followed.run_id.as_str().to_owned(),
            state: EvalStartedState::Running,
            budget_usd,
        })?)
    }

    fn eval_status(
        &self,
        run_id: &EvalRunId,
        wait_seconds: u32,
        after: Option<u64>,
    ) -> Handled<Value> {
        if let Some(run) = self.agent_runs.get(run_id) {
            let progress = run.wait(Duration::from_secs(u64::from(wait_seconds)), after);
            return status_data(&run, &progress);
        }
        let record = self.find_run(run_id)?;
        Ok(json!({
            "run_id": run_id.as_str(),
            "state": record.status.wire_value(),
            "started_by": record.started_by,
            "trials_started": record.arms.iter().map(|arm| arm.trials.len()).sum::<usize>(),
            "started_at": utc_text(record.started_at_ms),
            "updated_at": utc_text(record.finished_at_ms),
            "next": "Read the results with eval_results.",
        }))
    }

    /// A recorded run, by id.
    fn find_run(&self, run_id: &EvalRunId) -> Handled<EvalRunRecord> {
        self.read_runs(None)?
            .into_iter()
            .find(|run| &run.run_id == run_id)
            .ok_or_else(|| {
                failed(
                    ErrorCode::NotFound,
                    format!("there is no eval run {run_id}; start one with eval_run"),
                )
            })
    }

    fn read_runs(&self, resource_id: Option<&ResourceId>) -> Handled<Vec<EvalRunRecord>> {
        match crate::evals::execute(&self.runtime, |generation| LibraryCommand::ReadEvalRuns {
            generation,
            resource_id: resource_id.cloned(),
            limit: RUNS_READ,
        })
        .map_err(Self::eval_error)?
        {
            CommandResult::EvalRuns { runs } => Ok(runs),
            _ => Err(HostError::internal(
                "the engine answered a run read with another result",
            )),
        }
    }

    fn eval_cancel(&self, run_id: &EvalRunId, actor: &Actor) -> Handled<Value> {
        let lane = self.runtime.scheduler().eval_lane();
        if let Some(run) = self.agent_runs.get(run_id) {
            if is_agent(actor) && run.actor != *actor {
                return Err(failed(
                    ErrorCode::ApprovalDenied,
                    format!(
                        "run {run_id} was started by {}; agents can stop only runs they started",
                        run.actor.as_str()
                    ),
                ));
            }
        } else if lane.running().as_ref() == Some(run_id) {
            if is_agent(actor) {
                return Err(failed(
                    ErrorCode::ApprovalDenied,
                    "the user started this run in Kitling; only they can stop it",
                ));
            }
        } else {
            return Err(failed(
                ErrorCode::NotFound,
                format!("no eval run {run_id} is going"),
            ));
        }
        let cancelling = crate::evals::cancel(&self.runtime, run_id);
        Ok(json!({
            "run_id": run_id.as_str(),
            "cancelling": cancelling,
            "next": if cancelling {
                "The run stops after its current trial; eval_status says when it has."
            } else {
                "The run had already ended."
            },
        }))
    }

    /// The run a results request names, read back with its suite and roles.
    fn run_view(&self, of: &ResultsOf, actor: &Actor) -> Handled<RunView> {
        let (record, followed) = match of {
            ResultsOf::Run(run_id) => {
                let followed = self.agent_runs.get(run_id);
                if let Some(run) = &followed
                    && run.progress().finished.is_none()
                {
                    return Err(still_running(run));
                }
                (self.find_run(run_id)?, followed)
            }
            ResultsOf::Skill(selector) => {
                let resolved = self.eval_skill(selector, actor)?;
                let record = self
                    .read_runs(Some(&resolved.resource_id))?
                    .into_iter()
                    .next()
                    .ok_or_else(|| {
                        failed(
                            ErrorCode::NotFound,
                            format!(
                                "{} has no eval runs yet; start one with eval_run",
                                resolved.slug
                            ),
                        )
                    })?;
                let followed = self.agent_runs.get(&record.run_id);
                (record, followed)
            }
        };
        let (record, reused_from) = self.with_reused(record, actor)?;
        let revisions: Vec<RevisionId> = record
            .arms
            .iter()
            .filter_map(|arm| match &arm.arm {
                Arm::Revision(revision) => Some(revision.clone()),
                Arm::NoSkill => None,
            })
            .fold(Vec::new(), |mut unique, revision| {
                if !unique.contains(&revision) {
                    unique.push(revision);
                }
                unique
            });
        let mut loaded: BTreeMap<RevisionId, (EvalRevision, SkillUnderEval)> = BTreeMap::new();
        for revision in &revisions {
            let read = self.eval_revision(&record.resource_id, revision, actor)?;
            if let Ok(skill) = from_revision(read.clone()) {
                loaded.insert(revision.clone(), (read, skill));
            }
        }
        let (candidate, baseline) = followed.as_ref().map_or_else(
            || roles(&revisions, &loaded),
            |run| (Some(run.versions.0.clone()), run.versions.1.clone()),
        );
        let digest = record.arms.first().map(|arm| arm.suite_digest.clone());
        let mut suite = loaded
            .values()
            .filter_map(|(_, skill)| skill.suite.clone())
            .find(|suite| Some(suite.digest()) == digest.as_ref());
        let skill = followed.as_ref().map_or_else(
            || {
                loaded
                    .values()
                    .find_map(|(_, skill)| match &skill.arm {
                        eval_runner::trial::ArmInput::Revision { resource, .. } => {
                            Some(resource.slug.as_str().to_owned())
                        }
                        eval_runner::trial::ArmInput::NoSkill => None,
                    })
                    .unwrap_or_default()
            },
            |run| run.skill.clone(),
        );
        if suite.is_none() {
            // The suite moved on since; the published version may still hold the one that ran.
            if let Ok(resolved) = self.eval_skill(record.resource_id.as_str(), actor)
                && let Ok((Some(published), _)) = self.published_suite(&resolved, actor)
                && Some(published.digest()) == digest.as_ref()
            {
                suite = Some(published);
            }
        }
        let facts = |revision: &Option<RevisionId>| {
            revision
                .as_ref()
                .and_then(|revision| loaded.get(revision))
                .and_then(|(_, skill)| revision_facts(&skill.arm))
        };
        Ok(RunView {
            candidate_facts: facts(&candidate),
            baseline_facts: facts(&baseline),
            record,
            skill,
            suite,
            candidate,
            baseline,
            reused_from,
        })
    }

    /// `record` with the trials it reused from earlier runs ([`EvalRunRecord::reused`]) put
    /// back in its arms, as the Evals page assembles results: each from the stored results of
    /// what that arm delivered, on the harness version and model the run ran on. A run that
    /// reused its whole baseline still compares with it. Returns, too, where each reused trial
    /// was recorded. A reused cell a newer run has since replaced is left out.
    fn with_reused(
        &self,
        mut record: EvalRunRecord,
        actor: &Actor,
    ) -> Handled<(EvalRunRecord, BTreeMap<EvalCell, EvalRunId>)> {
        let mut reused_from = BTreeMap::new();
        if record.reused.is_empty() {
            return Ok((record, reused_from));
        }
        let CommandResult::EvalStoredResults { arms: stored } =
            crate::evals::execute(&self.runtime, |generation| {
                LibraryCommand::ReadEvalStoredResults {
                    generation,
                    resource_id: record.resource_id.clone(),
                }
            })
            .map_err(Self::eval_error)?
        else {
            return Err(HostError::internal(
                "the engine answered a results read with another result",
            ));
        };
        let mut delivered: BTreeMap<Arm, Option<DeliveredDigest>> = BTreeMap::new();
        for cell in &record.reused {
            if delivered.contains_key(&cell.arm) {
                continue;
            }
            let digest = match &cell.arm {
                Arm::NoSkill => Some(DeliveredDigest::nothing()),
                Arm::Revision(revision) => {
                    from_revision(self.eval_revision(&record.resource_id, revision, actor)?)
                        .ok()
                        .map(|skill| skill.arm.delivered_digest())
                }
            };
            delivered.insert(cell.arm.clone(), digest);
        }
        // What the run ran on, per harness: a reused trial was stored under the same.
        let ran_on = ran_on(&record.arms);
        let suite_digest = record.arms.first().map(|arm| arm.suite_digest.clone());
        for cell in std::mem::take(&mut record.reused) {
            let Some(Some(digest)) = delivered.get(&cell.arm) else {
                continue;
            };
            let Some((stored_arm, trial)) = stored
                .iter()
                .filter(|stored| {
                    stored.started_at_ms <= record.started_at_ms
                        && stored.arm.harness == cell.harness
                        && &stored.arm.delivered_digest == digest
                        && ran_on
                            .get(&cell.harness)
                            .is_none_or(|(version, asked, effort)| {
                                &stored.arm.harness_version == version
                                    && &stored.arm.asked_model == asked
                                    && &stored.arm.asked_effort == effort
                            })
                })
                .find_map(|stored| {
                    stored
                        .arm
                        .trials
                        .iter()
                        .find(|trial| {
                            trial.case_id == cell.case_id && trial.trial_no == cell.trial_no
                        })
                        .map(|trial| (stored, trial))
                })
            else {
                continue;
            };
            reused_from.insert(cell.clone(), stored_arm.run_id.clone());
            if let Some(arm) = record
                .arms
                .iter_mut()
                .find(|arm| arm.arm == cell.arm && arm.harness == cell.harness)
            {
                arm.trials.push(trial.clone());
            } else {
                record.arms.push(EvalArmRecord {
                    arm: cell.arm.clone(),
                    harness: cell.harness,
                    model: stored_arm.arm.model.clone(),
                    asked_model: stored_arm.arm.asked_model.clone(),
                    asked_effort: stored_arm.arm.asked_effort.clone(),
                    harness_version: stored_arm.arm.harness_version.clone(),
                    suite_digest: suite_digest
                        .clone()
                        .unwrap_or_else(|| stored_arm.arm.suite_digest.clone()),
                    delivered_digest: digest.clone(),
                    trials: vec![trial.clone()],
                });
            }
            record.reused.push(cell);
        }
        for arm in &mut record.arms {
            arm.trials.sort_by(|left, right| {
                (&left.case_id, left.trial_no).cmp(&(&right.case_id, right.trial_no))
            });
        }
        Ok((record, reused_from))
    }

    #[allow(clippy::too_many_lines)] // One result, read top to bottom as an agent reads it.
    fn eval_results(&self, of: &ResultsOf, detailed: bool, actor: &Actor) -> Handled<Value> {
        let view = self.run_view(of, actor)?;
        let sealed = is_agent(actor);
        let initial = view.initial_trials();
        let visible = |case: &CaseId| !sealed || view.split(case) == CaseSplit::Tuning;
        let overall = view.summary(&|_| true, initial);
        let tuning = view.summary(&|case| view.split(case) == CaseSplit::Tuning, initial);
        let held_out = view.summary(&|case| view.split(case) == CaseSplit::HeldOut, initial);
        let baseline_score = view.summary(&|_| true, initial).baseline_score;
        let transcripts = admit(Access::ReadTranscript, actor, self.agent_policy()).is_ok();
        let mut notes: Vec<String> = Vec::new();

        let mut cases = Vec::new();
        for case in overall.cases.iter().filter(|case| visible(&case.case_id)) {
            let kind = view
                .suite
                .as_ref()
                .and_then(|suite| suite.case(&case.case_id))
                .map_or("unknown", kind_word);
            let mut failing = Vec::new();
            for arm in
                view.record.arms.iter().filter(|arm| {
                    arm.harness == case.harness && view.role(&arm.arm) == Role::Candidate
                })
            {
                for trial in arm
                    .trials
                    .iter()
                    .filter(|trial| trial.case_id == case.case_id)
                {
                    let TrialOutcome::Fail { failed } = &trial.outcome else {
                        continue;
                    };
                    let excerpt = if detailed && transcripts {
                        self.transcript(&TrialAddress {
                            run_id: view
                                .trial_run(&arm.arm, arm.harness, &case.case_id, trial.trial_no)
                                .clone(),
                            arm: arm.arm.clone(),
                            harness: arm.harness,
                            case_id: case.case_id.clone(),
                            trial_no: trial.trial_no,
                        })?
                        .map(|bytes| {
                            let start = bytes.len().saturating_sub(EXCERPT_BYTES);
                            text_from(&bytes, start, EXCERPT_BYTES).0
                        })
                    } else {
                        None
                    };
                    failing.push(FailingTrialDto {
                        trial_id: trial_id(
                            arm.harness,
                            &case.case_id,
                            Role::Candidate,
                            trial.trial_no,
                        ),
                        failed: failed
                            .iter()
                            .map(|failure| GraderMissDto {
                                grader: failure.check.clone(),
                                reason: failure.observed.clone(),
                            })
                            .collect(),
                        excerpt,
                    });
                }
            }
            let listed = if detailed {
                failing.len()
            } else {
                CONCISE_FAILURES
            };
            let more_failing = failing.len().saturating_sub(listed);
            failing.truncate(listed);
            cases.push(EvalResultCaseDto {
                case_id: case.case_id.as_str().to_owned(),
                kind: kind.to_owned(),
                harness: case.harness,
                baseline: case.baseline.map(counts_text),
                candidate: Some(counts_text(case.counts)),
                change: change_word(case.change).to_owned(),
                failing,
                more_failing,
            });
        }
        if detailed && !transcripts && sealed {
            notes.push(super::TRANSCRIPTS_OFF.to_owned());
        }

        let mut infrastructure_failures = Vec::new();
        for arm in &view.record.arms {
            for trial in &arm.trials {
                let TrialOutcome::Infrastructure { reason } = &trial.outcome else {
                    continue;
                };
                let shown = visible(&trial.case_id);
                infrastructure_failures.push(InfrastructureFailureDto {
                    harness: arm.harness,
                    version: view.role(&arm.arm).word().to_owned(),
                    reason: reason.to_string(),
                    case_id: shown.then(|| trial.case_id.as_str().to_owned()),
                    held_out: !shown,
                });
            }
        }
        if !infrastructure_failures.is_empty() {
            notes.push(BROKEN_CASE.to_owned());
        }

        let held_out_cases = view.suite.as_ref().map_or(0, |suite| {
            suite
                .cases()
                .iter()
                .filter(|case| case.split == CaseSplit::HeldOut)
                .count()
        });
        if held_out_cases == 0 {
            notes.push(TUNING_ONLY.to_owned());
        }
        let total = |summary: &EvalSummary, baseline: bool| -> Option<String> {
            let (passes, tries) = summary.cases.iter().fold((0, 0), |(passes, tries), case| {
                let counts = if baseline {
                    case.baseline
                } else {
                    Some(case.counts)
                };
                counts.map_or((passes, tries), |counts| {
                    (passes + counts.passes(), tries + counts.tries())
                })
            });
            (tries != 0).then(|| format!("{passes} of {tries}"))
        };
        let held_out_data = (held_out_cases > 0).then(|| HeldOutResultDto {
            cases: held_out_cases,
            baseline: total(&held_out, true),
            candidate: total(&held_out, false),
            verdict: comparison_word(held_out.comparison).to_owned(),
        });

        let (suite_changed, previous_run) = self.suite_changed_since_previous(&view, actor)?;
        if suite_changed {
            notes.push(
                "The suite changed since your previous run on this skill, so this verdict is \
                 not comparable with that run's: compare versions within one run."
                    .to_owned(),
            );
        }
        let tokens_per_task = |role: Role| -> Option<u64> {
            let mut tokens = 0;
            let mut trials = 0;
            for arm in view
                .record
                .arms
                .iter()
                .filter(|arm| view.role(&arm.arm) == role)
            {
                let (input, output) = arm.tokens();
                tokens += input + output;
                trials += arm.trials.len() as u64;
            }
            tokens.checked_div(trials)
        };
        let idle =
            |facts: &Option<RevisionFacts>| facts.as_ref().and_then(|facts| facts.idle_tokens);
        let quality =
            |facts: &Option<RevisionFacts>| facts.as_ref().map(|facts| quality_pct(&facts.quality));
        let settings = (self.eval_settings)();
        let now = (self.clock)();
        let spent_today =
            agent_spend::spent_today(&self.runtime, &now).map_err(Self::eval_error)?;
        let left = agent_spend::remaining(settings.budget.per_day, spent_today);
        let check = check_result(&overall);
        let tradeoff = match overall.comparison {
            Comparison::Compared(ChangeVerdict::Tradeoff(cost)) => Some(TradeoffDto {
                score_delta: cost.score_delta,
                tokens_per_task_change_pct: cost.tokens_per_task_change_pct,
                idle_tokens_delta: cost.idle_tokens_delta,
            }),
            _ => None,
        };
        let arms = detailed.then(|| {
            view.record
                .arms
                .iter()
                .map(|arm| EvalArmDto {
                    version: view.role(&arm.arm).word().to_owned(),
                    harness: arm.harness,
                    model: arm.model.clone(),
                    effort: arm
                        .asked_effort
                        .as_ref()
                        .map(|effort| effort.as_str().to_owned()),
                    harness_version: arm.harness_version.clone(),
                    trials: arm
                        .trials
                        .iter()
                        .filter(|trial| visible(&trial.case_id))
                        .count(),
                })
                .collect()
        });

        Ok(to_data(&EvalResultsDto {
            run_id: view.record.run_id.as_str().to_owned(),
            skill: view.skill.clone(),
            status: view.record.status.wire_value().to_owned(),
            verdict: comparison_word(overall.comparison).to_owned(),
            check: check_word(check).to_owned(),
            comparable_with_previous_run: !suite_changed,
            suite_changed,
            revision_id: view.candidate.as_ref().map(|id| id.as_str().to_owned()),
            baseline_revision_id: view.baseline.as_ref().map(|id| id.as_str().to_owned()),
            score: OldNewDto {
                old: baseline_score,
                new: overall.score(),
            },
            parts: EvalScorePartsDto {
                triggers: measure_dto(&overall, Measure::Triggers),
                task: measure_dto(&overall, Measure::Task),
                quality_pct: OldNewDto {
                    old: quality(&view.baseline_facts),
                    new: quality(&view.candidate_facts),
                },
            },
            tokens_per_task: OldNewDto {
                old: tokens_per_task(Role::Baseline),
                new: tokens_per_task(Role::Candidate),
            },
            idle_tokens: OldNewDto {
                old: idle(&view.baseline_facts),
                new: idle(&view.candidate_facts),
            },
            tuning_verdict: comparison_word(tuning.comparison).to_owned(),
            cases,
            held_out: held_out_data,
            infrastructure_failures,
            spend: EvalSpendDto {
                run_tokens: view.tokens(),
                spent_today_tokens: spent_today.tokens,
                remaining_today_tokens: left.tokens,
            },
            notes,
            tradeoff,
            previous_run_id: previous_run.map(|run| run.as_str().to_owned()),
            arms,
            suite_digest: detailed.then(|| view.digest().map(|digest| digest.as_str().to_owned())),
        })?)
    }

    /// Whether `view`'s suite differs from the one `actor`'s previous run on the skill used,
    /// and that run.
    fn suite_changed_since_previous(
        &self,
        view: &RunView,
        actor: &Actor,
    ) -> Handled<(bool, Option<EvalRunId>)> {
        let previous = self
            .read_runs(Some(&view.record.resource_id))?
            .into_iter()
            .filter(|run| {
                run.run_id != view.record.run_id
                    && run.started_at_ms <= view.record.started_at_ms
                    && run.started_by.as_deref() == Some(actor.as_str())
            })
            .max_by_key(|run| run.started_at_ms);
        Ok(previous.map_or((false, None), |previous| {
            let changed = previous.arms.first().map(|arm| &arm.suite_digest) != view.digest();
            (changed, Some(previous.run_id))
        }))
    }

    fn transcript(&self, trial: &TrialAddress) -> Handled<Option<Vec<u8>>> {
        match crate::evals::execute(&self.runtime, |generation| {
            LibraryCommand::ReadEvalTranscript {
                generation,
                trial: trial.clone(),
            }
        })
        .map_err(Self::eval_error)?
        {
            CommandResult::EvalTranscript { transcript } => Ok(transcript),
            _ => Err(HostError::internal(
                "the engine answered a transcript read with another result",
            )),
        }
    }

    fn eval_trial(
        &self,
        run_id: &EvalRunId,
        trial: &str,
        offset: usize,
        actor: &Actor,
    ) -> Handled<Value> {
        // The id is not repeated: whatever it names, a held-out trial reads as no trial.
        let not_found = || {
            failed(
                ErrorCode::NotFound,
                format!(
                    "run {run_id} has no tuning trial with that id; take trial ids from \
                     eval_results"
                ),
            )
        };
        let view = self.run_view(&ResultsOf::Run(run_id.clone()), actor)?;
        let mut parts = trial.split('/');
        let (Some(harness), Some(case), Some(number), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(not_found());
        };
        let harness = HarnessId::parse(harness).map_err(|_| not_found())?;
        let case = CaseId::try_new(case).map_err(|_| not_found())?;
        let role = match number.chars().next() {
            Some('c') => Role::Candidate,
            Some('b') => Role::Baseline,
            Some('n') => Role::NoSkill,
            _ => return Err(not_found()),
        };
        let trial_no: u32 = number[1..].parse().map_err(|_| not_found())?;
        // A held-out trial is not found for an agent: its existence says nothing more.
        if is_agent(actor) && view.split(&case) != CaseSplit::Tuning {
            return Err(not_found());
        }
        let arm = view
            .record
            .arms
            .iter()
            .find(|arm| arm.harness == harness && view.role(&arm.arm) == role)
            .filter(|arm| {
                arm.trials
                    .iter()
                    .any(|stored| stored.case_id == case && stored.trial_no == trial_no)
            })
            .ok_or_else(not_found)?;
        let bytes = self
            .transcript(&TrialAddress {
                run_id: view.trial_run(&arm.arm, harness, &case, trial_no).clone(),
                arm: arm.arm.clone(),
                harness,
                case_id: case.clone(),
                trial_no,
            })?
            .ok_or_else(|| {
                failed(
                    ErrorCode::NotFound,
                    "Kitling no longer keeps this trial's transcript: only the newest run's \
                     transcripts of each case are kept",
                )
            })?;
        let (text, end) = text_from(&bytes, offset, TRIAL_PAGE_BYTES);
        Ok(json!({
            "run_id": run_id.as_str(),
            "trial_id": trial,
            "case_id": case.as_str(),
            "harness": harness.wire_value(),
            "version": role.word(),
            "offset": offset.min(bytes.len()),
            "total_bytes": bytes.len(),
            "text": text,
            "next_offset": (end < bytes.len()).then_some(end),
        }))
    }

    fn eval_suite_get(&self, skill: &str, actor: &Actor) -> Handled<Value> {
        let resolved = self.eval_skill(skill, actor)?;
        let (suite, files) = self.published_suite(&resolved, actor)?;
        let sealed = is_agent(actor);
        let views = suite_views(&files);
        let cases = suite.as_ref().map_or_else(Vec::new, |suite| {
            suite
                .cases()
                .iter()
                .filter(|case| !sealed || case.split == CaseSplit::Tuning)
                .map(|case| {
                    let added_by = case_added_by(&views, &case.id);
                    let mut entry = json!({
                        "id": case.id.as_str(),
                        "kind": kind_word(case),
                        "prompt": case.prompt,
                        "graders": graders(case),
                        "added_by_you": added_by.as_deref() == Some(actor.as_str()),
                    });
                    if !sealed && let Value::Object(fields) = &mut entry {
                        fields.insert("split".to_owned(), Value::from(case.split.wire_value()));
                    }
                    entry
                })
                .collect()
        });
        let held_out = suite.as_ref().map_or(0, |suite| {
            suite
                .cases()
                .iter()
                .filter(|case| case.split == CaseSplit::HeldOut)
                .count()
        });
        let mut notes = Vec::new();
        if suite.is_none() {
            notes.push(
                "This skill has no eval cases yet: draft some with eval_cases_draft and add \
                 them with eval_suite_save."
                    .to_owned(),
            );
        } else if held_out == 0 {
            notes.push(TUNING_ONLY.to_owned());
        }
        Ok(json!({
            "skill": resolved.slug,
            "etag": resolved.head_revision_id.as_str(),
            "suite_digest": suite.as_ref().map(|suite| suite.digest().as_str().to_owned()),
            "cases": cases,
            "held_out_count": held_out,
            "notes": notes,
        }))
    }

    #[allow(clippy::too_many_lines)] // The suite rules, one case at a time.
    fn eval_suite_save(
        &self,
        skill: &str,
        if_match: &RevisionId,
        cases: Vec<EvalCaseInput>,
        remove: &[CaseId],
        actor: &Actor,
    ) -> Handled<Value> {
        let resolved = self.eval_skill(skill, actor)?;
        if &resolved.head_revision_id != if_match {
            return Err(failed(
                ErrorCode::Conflict,
                "the skill changed since eval_suite_get; read the suite again and make the \
                 change on top of it",
            ));
        }
        let (suite, files) = self.published_suite(&resolved, actor)?;
        let views = suite_views(&files);
        let agent = is_agent(actor);
        let folders: Vec<CaseId> = suite
            .as_ref()
            .map(|suite| {
                suite
                    .cases()
                    .iter()
                    .filter(|case| {
                        views.iter().any(|file| {
                            file.relative_path == format!("evals/{}/prompt.md", case.id)
                                || file.relative_path == format!("evals/{}/case.yaml", case.id)
                        })
                    })
                    .map(|case| case.id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let existing = |id: &CaseId| suite.as_ref().and_then(|suite| suite.case(id));
        // An agent may change only tuning cases it added; everything else waits for the user.
        let own = |id: &CaseId| {
            existing(id).is_some_and(|case| {
                case.split == CaseSplit::Tuning
                    && folders.contains(id)
                    && (!agent || case_added_by(&views, id).as_deref() == Some(actor.as_str()))
            })
        };
        let mut waiting = Vec::new();
        let mut wait = |case: Option<&CaseId>, change: &str, message: &str| {
            waiting.push(WaitingDto::EvalSuite {
                change: change.to_owned(),
                message: message.to_owned(),
                case_id: case.map(|case| case.as_str().to_owned()),
            });
        };
        let mut edits: BTreeMap<CaseId, String> = BTreeMap::new();
        let mut removed: Vec<CaseId> = Vec::new();
        let mut added: Vec<DraftCase> = Vec::new();
        for (position, case) in cases.into_iter().enumerate() {
            match case.id {
                Some(id) => {
                    let id = CaseId::try_new(id).map_err(|error| {
                        failed(
                            ErrorCode::Usage,
                            format!("invalid case id: {}", error.message),
                        )
                    })?;
                    let Some(stored) = existing(&id) else {
                        // A held-out case looks the same as a missing one to an agent.
                        return Err(failed(
                            ErrorCode::NotFound,
                            format!("there is no tuning case {id}; add it without an id"),
                        ));
                    };
                    if agent && stored.split == CaseSplit::HeldOut {
                        return Err(failed(
                            ErrorCode::NotFound,
                            format!("there is no tuning case {id}; add it without an id"),
                        ));
                    }
                    if !case.fixtures.is_empty() || !case.checks.is_empty() {
                        return Err(failed(
                            ErrorCode::Usage,
                            format!(
                                "cases[{position}]: fixtures and checks go on a new task case; \
                                 a case with id changes only its prompt"
                            ),
                        ));
                    }
                    if own(&id) {
                        edits.insert(id, case.prompt);
                    } else {
                        wait(
                            Some(&id),
                            "change",
                            "only the user changes a case an agent didn't add; ask them to \
                             change it in Kitling → Evals",
                        );
                    }
                }
                None if case.held_out && agent => wait(
                    None,
                    "add_held_out",
                    "only the user holds cases out; ask them to add it in Kitling → Evals",
                ),
                None => {
                    if case.prompt.trim().is_empty() {
                        return Err(failed(ErrorCode::Usage, "a case needs a prompt"));
                    }
                    if case.kind != EvalCaseKind::Task && case.passes_when.is_some() {
                        return Err(failed(
                            ErrorCode::Usage,
                            "passes_when is for a task case; a should_load or should_not_load \
                             case is graded on whether the skill loads",
                        ));
                    }
                    let kind = match case.kind {
                        EvalCaseKind::ShouldLoad | EvalCaseKind::ShouldNotLoad
                            if !case.fixtures.is_empty() || !case.checks.is_empty() =>
                        {
                            return Err(failed(
                                ErrorCode::Usage,
                                format!(
                                    "cases[{position}]: fixtures and checks are for a task \
                                     case; a should_load or should_not_load case is graded on \
                                     whether the skill loads"
                                ),
                            ));
                        }
                        EvalCaseKind::ShouldLoad => DraftKind::ShouldLoad,
                        EvalCaseKind::ShouldNotLoad => DraftKind::ShouldNotLoad,
                        EvalCaseKind::Task => DraftKind::Task {
                            fixtures: task_fixtures(position, &case.fixtures)?,
                            checks: task_checks(position, &case.checks)?,
                            passes_when: case.passes_when,
                        },
                    };
                    added.push(DraftCase {
                        id: None,
                        prompt: case.prompt,
                        kind,
                    });
                }
            }
        }
        for id in remove {
            match existing(id) {
                Some(case) if agent && case.split == CaseSplit::HeldOut => {
                    return Err(failed(
                        ErrorCode::NotFound,
                        format!("there is no tuning case {id}"),
                    ));
                }
                None => {
                    return Err(failed(
                        ErrorCode::NotFound,
                        format!("there is no tuning case {id}"),
                    ));
                }
                Some(_) if own(id) => removed.push(id.clone()),
                Some(_) => wait(
                    Some(id),
                    "remove",
                    "only the user removes a case an agent didn't add; ask them to remove it in \
                     Kitling → Evals",
                ),
            }
        }
        let applies = !edits.is_empty() || !removed.is_empty() || !added.is_empty();
        let mut etag = resolved.head_revision_id.clone();
        let mut new_ids: Vec<String> = Vec::new();
        if applies {
            let originals = suite_views(&files);
            let mut drafts: Vec<DraftCase> = folders
                .iter()
                .filter(|id| !removed.contains(id))
                .filter_map(existing)
                .map(|case| DraftCase {
                    id: Some(case.id.clone()),
                    prompt: edits
                        .get(&case.id)
                        .cloned()
                        .unwrap_or_else(|| case.prompt.clone()),
                    kind: DraftKind::ShouldLoad,
                })
                .collect();
            // A case imported from another eval format has no folder and is never changed
            // here: it is passed on as it is.
            drafts.extend(suite.iter().flat_map(|suite| {
                suite
                    .cases()
                    .iter()
                    .filter(|case| !folders.contains(&case.id))
                    .map(DraftCase::keeping)
            }));
            drafts.extend(added);
            let mut written = suite_files(&originals, &drafts)
                .map_err(|error| failed(ErrorCode::Usage, error.to_string()))?;
            for (path, bytes) in &mut written {
                let Some(folder) = path
                    .strip_prefix("evals/")
                    .and_then(|rest| rest.strip_suffix("/prompt.md"))
                else {
                    continue;
                };
                if folders.iter().any(|id| id.as_str() == folder) {
                    continue;
                }
                new_ids.push(folder.to_owned());
                if agent {
                    *bytes =
                        with_added_by(&String::from_utf8_lossy(bytes), actor.as_str()).into_bytes();
                }
            }
            let answer = self.answer(
                LibraryCommand::Mutate {
                    generation: self.generation()?,
                    mutation: LibraryMutation::SaveEvalSuite {
                        resource_id: resolved.resource_id.clone(),
                        files: written,
                        expected_head_revision_id: resolved.head_revision_id.clone(),
                    },
                },
                actor,
            )?;
            if let CommandResult::Mutation {
                outcome:
                    MutationOutcome::ResourceCommitted {
                        head_revision_id, ..
                    },
                ..
            } = answer.result
            {
                etag = *head_revision_id;
            }
        }
        // A suite an agent wrote alone runs once the user holds some cases out.
        let after = self.eval_skill(resolved.resource_id.as_str(), actor)?;
        let (after_suite, after_files) = self.published_suite(&after, actor)?;
        let after_views = suite_views(&after_files);
        if agent
            && let Some(after_suite) = &after_suite
            && after_suite
                .cases()
                .iter()
                .all(|case| case.split == CaseSplit::Tuning)
            && after_suite.cases().iter().all(|case| {
                case_added_by(&after_views, &case.id).is_some_and(|by| added_by_an_agent(&by))
            })
        {
            waiting.push(held_out_waiting(&resolved.slug));
        }
        Ok(to_data(&EvalSuiteSavedDto {
            skill: resolved.slug,
            saved: applies,
            added: new_ids,
            changed: edits.keys().map(|id| id.as_str().to_owned()).collect(),
            removed: removed.iter().map(|id| id.as_str().to_owned()).collect(),
            etag: etag.as_str().to_owned(),
            waiting_for_you: waiting,
        })?)
    }

    fn eval_cases_draft(&self, skill: &str, actor: &Actor) -> Handled<Value> {
        let environment = self.environment()?;
        let setup = self.eval_setup()?;
        let resolved = self.eval_skill(skill, actor)?;
        let detail = self.read_resource(&resolved.resource_id, actor)?;
        // Claude Code reports no usage for a drafting question, so it counts as one trial.
        let estimate = SpendEstimate::at_fallback(1);
        let settings = (self.eval_settings)();
        let now = (self.clock)();
        if is_agent(actor) {
            let left = agent_spend::remaining_today(&self.runtime, &settings.budget, &now)
                .map_err(Self::eval_error)?;
            if let Err(over) = agent_spend::check_budget(&settings.budget, left, &estimate) {
                return Err(answered(
                    ErrorCode::ApprovalRequired,
                    over.message(),
                    json!({ "waiting_for_you": [over.waiting_for_you()] }),
                ));
            }
        }
        let drafted = crate::evals::draft_cases(
            environment,
            setup.drafting_model(),
            &domain::eval_drafting::DraftSource::of(&detail.resource),
            &AtomicBool::new(false),
        )
        .map_err(Self::eval_error)?;
        if is_agent(actor) {
            let draft_id = EvalRunId::try_new(format!("draft-{}", uuid::Uuid::new_v4().simple()))
                .map_err(|error| HostError::internal(error.message))?;
            agent_spend::record_spend(
                &self.runtime,
                actor,
                &draft_id,
                AgentEvalSpend {
                    tokens: estimate.tokens,
                    usd_micros: None,
                },
                &now,
            )
            .map_err(Self::eval_error)?;
        }
        Ok(json!({
            "skill": resolved.slug,
            "cases": drafted.iter().map(EvalDraftedCaseDto::from).collect::<Vec<_>>(),
            "spent_tokens": estimate.tokens,
            "next": "Nothing is saved yet: add the cases worth keeping with eval_suite_save.",
        }))
    }
}

/// `files` as the suite reader takes them.
fn suite_views(files: &[(String, Vec<u8>)]) -> Vec<SuiteFile<'_>> {
    files
        .iter()
        .map(|(path, content)| SuiteFile {
            relative_path: path,
            content,
        })
        .collect()
}

/// The fixtures of the new task at `cases[position]`, each path inside the workspace, once,
/// within [`MAX_CASE_FIXTURES`] and [`MAX_FIXTURE_BYTES`].
fn task_fixtures(position: usize, fixtures: &[EvalFixtureDto]) -> Handled<Vec<CaseFixture>> {
    let refused =
        |message: String| failed(ErrorCode::Usage, format!("cases[{position}].{message}"));
    if fixtures.len() > MAX_CASE_FIXTURES {
        return Err(refused(format!(
            "fixtures: a task has at most {MAX_CASE_FIXTURES} fixtures; got {}",
            fixtures.len()
        )));
    }
    let mut checked: Vec<CaseFixture> = Vec::with_capacity(fixtures.len());
    for (index, fixture) in fixtures.iter().enumerate() {
        let path = WorkspacePath::try_new(fixture.path.clone())
            .map_err(|error| refused(format!("fixtures[{index}].path: {}", error.message)))?;
        if checked.iter().any(|earlier| earlier.path == path) {
            return Err(refused(format!(
                "fixtures[{index}].path: {:?} is already a fixture of this case",
                path.as_str()
            )));
        }
        if fixture.content.len() > MAX_FIXTURE_BYTES {
            return Err(refused(format!(
                "fixtures[{index}].content: a fixture is at most {MAX_FIXTURE_BYTES} bytes; got {}",
                fixture.content.len()
            )));
        }
        checked.push(CaseFixture {
            path,
            content: fixture.content.as_bytes().to_vec(),
        });
    }
    Ok(checked)
}

/// The file checks of the new task at `cases[position]`: paths inside the workspace, valid
/// patterns, at most [`MAX_CASE_CHECKS`].
fn task_checks(position: usize, checks: &[EvalFileCheckDto]) -> Handled<Vec<FileCheck>> {
    let refused =
        |message: String| failed(ErrorCode::Usage, format!("cases[{position}].{message}"));
    if checks.len() > MAX_CASE_CHECKS {
        return Err(refused(format!(
            "checks: a task has at most {MAX_CASE_CHECKS} checks; got {}",
            checks.len()
        )));
    }
    checks
        .iter()
        .enumerate()
        .map(|(index, check)| match check {
            EvalFileCheckDto::FileExists { path } => WorkspacePath::try_new(path.clone())
                .map(FileCheck::Exists)
                .map_err(|error| refused(format!("checks[{index}].path: {}", error.message))),
            EvalFileCheckDto::FilesMatch { pattern } => RegexPattern::try_new(pattern.clone())
                .map(FileCheck::Matches)
                .map_err(|error| refused(format!("checks[{index}].pattern: {}", error.message))),
        })
        .collect()
}

/// A case's graders in plain words.
fn graders(case: &EvalCase) -> Vec<String> {
    match &case.kind {
        CaseKind::Trigger { expect } => {
            vec![domain::eval_suite::Grader::SkillLoaded { expect: *expect }.describe()]
        }
        CaseKind::Task { graders } => graders
            .iter()
            .map(domain::eval_suite::Grader::describe)
            .collect(),
    }
}

/// The harnesses a plan can't run, each with why.
fn cannot_run(skipped: &[SkippedHarness]) -> Vec<CannotRunDto> {
    skipped
        .iter()
        .map(|skipped| CannotRunDto {
            harness: skipped.harness,
            reason: skipped.reason.to_string(),
        })
        .collect()
}

/// The `waiting_for_you` entry of a suite no one but agents wrote.
fn held_out_waiting(skill: &str) -> WaitingDto {
    WaitingDto::EvalHeldOut {
        skill: skill.to_owned(),
        message: "every case of this suite was written by an agent; the user holds some \
                  cases out in Kitling → Evals before an agent can run it, so the agent never \
                  writes its own exam"
            .to_owned(),
    }
}

/// The `busy` refusal while another run holds the lane: whose run, of what, and how far.
fn busy(running: &RunningRun, actor: &Actor) -> HostError {
    let whose = match running.label.started_by.as_deref() {
        Some(by) if by == actor.as_str() => "your".to_owned(),
        Some(by) => format!("{}'s", by.strip_prefix("agent:").unwrap_or(by)),
        None => "the user's".to_owned(),
    };
    let how_far = running.trial.map_or_else(
        || "starting".to_owned(),
        |(number, total)| format!("trial {number} of {total}"),
    );
    let mine = running.label.started_by.as_deref() == Some(actor.as_str());
    let data = to_data(&EvalBusyDto {
        running: RunningEvalDto {
            started_by: running
                .label
                .started_by
                .clone()
                .unwrap_or_else(|| "user".to_owned()),
            skill: running.label.skill.clone(),
            trial: running.trial.map(|(number, _)| number),
            of: running.trial.map(|(_, total)| total),
            run_id: mine.then(|| running.run_id.as_str().to_owned()),
        },
    });
    match data {
        Ok(data) => answered(
            ErrorCode::Busy,
            format!(
                "{whose} eval run of {} is going ({how_far}); one run goes at a time, so wait \
                 for it to finish and try again",
                running.label.skill
            ),
            data,
        ),
        Err(error) => HostError::Failed(error),
    }
}

/// The refusal for results of a run still going.
fn still_running(run: &AgentRun) -> HostError {
    let progress = run.progress();
    let how_far = progress.last.map_or_else(
        || "starting".to_owned(),
        |(number, total, _)| format!("trial {number} of {total}"),
    );
    failed(
        ErrorCode::Busy,
        format!(
            "run {} is still going ({how_far}); wait for it with eval_status, then read its \
             results",
            run.run_id
        ),
    )
}

/// Unix milliseconds as RFC 3339 UTC text (`2026-11-23T10:00:00.000Z`), as `eval_status`
/// reports a run's times.
fn utc_text(millis: i64) -> String {
    chrono::DateTime::from_timestamp_millis(millis)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// What `eval_status` says of an agent-started run.
fn status_data(run: &AgentRun, progress: &RunProgress) -> Handled<Value> {
    let (state, finished) = match &progress.finished {
        None => ("running", None),
        Some(Ok(finished)) => (
            finished.status.wire_value(),
            Some(EvalFinishedDto::Ran {
                status: finished.status.wire_value().to_owned(),
                trials: finished.trials,
                check: check_word(finished.check).to_owned(),
            }),
        ),
        Some(Err(error)) => (
            "failed",
            Some(EvalFinishedDto::Failed {
                status: "failed".to_owned(),
                error: error.detail.clone(),
            }),
        ),
    };
    let next = match &progress.finished {
        None => "Still running: call eval_status again with this run_id.",
        Some(Ok(finished)) if finished.status == EvalRunStatus::Done => {
            "Read the verdict and failures with eval_results."
        }
        Some(_) => "Read what ran with eval_results.",
    };
    let last = progress.last;
    Ok(to_data(&EvalStatusDto {
        run_id: run.run_id.as_str().to_owned(),
        skill: run.skill.clone(),
        started_by: run.actor.as_str().to_owned(),
        state: state.to_owned(),
        trials_started: progress.trials_started,
        started_at: utc_text(run.started_at_ms),
        updated_at: utc_text(progress.updated_at_ms),
        progress: last.map(|(number, total, harness)| {
            format!("trial {number} of {total} · {}", harness_name(harness))
        }),
        trial: last.map(|(number, _, _)| number),
        of: last.map(|(_, total, _)| total),
        finished,
        next: next.to_owned(),
    })?)
}

/// Which loaded revision is the version under test and which the published version it was
/// compared with, for a run this host no longer follows: the one whose parent is the other is
/// newer; otherwise the later one.
fn roles(
    revisions: &[RevisionId],
    loaded: &BTreeMap<RevisionId, (EvalRevision, SkillUnderEval)>,
) -> (Option<RevisionId>, Option<RevisionId>) {
    match revisions {
        [only] => (Some(only.clone()), None),
        [first, second, ..] => {
            let parents = |revision: &RevisionId| {
                loaded
                    .get(revision)
                    .map(|(read, _)| read.revision.parents.as_slice().to_vec())
                    .unwrap_or_default()
            };
            let created = |revision: &RevisionId| {
                loaded
                    .get(revision)
                    .map(|(read, _)| read.revision.created_at.clone())
                    .unwrap_or_default()
            };
            if parents(first).contains(second) {
                (Some(first.clone()), Some(second.clone()))
            } else if parents(second).contains(first) || created(second) >= created(first) {
                (Some(second.clone()), Some(first.clone()))
            } else {
                (Some(first.clone()), Some(second.clone()))
            }
        }
        [] => (None, None),
    }
}

/// Records what `actor`'s finished run `run_id` spent: the tokens its recorded trials report.
fn record_run_spend(
    runtime: &crate::library::LibraryRuntime,
    actor: &Actor,
    resource_id: &ResourceId,
    run_id: &EvalRunId,
    clock: &super::Clock,
) {
    let tokens = match crate::evals::execute(runtime, |generation| LibraryCommand::ReadEvalRuns {
        generation,
        resource_id: Some(resource_id.clone()),
        limit: RUNS_READ,
    }) {
        Ok(CommandResult::EvalRuns { runs }) => runs
            .iter()
            .find(|run| &run.run_id == run_id)
            .map_or(0, |run| {
                run.arms
                    .iter()
                    .map(|arm| {
                        let (input, output) = arm.tokens();
                        input + output
                    })
                    .sum()
            }),
        Ok(_) | Err(_) => 0,
    };
    if let Err(error) = agent_spend::record_spend(
        runtime,
        actor,
        run_id,
        AgentEvalSpend {
            tokens,
            usd_micros: None,
        },
        &clock(),
    ) {
        tracing::warn!(%error, "could not record an agent eval run's spend");
    }
}
