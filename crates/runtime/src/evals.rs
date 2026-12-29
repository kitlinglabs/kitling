//! Eval runs as one application service.
//!
//! The desktop and `kitling eval` both run evals through here, so neither orchestrates a run:
//!
//! - **Plan** ([`plan_library`](plan::plan_library) for a Library's skill, the `PlanEvalRun`
//!   step; [`plan_folder`](plan::plan_folder) for skill folders): reads the versions, builds the
//!   arms, probes the harnesses (one that can't run is listed in
//!   [`EvalRunPlan::skipped`](plan::EvalRunPlan::skipped), never silently dropped), sets up the
//!   model judge, and counts the trials of the first pass.
//! - **Start** ([`start`](run::start), `StartEvalRun`): admits the plan to the Library's eval lane
//!   (`scheduling::eval_lane`, one run per Library), then runs it on a thread of its own, never on
//!   an executor worker: a scratch folder deleted afterwards, every harness side by side with up
//!   to Set up evals' trials at once each (`eval_runner::runner`), and the check result from the
//!   engine (`engine::eval_checks::run_check`). The run is recorded as it goes: `BeginEvalRun`
//!   before its first trial, `RecordEvalTrial` as each ends, and `FinishEvalRun` at its end, so a
//!   quit or crash loses no finished trial. Progress arrives in order on the run's channel (its
//!   start, each pass as planned, each trial as it starts and once stored, counted once across
//!   the run), which ends with [`EvalRunEvent::Finished`](run::EvalRunEvent::Finished) and closes
//!   once the thread is done.
//! - **Cancel** ([`cancel`](run::cancel), `CancelEvalRun`): sets the run's flag in the lane; the
//!   run kills every trial going and records what finished as cancelled. Closing the Library
//!   cancels too.
//! - **Overview** ([`read_overview`](overview::read_overview)): the Evals page's cards, from the
//!   listed skills, each skill's newest results per (arm, harness, case) and newest run, and each
//!   head Revision ([`loaded_head`](overview::loaded_head)), read once per head. A run found still
//!   running that the lane doesn't record now is marked interrupted there.
//! - **Folder runs** ([`run`](run::run)) execute a plan on the caller's thread with nothing
//!   recorded: `kitling eval <folder>` has no Library. [`write_results`](record::write_results)
//!   writes its counts-only records.
//!
//! These are runtime operations rather than rows of the engine's command table: a command runs
//! inside the coordinator against the storage Adapter, which cannot reach the headless runner,
//! and a run of several minutes would hold one of the coordinator's per-lane admissions. The
//! same holds for git source checks (`crate::sources`). The protocol reaches them through the
//! host's eval requests (`crate::host`, `eval_*`), which start a run and long-poll it rather
//! than stream its progress.

use domain::eval_suite::CaseId;
use domain::identifiers::{ResourceId, RevisionId};
use engine::commands::{CommandResult, LibraryCommand};
use engine::errors::FailureClass;
use engine::eval_records::EvalRevision;
use engine::eval_run::ModelRefusal;
use eval_runner::arm::{SkillLoadError, SkillUnderEval};
pub use eval_runner::catalog::CatalogModel;
use eval_runner::probe::ProbeError;
use eval_runner::trial::ArmInput;

use crate::errors::CommandFailure;
use crate::library::LibraryRuntime;
use crate::scheduling::eval_lane::EvalLaneRefusal;
use plan::SkippedHarness;

pub mod drafting;
pub mod environment;
pub mod most_used;
pub mod overview;
pub mod plan;
pub mod record;
pub mod run;
pub mod waits;

/// Why a run can't be planned or started.
#[derive(Debug, thiserror::Error)]
pub enum EvalError {
    #[error("this version has no cases: add them under evals/")]
    NoTests,
    #[error("there is no case {0}")]
    UnknownCase(CaseId),
    #[error("no harness here can run the cases")]
    NoHarness { skipped: Vec<SkippedHarness> },
    #[error("no update waits for this skill")]
    NoIncomingUpdate,
    /// A version's files don't make a skill, or its tests can't be read.
    #[error(transparent)]
    Skill(#[from] SkillLoadError),
    #[error("{0}")]
    Library(String),
    /// The Library had no room for a command: asked again, it answers.
    #[error("{0}")]
    LibraryBusy(String),
    #[error("the run's results couldn't be saved: {0}")]
    NotSaved(String),
    #[error(transparent)]
    Lane(#[from] EvalLaneRefusal),
    #[error("a folder plan has no Library to record into")]
    NotALibraryRun,
    #[error("up to date: every case already ran on this version")]
    UpToDate,
    /// A harness doesn't know the model the run asked it for: the run stopped at its first
    /// trial there.
    #[error("{} doesn't know the model {}", crate::harness_catalog::display_name(.0.harness), .0.model)]
    ModelRefused(ModelRefusal),
    #[error("the run couldn't start: {0}")]
    Thread(String),
    #[error("the run spent its dollar budget; the trials it finished are kept")]
    OutOfDollars,
    /// Claude Code, which drafts cases, can't run here.
    #[error(transparent)]
    Probe(#[from] ProbeError),
    #[error(transparent)]
    Draft(#[from] eval_runner::helper::HelperError),
}

impl From<CommandFailure> for EvalError {
    fn from(failure: CommandFailure) -> Self {
        match failure.class {
            FailureClass::Busy => Self::LibraryBusy(failure.detail),
            _ => Self::Library(failure.detail),
        }
    }
}

pub(crate) fn execute(
    runtime: &LibraryRuntime,
    command: impl FnOnce(engine::ids::Generation) -> LibraryCommand,
) -> Result<CommandResult, EvalError> {
    runtime.execute_current(command).map_err(EvalError::from)
}

pub(crate) fn unexpected(what: &str) -> EvalError {
    EvalError::Library(crate::errors::CommandFailure::unexpected(what).detail)
}

fn read_revision(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    revision_id: &RevisionId,
) -> Result<EvalRevision, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalRevision {
        generation,
        resource_id: resource_id.clone(),
        revision_id: revision_id.clone(),
    })? {
        CommandResult::EvalRevision { revision } => Ok(*revision),
        _ => Err(unexpected("a revision read")),
    }
}

fn read_revisions(
    runtime: &LibraryRuntime,
    revisions: Vec<(ResourceId, RevisionId)>,
) -> Result<engine::eval_records::EvalRevisionBatch, EvalError> {
    match execute(runtime, |generation| LibraryCommand::ReadEvalRevisions {
        generation,
        revisions,
    })? {
        CommandResult::EvalRevisions { revisions } => Ok(revisions),
        _ => Err(unexpected("a revision batch read")),
    }
}

fn read_incoming(
    runtime: &LibraryRuntime,
    resource_id: &ResourceId,
    head: &SkillUnderEval,
) -> Result<SkillUnderEval, EvalError> {
    let CommandResult::EvalIncoming { incoming } =
        execute(runtime, |generation| LibraryCommand::ReadEvalIncoming {
            generation,
            resource_id: resource_id.clone(),
        })?
    else {
        return Err(unexpected("an update read"));
    };
    let incoming = incoming.ok_or(EvalError::NoIncomingUpdate)?;
    let ArmInput::Revision { resource, .. } = &head.arm else {
        return Err(EvalError::NoIncomingUpdate);
    };
    Ok(eval_runner::arm::from_upstream(
        resource_id,
        resource.slug.as_str(),
        incoming.baseline_digest.as_str(),
        &incoming.files,
    )?)
}

#[cfg(test)]
mod tests;
