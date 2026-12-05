//! The one place `kitling.cli/1` requests execute against a [`LibraryRuntime`].
//!
//! [`Host::handle`] turns a [`RequestEnvelope`] into engine work with
//! [`Request::into_engine`], resolves selectors, runs plan-then-apply follow-ups, and converts
//! every outcome into a [`Response`] with its etag and a stable [`ErrorCode`]. Mutations are
//! admitted through the runtime's serialized write FIFO on behalf of the request actor, so the
//! ledger records who asked and a desktop host publishes the change to its windows exactly as it
//! does for its own writes.
//!
//! # Agent write policy
//!
//! Requests from `agent:*` actors are checked against [`AgentWritePolicy`] before any work runs:
//! `off` refuses every change with `approval_denied`; `on` (the default) admits every change
//! except trust grants. An agent's change to a Resource, Prompt or Context applies at once (its
//! `propose` requests apply too); a Resource change is a new revision named for the agent, so the
//! user can go back. What gives agents more power waits for the user instead: tools a change adds
//! (held back on the Resource by storage, see `waiting_for_you` in the response), a proposed
//! source, and a trust grant. Dry runs and plans are reads.
//!
//! An embedding app learns of every agent change that applied through
//! [`Host::with_agent_change_observer`], with the version before it for Undo.
//!
//! # Evals
//!
//! Running evals spends the user's tokens through their own harness logins, which "Agents can
//! change skills" does not cover. An agent's [`Access::Spend`] needs "Agents can run evals"
//! ([`AgentEvalSettings`], off until the user turns it on), and an [`Access::ReadTranscript`]
//! needs "Agents can read eval transcripts" as well; each `approval_denied` names the setting.
//! Reading results stays a read. What runs may spend is in [`crate::agent_spend`], and `status`
//! reports the settings, the budget and today's spend as `agent_evals`. The eval requests
//! themselves (plan, start, wait, stop, results, transcripts, suites) are in [`evals`]: runs
//! execute in the host serving the Library and agent-started ones are kept in
//! [`crate::agent_runs`], so a later request from a new `kitling` process finds them.
//!
//! # Trust grants
//!
//! A trust grant ([`Access::Trust`]: approving a file, installing with a permission allowed) is
//! the user's decision. Agents get `approval_required` under every setting. A `cli:*` actor is
//! self-declared and agents run the CLI from their shell, so a command-line grant is stored as a
//! trust request and answered `approval_required` with its id; the user grants it in the app, in
//! the sheet its Review row opens. The engine refuses a trust grant from any actor but the app,
//! whatever reaches it.

use crate::errors::{CommandFailure, SupervisorError};
use crate::library::LibraryRuntime;
use crate::outcomes::{AgentChange, CreatedResourceDelivery, MutationAnswer};
use crate::preferences::eval_setup::{EvalSetup, load_eval_setup};
use crate::preferences::{
    AgentEvalPolicy, AgentEvalSettings, AgentTranscriptPolicy, AgentWritePolicy,
    load_agent_eval_settings, load_agent_write_policy,
};
use domain::approval_link::ApprovalLink;
use engine::{
    commands::{CommandResult, LibraryCommand},
    contexts::{ContextCommand, ContextCommandResult, ContextMutation, ContextMutationOutcome},
    errors::{FailureClass, RequestError},
    ids::LibraryId,
    mutations::LibraryMutation,
    operation::{Actor, ActorKind},
    prompts::{PromptCommand, PromptCommandResult, PromptMutation, PromptMutationOutcome},
    queries::ResourceSelector,
    read_models::{ResolvedResource, ResourceDetail},
    responder,
};
use protocol::{
    request::{
        EngineContext, EngineRequest, Request, RequestEnvelope, ResolvedAction, SourceRequest,
    },
    response::{
        DeliveryDto, ErrorBody, ErrorCode, MutationDto, PageDto, ProposalDto, ProposalListDto,
        ResourceDto, ResourceSummaryDto, Response, StatusDto, WaitingDto, command_data,
        context_data, context_mutation_data, context_search_data, prompt_data_for,
        prompt_mutation_data, prompt_search_data, resolved, to_data,
    },
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// Who drives the runtime's lanes while a request waits for its answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaneDriver {
    /// The calling thread drives every lane until the Library is idle (a command-line host that
    /// owns the runtime).
    Inline,
    /// Another host (the desktop) drives the lanes; the calling thread blocks on the answer and
    /// must not be a lane thread.
    External,
}

/// Whether a request only reads, stores a request for the user, changes the Library, spends,
/// reads an eval transcript, or grants trust.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Access {
    Read,
    /// Stores something for the user to decide (a proposed source) or records a check; changes
    /// nothing the user relies on.
    Propose,
    Write,
    /// Starts the user's harness CLIs with their logins and spends their tokens: running,
    /// drafting or stopping evals. Agents need "Agents can run evals" (see the module docs).
    Spend,
    /// Reads an eval trial's transcript, which then goes to the agent's model provider. Agents
    /// need "Agents can read eval transcripts" as well as "Agents can run evals".
    ReadTranscript,
    /// Grants trust: only the user, in the app, may (see the module docs).
    Trust,
}

/// Every agent setting [`admit`] reads: what agents may change, and whether they may run evals
/// and read their transcripts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AgentPolicy {
    pub writes: AgentWritePolicy,
    pub evals: AgentEvalPolicy,
    pub transcripts: AgentTranscriptPolicy,
}

/// A write policy alone: evals and transcripts off.
impl From<AgentWritePolicy> for AgentPolicy {
    fn from(writes: AgentWritePolicy) -> Self {
        Self {
            writes,
            ..Self::default()
        }
    }
}

/// Where the `approval_denied` for an agent eval names the setting to turn on.
pub const EVALS_OFF: &str = "Agents can't run evals. The user can turn this on in Kitling → \
    Settings → Agents → Agents can run evals.";

/// Where the `approval_denied` for an agent transcript read names the setting to turn on.
pub const TRANSCRIPTS_OFF: &str = "Agents can't read eval transcripts. The user can turn this \
    on in Kitling → Settings → Agents → Agents can read eval transcripts.";

impl Access {
    /// Classifies `request`. Unknown shapes are writes, so new operations fail closed. A
    /// request is a trust grant exactly when the mutation it becomes is one
    /// (`LibraryMutation::is_trust_grant`), the one classification the engine also enforces.
    #[must_use]
    pub fn of(request: &Request) -> Self {
        if let Some((operation, _)) = crate::upstream_access::SourceOperation::of(request) {
            return operation.access();
        }
        match request {
            Request::Status
            | Request::ResourceList { .. }
            | Request::ResourceGet { .. }
            | Request::ResourceHistory { .. }
            | Request::ProposalList { .. }
            | Request::PromptList { .. }
            | Request::PromptSearch { .. }
            | Request::PromptGet { .. }
            | Request::ContextList { .. }
            | Request::ContextSearch { .. }
            | Request::ContextGet { .. }
            | Request::ContextRender { .. }
            | Request::ContextDocumentList { .. }
            | Request::ContextDocumentGet { .. }
            | Request::InstallPlan { .. }
            | Request::ResourceDelete { dry_run: true, .. }
            | Request::InstallApply { dry_run: true, .. }
            | Request::Uninstall { dry_run: true, .. }
            | Request::EvalPlan(_)
            | Request::EvalStatus { .. }
            | Request::EvalResults { .. }
            | Request::EvalSuiteGet { .. } => Self::Read,
            Request::EvalStart(_) | Request::EvalCancel { .. } | Request::EvalCasesDraft { .. } => {
                Self::Spend
            }
            Request::EvalTrial { .. } => Self::ReadTranscript,
            _ if grants_trust(request) => Self::Trust,
            _ => Self::Write,
        }
    }
}

/// Whether `request` becomes a trust-granting mutation.
fn grants_trust(request: &Request) -> bool {
    let context = EngineContext {
        generation: engine::ids::Generation::default(),
        now: String::new(),
        now_ms: 0,
    };
    // Only the requests that can become trust grants are converted, so no other request is
    // copied for classification.
    matches!(
        request,
        Request::Import { .. } | Request::FileApprove { .. }
    ) && matches!(
        request.clone().into_engine(&context),
        Ok(EngineRequest::Command(command)) if matches!(
            *command,
            LibraryCommand::Mutate { ref mutation, .. } if mutation.is_trust_grant()
        )
    )
}

/// Applies the agent write policy to one request.
///
/// # Errors
///
/// Returns `approval_denied` when agent writes are off, and `approval_required` when an agent
/// asks for a trust grant.
pub fn authorize(
    request: &Request,
    actor: &Actor,
    policy: impl Into<AgentPolicy>,
) -> Result<(), ErrorBody> {
    admit(Access::of(request), actor, policy)
}

/// Admits one access level for `actor` under `policy`.
///
/// This is the one rule every request and source operation shares. Only `agent:*` callers are
/// restricted: reads always run; changes need agent writes on; spending needs "Agents can run
/// evals"; a transcript needs that and "Agents can read eval transcripts"; trust grants only the
/// user makes.
///
/// # Errors
///
/// Returns `approval_denied` naming the setting that is off, and `approval_required` for any
/// trust grant.
pub fn admit(
    access: Access,
    actor: &Actor,
    policy: impl Into<AgentPolicy>,
) -> Result<(), ErrorBody> {
    if actor.kind() != ActorKind::Agent {
        return Ok(());
    }
    let policy = policy.into();
    let denied = |message: &str| Err(ErrorBody::new(ErrorCode::ApprovalDenied, message));
    let evals_on = policy.evals == AgentEvalPolicy::On;
    match access {
        Access::Trust => Err(ErrorBody::new(
            ErrorCode::ApprovalRequired,
            "only the user can approve permissions, in Kitling; agents cannot",
        )),
        Access::Read => Ok(()),
        Access::Propose | Access::Write => match policy.writes {
            AgentWritePolicy::On => Ok(()),
            AgentWritePolicy::Off => {
                denied("agent writes are turned off for this Kitling user; agents may only read")
            }
        },
        Access::Spend if evals_on => Ok(()),
        Access::Spend => denied(EVALS_OFF),
        Access::ReadTranscript if !evals_on => denied(EVALS_OFF),
        Access::ReadTranscript => match policy.transcripts {
            AgentTranscriptPolicy::On => Ok(()),
            AgentTranscriptPolicy::Off => denied(TRANSCRIPTS_OFF),
        },
    }
}

/// The `waiting_for_you` entry for a skill an agent created, which the model will not use on
/// its own: a new Resource does not allow model invocation until the user turns it on in
/// Kitling. `None` for anything else.
fn model_invocation_waiting(written: &ResourceDetail) -> Option<WaitingDto> {
    let resource = &written.resource;
    (resource.kind == domain::resource::ResourceKind::Skill
        && !resource.invocation_policy.allow_model_invocation)
        .then(|| WaitingDto::ModelInvocation {
            message: "the model won't use this skill on its own until the user allows it in \
                      Kitling; until then it runs only when asked for by name"
                .to_owned(),
            url: ApprovalLink::ModelInvocation(resource.id.clone()).url(),
        })
}

/// Create-time Harness delivery as response data. `deferred` means automatic work was paused,
/// so the queued reconciliation delivers the Resource later.
fn delivery_dto(delivery: Option<&CreatedResourceDelivery>) -> DeliveryDto {
    match delivery {
        None => DeliveryDto::Deferred,
        Some(CreatedResourceDelivery::Unverified) => DeliveryDto::Unverified,
        Some(CreatedResourceDelivery::NoCompatibleHarness) => DeliveryDto::NoCompatibleHarness,
        Some(CreatedResourceDelivery::ProvidedByPlugin) => DeliveryDto::ProvidedByPlugin,
        Some(CreatedResourceDelivery::AwaitingPluginCheck) => DeliveryDto::AwaitingPluginCheck,
        Some(CreatedResourceDelivery::Attempted(outcome)) => DeliveryDto::Attempted {
            delivered: outcome.delivered.clone(),
            failed: outcome.failed.clone(),
            collisions: outcome.collisions.clone(),
        },
    }
}

/// Command-line trust requests are the user's to decide; agents never see them.
fn hide_trust_requests_from_agents(
    actor: &Actor,
    proposals: &mut Vec<domain::content_proposal::ContentProposal>,
) {
    if actor.kind() == ActorKind::Agent {
        proposals.retain(|proposal| {
            !matches!(
                proposal.change,
                domain::content_proposal::ProposedChange::Trust(_)
            )
        });
    }
}

/// A plain summary of a trust grant for the Review list.
fn trust_summary(request: &Request) -> String {
    match request {
        Request::FileApprove { files, .. } => match files.len() {
            1 => format!("Allow {}", files[0].path),
            count => format!("Allow {count} files"),
        },
        Request::Import { path, review, .. } => {
            let name = Path::new(path)
                .file_name()
                .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
            // The folder name is the caller's; keep it short. Screens show it through the
            // sanitiser.
            let name = name.chars().take(60).collect::<String>();
            let allowed = review.as_ref().map_or(0, |review| review.allow.len());
            format!("Install {name} with {allowed} allowed")
        }
        _ => "Approve a request".to_owned(),
    }
}

/// What every failed fetch of a preview from anything but the app says: one kind, with no
/// server text (sources plan, Access: a preview from anything but the app is anonymous).
const ANONYMOUS_PREVIEW_FAILED: &str =
    "the source could not be read without signing in; add it in Kitling to use your sign-in";

/// The wire error of a source that could not be fetched or previewed: a stable code and the
/// typed, sanitised message (over ssh, the kind alone). An anonymous preview's failed fetch is
/// one error kind with no server text; a source refused before git ran, or a missing or old
/// `git`, says so.
fn source_error(
    error: &crate::sources::SourceError,
    kind: &domain::upstream::UpstreamSourceKind,
    anonymous: bool,
) -> HostError {
    use crate::sources::SourceErrorKind as Kind;
    if anonymous
        && matches!(error, crate::sources::SourceError::Git(_))
        && !matches!(
            error.kind(),
            Kind::Refused | Kind::MissingGit | Kind::OldGit
        )
    {
        return HostError::Failed(ErrorBody::new(
            ErrorCode::NotFound,
            ANONYMOUS_PREVIEW_FAILED,
        ));
    }
    let code = match error.kind() {
        Kind::Refused
        | Kind::TooLarge
        | Kind::TooManyFiles
        | Kind::BundleRefused
        | Kind::Marketplace
        | Kind::CatalogRefused
        | Kind::NothingToAdd
        | Kind::Unsupported
        | Kind::MissingGit
        | Kind::OldGit => ErrorCode::Usage,
        Kind::RepositoryNotFound
        | Kind::ReferenceNotFound
        | Kind::FolderNotFound
        | Kind::SkillNotFound
        | Kind::SignIn
        | Kind::NotInCatalog
        | Kind::PluginUnavailable
        | Kind::Moved => ErrorCode::NotFound,
        Kind::Offline | Kind::Timeout => ErrorCode::Busy,
        Kind::DigestMismatch | Kind::Other => ErrorCode::Internal,
    };
    HostError::Failed(ErrorBody::new(
        code,
        crate::sources::failure_text(error, kind),
    ))
}

/// The Resource etag a request was reviewed against, when it carries one.
fn reviewed_resource_etag(request: &Request) -> Option<&str> {
    match request {
        Request::ResourceUpdate { if_match, .. }
        | Request::ResourceDelete { if_match, .. }
        | Request::ResourcePublish { if_match, .. } => Some(if_match),
        Request::ResourcePropose { if_match, .. }
        | Request::InstallPlan { if_match, .. }
        | Request::InstallApply { if_match, .. }
        | Request::Uninstall { if_match, .. } => if_match.as_deref(),
        _ => None,
    }
}

type PolicySource = Box<dyn Fn() -> AgentWritePolicy + Send + Sync>;

/// The time spend is recorded and budgeted at: the user's local time, so the daily budget
/// refills at local midnight. Tests fix it.
pub type Clock = Arc<dyn Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync>;
type EvalSettingsSource = Box<dyn Fn() -> AgentEvalSettings + Send + Sync>;
type EvalSetupSource = Box<dyn Fn() -> Option<EvalSetup> + Send + Sync>;

/// The stored eval settings. This crate's unit tests never read the real user's files, so a
/// host built there starts with evals off unless a test sets them.
fn stored_eval_settings() -> AgentEvalSettings {
    if cfg!(test) {
        AgentEvalSettings::default()
    } else {
        load_agent_eval_settings()
    }
}

/// Set up evals as saved in the app; `None` until it is. This crate's unit tests never read
/// the real user's files, so a host built there isn't set up unless a test sets it.
fn stored_eval_setup() -> Option<EvalSetup> {
    if cfg!(test) { None } else { load_eval_setup() }
}

/// Executes protocol requests against one Library runtime.
pub struct Host {
    runtime: Arc<LibraryRuntime>,
    driver: LaneDriver,
    policy: PolicySource,
    eval_settings: EvalSettingsSource,
    /// Set up evals: what drafts and runs use, and refuse without.
    eval_setup: EvalSetupSource,
    draft_observer: Option<DraftObserver>,
    agent_change_observer: Option<AgentChangeObserver>,
    /// Limits on the source requests agents and the command line can repeat.
    source_checks: std::sync::Mutex<crate::upstream_access::UpdateCheckLimiter>,
    /// `git` for source previews and checks, found only when one runs.
    git: Arc<crate::git::sources::GitSources>,
    /// Set by [`Host::interrupt`] (process shutdown): stops a fetch in flight.
    cancel: Arc<std::sync::atomic::AtomicBool>,
    /// Where eval runs start harnesses: set in the app, which keeps runs going between
    /// requests; `None` in a short-lived `kitling` process, which runs none.
    eval_environment: Option<crate::evals::EvalEnvironment>,
    /// The eval runs agents started here.
    agent_runs: crate::agent_runs::AgentRuns,
    clock: Clock,
}

type DraftObserver = Box<dyn Fn() + Send + Sync>;
type AgentChangeObserver = Box<dyn Fn(&AgentChange) + Send + Sync>;

/// Why a request stopped before producing data. Either way the caller receives a failure
/// response.
#[derive(Debug)]
enum HostError {
    /// A failure described by its code and message alone.
    Failed(ErrorBody),
    /// A conflict because the Resource changed since the caller reviewed it
    /// ([`FailureClass::StaleResource`]); its message names the reviewed etag when the request
    /// carries one.
    StaleResource(ErrorBody),
    /// A failure that carries data, such as a conflict reporting the current entity.
    Answered(Box<Response>),
    /// A failure after `git` reached the remote: a rate-limited request keeps the budget it
    /// spent, so a caller cannot repeat slow or failing fetches for free.
    Spent(ErrorBody),
}

impl From<ErrorBody> for HostError {
    fn from(error: ErrorBody) -> Self {
        Self::Failed(error)
    }
}

impl From<Box<Response>> for HostError {
    fn from(response: Box<Response>) -> Self {
        Self::Answered(response)
    }
}

impl From<CommandFailure> for HostError {
    fn from(failure: CommandFailure) -> Self {
        Self::classified(&failure.class, failure.detail)
    }
}

impl From<SupervisorError> for HostError {
    fn from(error: SupervisorError) -> Self {
        Self::classified(&error.failure_class(), error.to_string())
    }
}

impl HostError {
    /// A failure by its class. A taken name is a conflict whose `data.existing` names the
    /// Resource that has it, so a caller can read or change that one instead.
    fn classified(class: &FailureClass, detail: String) -> Self {
        let error = ErrorBody::new(ErrorCode::from_failure(class), detail);
        match class {
            FailureClass::NameTaken(taken) => Self::Answered(Box::new(Response::failure(
                error,
                Some(serde_json::json!({
                    "existing": {
                        "id": taken.id.as_str(),
                        "slug": taken.slug.as_str(),
                        "kind": taken.kind.wire_value(),
                    }
                })),
            ))),
            FailureClass::StaleResource => Self::StaleResource(error),
            _ => Self::Failed(error),
        }
    }

    fn internal(detail: impl Into<String>) -> Self {
        Self::Failed(ErrorBody::new(ErrorCode::Internal, detail))
    }

    fn into_response(self) -> Response {
        match self {
            Self::Failed(error) | Self::Spent(error) | Self::StaleResource(error) => {
                Response::failure(error, None)
            }
            Self::Answered(response) => *response,
        }
    }
}

type Handled<T> = Result<T, HostError>;

/// Fails a result the engine superseded or cancelled instead of answering.
fn settled(result: CommandResult) -> Handled<CommandResult> {
    match result {
        CommandResult::Stale | CommandResult::Cancelled => {
            command_data(&result)?;
            Ok(result)
        }
        result => Ok(result),
    }
}

impl Host {
    /// A host that reads the persisted agent write policy for every request.
    #[must_use]
    pub fn new(runtime: Arc<LibraryRuntime>, driver: LaneDriver) -> Self {
        // An external driver (the app) runs the first plugin observation on its maintenance
        // lane as soon as the Library opens. An inline host reads plugin records only before a
        // request that can deliver (see `Self::handle_authorized`), so a read-only command does
        // no plugin I/O.
        if driver == LaneDriver::External {
            runtime.request_plugin_observation();
        }
        Self {
            runtime,
            driver,
            policy: Box::new(load_agent_write_policy),
            eval_settings: Box::new(stored_eval_settings),
            eval_setup: Box::new(stored_eval_setup),
            draft_observer: None,
            agent_change_observer: None,
            source_checks: std::sync::Mutex::default(),
            git: Arc::new(crate::git::sources::GitSources::new(None)),
            cancel: Arc::default(),
            eval_environment: (driver == LaneDriver::External && !cfg!(test))
                .then(crate::evals::EvalEnvironment::of_process),
            agent_runs: crate::agent_runs::AgentRuns::default(),
            clock: Arc::new(|| chrono::Local::now().fixed_offset()),
        }
    }

    /// Runs eval trials in `environment` (stand-in harnesses in tests), here even when the
    /// host does not drive its own lanes.
    #[must_use]
    pub fn with_eval_environment(mut self, environment: crate::evals::EvalEnvironment) -> Self {
        self.eval_environment = Some(environment);
        self
    }

    /// Replaces the clock spend is recorded and budgeted at.
    #[must_use]
    pub fn with_clock(
        mut self,
        clock: impl Fn() -> chrono::DateTime<chrono::FixedOffset> + Send + Sync + 'static,
    ) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Replaces the per-caller-class limit on source checks, so a test reaches it in a few
    /// requests instead of [`crate::upstream_access::MAX_CHECKS_PER_SESSION`].
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_source_checks(
        mut self,
        limiter: crate::upstream_access::UpdateCheckLimiter,
    ) -> Self {
        self.source_checks = std::sync::Mutex::new(limiter);
        self
    }

    /// Shares `git` (and its one-fetch-at-a-time slot and cache) with the embedding app, and
    /// records this Library's references in that cache whenever its sources change.
    #[must_use]
    pub fn with_git_sources(mut self, git: Arc<crate::git::sources::GitSources>) -> Self {
        self.runtime.track_source_references(Arc::clone(&git));
        self.git = git;
        self
    }

    /// Stops a fetch in flight for good (process shutdown): its `git` process group is killed
    /// within the watchdog's poll, and every later fetch is cancelled at once.
    pub fn interrupt(&self) {
        self.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The one teardown of a served Library, for every way it stops being served: interrupts the
    /// host's fetches, cancels the runtime's active operations, and closes its admission and
    /// scheduler, so a session still holding the host runs nothing more on it. The ownership lock
    /// goes when the last reference to the runtime drops.
    pub fn close(&self) {
        self.interrupt();
        self.runtime.close();
    }

    /// Whether [`Self::interrupt`] has run: every fetch this host starts or runs now stops.
    #[must_use]
    pub fn interrupted(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Calls `observer` after this host stores or clears a Resource draft (an agent proposal),
    /// so an embedding app can refresh its draft views; those writes bypass the write FIFO.
    #[must_use]
    pub fn with_draft_observer(mut self, observer: impl Fn() + Send + Sync + 'static) -> Self {
        self.draft_observer = Some(Box::new(observer));
        self
    }

    /// Calls `observer` after an agent's change to a Resource applied, with the version before
    /// it, so an embedding app can say what changed and offer Undo.
    #[must_use]
    pub fn with_agent_change_observer(
        mut self,
        observer: impl Fn(&AgentChange) + Send + Sync + 'static,
    ) -> Self {
        self.agent_change_observer = Some(Box::new(observer));
        self
    }

    /// Tells the draft observer that Prompt or Context proposals changed.
    fn proposals_changed(&self) {
        if let Some(observer) = &self.draft_observer {
            observer();
        }
    }

    /// Replaces the policy source; tests and embedders use a fixed policy.
    #[must_use]
    pub fn with_policy(
        mut self,
        policy: impl Fn() -> AgentWritePolicy + Send + Sync + 'static,
    ) -> Self {
        self.policy = Box::new(policy);
        self
    }

    /// Replaces the eval settings source ("Agents can run evals", transcripts and the budget);
    /// tests and embedders use fixed settings.
    #[must_use]
    pub fn with_eval_settings(
        mut self,
        settings: impl Fn() -> AgentEvalSettings + Send + Sync + 'static,
    ) -> Self {
        self.eval_settings = Box::new(settings);
        self
    }

    /// Replaces the Set up evals source; tests and embedders use a fixed setup.
    #[must_use]
    pub fn with_eval_setup(
        mut self,
        setup: impl Fn() -> Option<EvalSetup> + Send + Sync + 'static,
    ) -> Self {
        self.eval_setup = Box::new(setup);
        self
    }

    /// Every agent setting, read now.
    fn agent_policy(&self) -> AgentPolicy {
        let evals = (self.eval_settings)();
        AgentPolicy {
            writes: (self.policy)(),
            evals: evals.evals,
            transcripts: evals.transcripts,
        }
    }

    /// `status`'s `agent_evals`: the settings, the budget and today's spend.
    fn agent_evals_status(&self) -> Handled<protocol::response::AgentEvalsDto> {
        use protocol::response::{AgentEvalsDto, SpendDto};
        let settings = (self.eval_settings)();
        let now = (self.clock)();
        let spent = crate::agent_spend::spent_today(&self.runtime, &now)
            .map_err(|error| HostError::internal(error.to_string()))?;
        let left = crate::agent_spend::remaining(settings.budget.per_day, spent);
        let limit = |limit: crate::preferences::SpendLimit| SpendDto {
            tokens: limit.tokens,
            usd: limit
                .usd_cents
                .map(|cents| crate::agent_spend::usd_text(cents.saturating_mul(10_000))),
        };
        Ok(AgentEvalsDto {
            enabled: settings.evals_on(),
            transcripts: settings.transcripts_on(),
            budget_per_run: limit(settings.budget.per_run),
            budget_per_day: limit(settings.budget.per_day),
            spent_today: SpendDto {
                tokens: spent.tokens,
                usd: spent.usd_micros.map(crate::agent_spend::usd_text),
            },
            remaining_today: SpendDto {
                tokens: left.tokens,
                usd: left.usd_micros.map(crate::agent_spend::usd_text),
            },
        })
    }

    #[must_use]
    pub const fn runtime(&self) -> &Arc<LibraryRuntime> {
        &self.runtime
    }

    /// Handles one request on behalf of the app session.
    #[must_use]
    pub fn handle(&self, envelope: RequestEnvelope) -> Response {
        self.handle_as(envelope, &Actor::app())
    }

    /// Handles one request; `session` is the handshake actor the envelope may override.
    #[must_use]
    pub fn handle_as(&self, envelope: RequestEnvelope, session: &Actor) -> Response {
        let reviewed = reviewed_resource_etag(&envelope.request).map(str::to_owned);
        match self.try_handle(envelope, session) {
            Ok(response) => response,
            Err(HostError::StaleResource(mut error)) => {
                if let Some(etag) = reviewed {
                    // The engine's detail names internal operations; callers only need the
                    // stale etag.
                    error.message = format!("the resource changed since {etag}");
                }
                Response::failure(error, None)
            }
            Err(error) => error.into_response(),
        }
    }

    fn try_handle(&self, envelope: RequestEnvelope, session: &Actor) -> Handled<Response> {
        let actor = envelope.actor(session)?;
        authorize(&envelope.request, &actor, self.agent_policy())?;
        // Source requests agents and the command line can repeat are limited per caller class
        // and source. Budget is reserved on admission (so concurrent requests cannot pass one
        // check together) and refunded when the request fails before reaching a remote, so
        // unknown ids and refused input cost nothing.
        let rate_limited = crate::upstream_access::SourceOperation::of(&envelope.request)
            .filter(|(operation, _)| operation.is_rate_limited())
            .map(|(_, source_id)| source_id.map(str::to_owned))
            .zip(crate::upstream_access::session_of(&actor));
        let source_checks = || {
            self.source_checks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let reservation = rate_limited
            .map(|(source_id, session)| {
                source_checks()
                    .reserve(source_id.as_deref(), session, std::time::Instant::now())
                    .map_err(|refused| ErrorBody::new(ErrorCode::Busy, refused.to_string()))
            })
            .transpose()?;
        let response = self.handle_authorized(envelope, &actor);
        if let Some(reservation) = reservation
            && !response.as_ref().is_ok_and(|response| response.ok)
            && !matches!(response, Err(HostError::Spent(_)))
        {
            source_checks().refund(reservation);
        }
        response
    }

    #[allow(clippy::too_many_lines)]
    fn handle_authorized(&self, envelope: RequestEnvelope, actor: &Actor) -> Handled<Response> {
        let actor = actor.clone();
        let access = Access::of(&envelope.request);
        if access == Access::Trust && actor.kind() == ActorKind::Cli {
            return self.request_trust(&envelope.request, &actor);
        }
        if self.driver == LaneDriver::Inline
            && (matches!(access, Access::Write | Access::Trust)
                || matches!(
                    envelope.request,
                    Request::InstallPlan { .. } | Request::InstallApply { .. }
                ))
        {
            // Observe the harness plugins (stamp-cached, so cheap when nothing changed) before
            // a request that mutates anything or plans an install, so neither decides delivery
            // without them and the reconciliation a first observation may queue lands before
            // the plan.
            self.runtime.request_plugin_observation();
            self.runtime.run_until_idle();
        }
        let context = self.context()?;
        let (data, etag) = match envelope.request.into_engine(&context)? {
            EngineRequest::Status => (
                to_data(
                    &StatusDto::from(&self.status()?)
                        .with_agent_writes((self.policy)() == AgentWritePolicy::On)
                        .with_agent_evals(self.agent_evals_status()?),
                )?,
                None,
            ),
            EngineRequest::Command(command) => {
                let is_create = matches!(
                    *command,
                    LibraryCommand::Mutate {
                        mutation: LibraryMutation::CreateResource { .. },
                        ..
                    }
                );
                let answer = self.answer(*command, &actor)?;
                let created = is_create.then_some(answer.delivery.as_ref());
                self.command_answer(&answer.result, &answer.result, &actor, created)?
            }
            EngineRequest::Resolve { selector, then } => self.resolve(&selector, *then, &actor)?,
            EngineRequest::Prompt(command) => {
                prompt_data_for(&self.runtime.read_prompts(command)?)?
            }
            EngineRequest::PromptSearch(request) => (
                prompt_search_data(
                    &self
                        .runtime
                        .read_prompts(PromptCommand::ReadPage(request))?,
                )?,
                None,
            ),
            EngineRequest::PromptMutation(mutation) => self.prompt_mutation(*mutation, actor)?,
            EngineRequest::PromptPatch(patch) => {
                let PromptCommandResult::Prompt(current) =
                    self.runtime.read_prompts(PromptCommand::Read {
                        id: patch.id.clone(),
                    })?
                else {
                    return Err(HostError::internal(
                        "the engine answered a Prompt read with another result",
                    ));
                };
                self.prompt_mutation(patch.into_mutation(&current), actor)?
            }
            EngineRequest::Context(command) => context_data(&self.runtime.read_contexts(command)?)?,
            EngineRequest::ContextSearch(request) => (
                context_search_data(
                    &self
                        .runtime
                        .read_contexts(ContextCommand::ReadCollections(request))?,
                )?,
                None,
            ),
            EngineRequest::ContextMutation(mutation) => self.context_mutation(*mutation, actor)?,
            EngineRequest::ContextPatch(patch) => {
                let ContextCommandResult::Collection(current) =
                    self.runtime.read_contexts(ContextCommand::ReadCollection {
                        id: patch.id.clone(),
                    })?
                else {
                    return Err(HostError::internal(
                        "the engine answered a Context read with another result",
                    ));
                };
                self.context_mutation(patch.into_mutation(&current), actor)?
            }
            EngineRequest::ContextDocumentPatch(patch) => {
                let ContextCommandResult::Document(current) =
                    self.runtime.read_contexts(ContextCommand::ReadDocument {
                        id: patch.id.clone(),
                    })?
                else {
                    return Err(HostError::internal(
                        "the engine answered a Context Document read with another result",
                    ));
                };
                self.context_mutation(patch.into_mutation(&current), actor)?
            }
            EngineRequest::Source(request) => self.source(request, &actor)?,
            EngineRequest::Eval(request) => self.eval(*request, &actor)?,
            EngineRequest::AllProposals { limit } => {
                let drafts = self.answer(
                    LibraryCommand::ReadResourceDrafts {
                        generation: self.generation()?,
                        resource_id: None,
                        limit,
                    },
                    &actor,
                )?;
                let CommandResult::ResourceDrafts { drafts, .. } = &drafts.result else {
                    // A superseded or cancelled read fails with its own error.
                    command_data(&drafts.result)?;
                    return Err(HostError::internal(
                        "the engine answered a proposal read with another result",
                    ));
                };
                let ContextCommandResult::Proposals(mut others) = self
                    .runtime
                    .read_contexts(ContextCommand::ReadProposals { limit })?
                else {
                    return Err(HostError::internal(
                        "the engine answered a proposal read with another result",
                    ));
                };
                hide_trust_requests_from_agents(&actor, &mut others);
                let proposals = ProposalListDto {
                    proposals: drafts.iter().map(ProposalDto::from).collect(),
                    prompts_and_contexts: others,
                };
                (to_data(&proposals)?, None)
            }
        };
        Ok(Response::success(data, etag))
    }

    /// Applies one Prompt mutation as `actor`.
    fn prompt_mutation(
        &self,
        mutation: PromptMutation,
        actor: Actor,
    ) -> Handled<(Value, Option<String>)> {
        let response = self.runtime.submit_mutation(mutation, actor)?;
        let outcome = self.wait(response)?;
        if matches!(outcome, PromptMutationOutcome::Proposed(_)) {
            self.proposals_changed();
        }
        Ok(prompt_mutation_data(&outcome)?)
    }

    /// Applies one Context mutation as `actor`.
    fn context_mutation(
        &self,
        mutation: ContextMutation,
        actor: Actor,
    ) -> Handled<(Value, Option<String>)> {
        let touches_proposals = matches!(
            mutation,
            ContextMutation::ProposeSource { .. } | ContextMutation::DismissProposal { .. }
        );
        let response = self.runtime.submit_mutation(mutation, actor)?;
        let outcome = self.wait(response)?;
        if touches_proposals {
            self.proposals_changed();
        }
        Ok(context_mutation_data(&outcome)?)
    }

    /// Fetches and previews a git source, or checks one configured source for an update. Errors
    /// carry only typed, sanitised text, never git's raw stderr. A preview from anything but the
    /// app is anonymous; everyone but the app waits only a moment for the fetch slot.
    fn source(&self, request: SourceRequest, actor: &Actor) -> Handled<(Value, Option<String>)> {
        let cancel = &*self.cancel;
        match request {
            SourceRequest::Preview(source) => {
                let caller = crate::git::sources::Caller::previewing(actor, cancel);
                let preview =
                    crate::sources::preview_git(&self.runtime, &self.git, &source, None, caller)
                        .map_err(|error| {
                            let failed = source_error(&error, &source.kind(), caller.anonymous);
                            // Every failure but `git`'s own before it ran comes after the fetch.
                            let reached = match &error {
                                crate::sources::SourceError::Git(git) => git.reached_the_remote(),
                                _ => true,
                            };
                            match failed {
                                HostError::Failed(body) if reached => HostError::Spent(body),
                                failed => failed,
                            }
                        })?;
                let skipped = preview
                    .skipped
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect::<Vec<_>>();
                // A preview installs nothing here; what it fetched is collected unless a
                // Library on this machine references it.
                if let Err(error) = crate::sources::collect_after_preview(
                    &self.runtime,
                    &self.git,
                    &source.url,
                    caller,
                ) {
                    tracing::info!(%error, "could not collect the git cache after a preview");
                }
                Ok((
                    to_data(&protocol::sources::SourcePreviewDto::new(
                        &preview.preview,
                        &skipped,
                    ))?,
                    None,
                ))
            }
            SourceRequest::Check(source_id) => {
                let status = crate::sources::source_status(&self.runtime, &source_id)?;
                let access = crate::sources::UpdateAccess {
                    git: Some(&self.git),
                    ..crate::sources::UpdateAccess::default()
                };
                let now_ms = chrono::Utc::now().timestamp_millis();
                // The outcome is recorded, and the status read next shows it.
                let _checked = crate::sources::check_source(
                    &self.runtime,
                    access,
                    &status,
                    now_ms,
                    crate::git::sources::Caller::checking(actor, &status.source.kind, cancel),
                )?;
                let status = crate::sources::source_status(&self.runtime, &source_id)?;
                Ok((to_data(&protocol::sources::SourceDto::from(&status))?, None))
            }
        }
    }

    /// Stores a command-line trust grant as a `trust` proposal for the user to decide in the
    /// app, and answers `approval_required` with its id. The app re-reads what the request names
    /// and the grant happens only in its review.
    fn request_trust(&self, request: &Request, actor: &Actor) -> Handled<Response> {
        let serialized = serde_json::to_string(request).map_err(|error| {
            HostError::internal(format!("could not store the request: {error}"))
        })?;
        let response = self.runtime.submit_mutation(
            ContextMutation::ProposeTrust {
                title: trust_summary(request),
                request: serialized,
            },
            actor.clone(),
        )?;
        let ContextMutationOutcome::Proposed(proposal) = self.wait(response)? else {
            return Err(HostError::internal(
                "the engine answered a trust request with another result",
            ));
        };
        self.proposals_changed();
        Ok(Response::failure(
            ErrorBody::new(
                ErrorCode::ApprovalRequired,
                "waiting for you to approve it in Kitling (Review)",
            ),
            Some(serde_json::json!({ "request_id": proposal.id, "status": "pending" })),
        ))
    }

    /// The Library status, without queueing or driving any scheduler work.
    ///
    /// The desktop publishes a fresh model as its lanes run, so an external host reads it. A
    /// command-line runtime has not indexed yet, so an inline host reads the index once through
    /// a direct read-only status query on the maintenance adapter; unlike a scheduled reconcile
    /// or refresh, that queues no Harness reconciliation and writes no ledger or recovery rows.
    fn status(&self) -> Handled<engine::read_models::LibraryStatusReadModel> {
        if self.driver == LaneDriver::External {
            return self
                .runtime
                .coordinator()
                .read_model()
                .map_err(|error| HostError::internal(error.to_string()));
        }
        // Status is strictly read-only: `ReadStatus` never writes the operation ledger or
        // completes install recoveries the way a maintenance `Refresh` may.
        let read_status = LibraryCommand::ReadStatus {
            generation: self.generation()?,
        };
        match self.runtime.coordinator().execute_maintenance(read_status) {
            Ok(CommandResult::Completed { read_model, .. }) => Ok(read_model),
            Ok(result) => settled(result).and_then(|_| {
                Err(HostError::internal(
                    "the engine answered a status read with another result",
                ))
            }),
            Err(error) => Err(CommandFailure::from_coordinator(&error).into()),
        }
    }

    fn context(&self) -> Handled<EngineContext> {
        let now = chrono::Utc::now();
        Ok(EngineContext {
            generation: self.generation()?,
            now: now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            now_ms: u64::try_from(now.timestamp_millis()).unwrap_or(1),
        })
    }

    fn generation(&self) -> Handled<engine::ids::Generation> {
        self.runtime
            .coordinator()
            .current_generation()
            .map_err(|error| CommandFailure::from(error).into())
    }

    /// Resolves the selector, runs the resolved action, then its follow-up.
    fn resolve(
        &self,
        selector: &ResourceSelector,
        then: ResolvedAction,
        actor: &Actor,
    ) -> Handled<(Value, Option<String>)> {
        let resolution = self.command(
            LibraryCommand::ResolveResource {
                generation: self.generation()?,
                selector: selector.clone(),
            },
            actor,
        )?;
        let CommandResult::ResourceResolution { resolution, .. } = resolution else {
            return Err(HostError::internal(
                "the engine answered a resolution with another result",
            ));
        };
        let resolved = resolved(resolution, &selector.value)?;
        let then = self.discover_install_target(then, &resolved, actor)?;
        let then = if then.keeps_stored_fields() {
            then.with_stored_fields(&self.read_resource(&resolved.resource_id, actor)?.resource)
        } else {
            then
        };
        let (command, follow_up) = then.into_command(&resolved, self.generation()?)?;
        let result = self.command(command, actor)?;
        let applied = match follow_up.into_command(&result, self.generation()?)? {
            Some(apply) => Some(self.command(apply, actor)?),
            None => None,
        };
        let written = applied.as_ref().unwrap_or(&result);
        self.command_answer(written, &result, actor, None)
    }

    /// `data` and etag for `written`, a command's result, with what the host adds: for a
    /// mutation that wrote a Resource, its `slug` (and for a create or import, which commits no
    /// etag of its own, the etag the next update needs), a create's `delivery` (`created`), and
    /// what an agent's change (`reported`) left waiting for the user; for a page of Resources,
    /// each entry's `slug`.
    #[expect(
        clippy::option_option,
        reason = "`None` is not a create; `Some(None)` is a create whose delivery was deferred"
    )]
    fn command_answer(
        &self,
        written: &CommandResult,
        reported: &CommandResult,
        actor: &Actor,
        created: Option<Option<&CreatedResourceDelivery>>,
    ) -> Handled<(Value, Option<String>)> {
        match written {
            CommandResult::Mutation { outcome, .. } => {
                let mut mutation = MutationDto::from(outcome);
                let mut etag = MutationDto::etag(outcome);
                let detail = self.written_resource(outcome, actor)?;
                if let Some(detail) = &detail {
                    detail.resource.slug.as_str().clone_into(&mut mutation.slug);
                    if etag.is_none() {
                        etag = Some(ResourceDto::etag(detail));
                    }
                }
                mutation.delivery = created.map(delivery_dto);
                mutation
                    .waiting_for_you
                    .extend(self.report_agent_change(actor, reported)?);
                if created.is_some()
                    && actor.kind() == ActorKind::Agent
                    && let Some(detail) = &detail
                {
                    mutation
                        .waiting_for_you
                        .extend(model_invocation_waiting(detail));
                }
                Ok((to_data(&mutation)?, etag))
            }
            CommandResult::Page { page, .. } => {
                let mut listed = PageDto::<ResourceSummaryDto>::from(page);
                self.fill_list_slugs(&mut listed.entries, actor)?;
                Ok((to_data(&listed)?, None))
            }
            written => {
                self.report_agent_change(actor, reported)?;
                Ok(command_data(written)?)
            }
        }
    }

    /// The Resource `outcome` wrote (or saved an attempt at), as written (as published, for an
    /// attempt).
    fn written_resource(
        &self,
        outcome: &engine::mutations::MutationOutcome,
        actor: &Actor,
    ) -> Handled<Option<Box<ResourceDetail>>> {
        use engine::mutations::MutationOutcome;
        let resource_id = match outcome {
            MutationOutcome::Resource { resource_id }
            | MutationOutcome::ResourceCommitted { resource_id, .. }
            | MutationOutcome::AttemptSaved { resource_id, .. } => resource_id,
            // A command turns one Resource off or on.
            MutationOutcome::TurnedOff { turned_off, .. } => match turned_off.as_slice() {
                [one] => &one.resource_id,
                _ => return Ok(None),
            },
            MutationOutcome::TurnedOn { turned_on, .. } => match turned_on.as_slice() {
                [one] => one,
                _ => return Ok(None),
            },
            _ => return Ok(None),
        };
        self.read_resource(resource_id, actor).map(Some)
    }

    /// Fills each listed Resource's `slug`, which the page does not carry, so a caller can
    /// address the entry the way every other request does.
    fn fill_list_slugs(&self, entries: &mut [ResourceSummaryDto], actor: &Actor) -> Handled<()> {
        for entry in entries {
            let resolution = self.command(
                LibraryCommand::ResolveResource {
                    generation: self.generation()?,
                    selector: ResourceSelector {
                        kind: entry.kind,
                        value: entry.id.clone(),
                    },
                },
                actor,
            )?;
            if let CommandResult::ResourceResolution {
                resolution: engine::read_models::ResourceResolution::Resolved(resolved),
                ..
            } = resolution
            {
                entry.slug = resolved.slug;
            }
        }
        Ok(())
    }

    /// When `result` is an agent's committed change to a Resource, tells the agent change
    /// observer and returns the permissions still waiting on the Resource (the request id and
    /// what it adds), so the agent can say the user has to allow them in Kitling.
    fn report_agent_change(
        &self,
        actor: &Actor,
        result: &CommandResult,
    ) -> Handled<Option<WaitingDto>> {
        let Some(agent) = actor.as_str().strip_prefix("agent:") else {
            return Ok(None);
        };
        let CommandResult::Mutation {
            outcome:
                engine::mutations::MutationOutcome::Resource { resource_id }
                | engine::mutations::MutationOutcome::ResourceCommitted { resource_id, .. },
            ..
        } = result
        else {
            return Ok(None);
        };
        let revisions = self.command(
            LibraryCommand::ReadResourceRevisions {
                generation: self.generation()?,
                resource_id: resource_id.clone(),
                limit: 1,
                include_unpublished: false,
            },
            actor,
        )?;
        let CommandResult::Revisions { revisions, .. } = revisions else {
            return Err(HostError::internal(
                "the engine answered a revision read with another result",
            ));
        };
        let Some(head) = revisions.first() else {
            return Ok(None);
        };
        // The versions come from the agent's own commit: the head read above may already be
        // a later change, and Undo must never target that.
        let (previous_revision_id, revision_id) = match result {
            CommandResult::Mutation {
                outcome:
                    engine::mutations::MutationOutcome::ResourceCommitted {
                        head_revision_id,
                        previous_revision_id,
                        ..
                    },
                ..
            } => (
                previous_revision_id.as_deref().cloned(),
                (**head_revision_id).clone(),
            ),
            _ => (None, head.revision_id().clone()),
        };
        let ContextCommandResult::Proposals(requests) =
            self.runtime.read_contexts(ContextCommand::ReadProposals {
                limit: engine::queries::MAX_RESOURCE_DRAFT_PAGE_SIZE,
            })?
        else {
            return Err(HostError::internal(
                "the engine answered a proposal read with another result",
            ));
        };
        let waiting = requests.into_iter().find(|request| {
            request.target_id.as_deref() == Some(resource_id.as_str())
                && matches!(
                    request.change,
                    domain::content_proposal::ProposedChange::Permissions(_)
                )
        });
        let entry = waiting.as_ref().and_then(|request| match &request.change {
            domain::content_proposal::ProposedChange::Permissions(permissions) => {
                Some(WaitingDto::Permissions {
                    request_id: request.id.clone(),
                    adds: permissions.added.clone(),
                    message: "these permissions wait for the user to allow them in Kitling; \
                              the rest of the change applied"
                        .to_owned(),
                    url: ApprovalLink::Permissions(request.id.clone()).url(),
                })
            }
            _ => None,
        });
        if let Some(observer) = &self.agent_change_observer {
            observer(&AgentChange {
                resource_id: resource_id.clone(),
                name: head.name.clone(),
                agent: agent.to_owned(),
                previous_revision_id,
                revision_id,
                waiting_request_id: waiting.map(|request| request.id),
            });
        }
        Ok(entry)
    }

    /// Resolves an install's target query against the Resource's targets (the ones the app
    /// shows); a reviewed target id and root pass through untouched.
    fn discover_install_target(
        &self,
        action: ResolvedAction,
        resolved: &ResolvedResource,
        actor: &Actor,
    ) -> Handled<ResolvedAction> {
        let ResolvedAction::PlanInstall {
            mut target,
            precondition,
            then,
        } = action
        else {
            return Ok(action);
        };
        if target.reviewed().is_none() {
            let detail = self.read_resource(&resolved.resource_id, actor)?;
            let (target_id, target_root) =
                target.select(resolved.kind, &detail.targets, &detail.projects)?;
            target.target_id = Some(target_id);
            target.target_root = Some(target_root);
        }
        Ok(ResolvedAction::PlanInstall {
            target,
            precondition,
            then,
        })
    }

    /// Reads one Resource as stored.
    fn read_resource(
        &self,
        resource_id: &domain::identifiers::ResourceId,
        actor: &Actor,
    ) -> Handled<Box<ResourceDetail>> {
        let read = self.command(
            LibraryCommand::ReadResource {
                generation: self.generation()?,
                resource_id: resource_id.clone(),
            },
            actor,
        )?;
        let CommandResult::Resource { detail, .. } = read else {
            return Err(HostError::internal(
                "the engine answered a Resource read with another result",
            ));
        };
        Ok(detail)
    }

    /// Runs one Library command as `actor`: mutations through the write FIFO, everything else
    /// directly (see [`LibraryRuntime::execute_direct`]).
    fn command(&self, command: LibraryCommand, actor: &Actor) -> Handled<CommandResult> {
        self.answer(command, actor).map(|answer| answer.result)
    }

    /// [`Self::command`] with the create-time delivery a committed create ran.
    fn answer(&self, command: LibraryCommand, actor: &Actor) -> Handled<MutationAnswer> {
        let answer = match command {
            LibraryCommand::Mutate { mutation, .. } => self
                .runtime
                .submit_mutation(mutation, actor.clone())
                .and_then(|response| self.wait(response)),
            command => {
                let result = self.runtime.execute_direct(command, actor.clone());
                if self.driver == LaneDriver::Inline {
                    self.runtime.run_until_idle();
                }
                if let (
                    Ok(
                        CommandResult::ResourceDraftPersisted { .. }
                        | CommandResult::ResourceDraftCleared { .. },
                    ),
                    Some(observer),
                ) = (&result, &self.draft_observer)
                {
                    observer();
                }
                result.map(|result| MutationAnswer {
                    result,
                    delivery: None,
                })
            }
        }?;
        Ok(MutationAnswer {
            result: settled(answer.result)?,
            delivery: answer.delivery,
        })
    }

    /// Waits for a FIFO answer according to who drives the lanes.
    fn wait<T, E: From<RequestError>>(&self, response: responder::Response<T, E>) -> Result<T, E> {
        match self.driver {
            LaneDriver::Inline => {
                self.runtime.run_until_idle();
                response
                    .try_recv()
                    .unwrap_or_else(|| Err(RequestError::Cancelled.into()))
            }
            LaneDriver::External => response.recv_blocking(),
        }
    }
}

/// One Library a [`HostDirectory`] serves.
struct Served {
    library: LibraryId,
    /// Canonical root, which sessions name the Library by.
    root: PathBuf,
    host: Arc<Host>,
}

/// The hosts a process serves, one per Library identity.
///
/// Sessions name a Library by root, which is matched against each served Library's canonical
/// root and never resolved: resolving a client-chosen path could create a Library there. A
/// session that names no Library is routed to the most recently registered one.
#[derive(Default)]
pub struct HostDirectory {
    hosts: Mutex<Vec<Served>>,
}

fn canonical(root: &Path) -> PathBuf {
    std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf())
}

impl HostDirectory {
    /// Serves `host` for its runtime's Library, replacing an earlier host for that Library even
    /// when it was registered at another root.
    pub fn insert(&self, host: Arc<Host>) {
        let location = host.runtime.location();
        let served = Served {
            library: location.id.clone(),
            root: canonical(&location.root),
            host,
        };
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        hosts.retain(|existing| existing.library != served.library);
        hosts.push(served);
    }

    /// Stops serving `library` and closes its host ([`Host::close`]), so a fetch or command in
    /// flight stops now rather than outliving the Library (a session still holding the host keeps
    /// it alive, so dropping it alone would stop nothing).
    pub fn remove(&self, library: &LibraryId) {
        let mut removed = Vec::new();
        self.hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|existing| {
                let kept = existing.library != *library;
                if !kept {
                    removed.push(Arc::clone(&existing.host));
                }
                kept
            });
        for host in removed {
            host.close();
        }
    }

    /// The host for the Library at `library`, or the most recent one when `library` is `None`.
    ///
    /// # Errors
    ///
    /// Returns `app_unavailable` when no host serves that Library.
    pub fn find(&self, library: Option<&Path>) -> Result<Arc<Host>, ErrorBody> {
        // Resolved before the lock: it is a filesystem call.
        let resolved = library.map(canonical);
        self.find_resolved(library, resolved.as_deref())
    }

    /// [`Self::find`] for a `library` already resolved to `resolved` (canonical).
    fn find_resolved(
        &self,
        library: Option<&Path>,
        resolved: Option<&Path>,
    ) -> Result<Arc<Host>, ErrorBody> {
        let hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let found = resolved.map_or_else(
            || hosts.last(),
            |resolved| hosts.iter().rev().find(|served| served.root == resolved),
        );
        let found = found.map(|served| Arc::clone(&served.host));
        drop(hosts);
        found.ok_or_else(|| {
            ErrorBody::new(
                ErrorCode::AppUnavailable,
                library.map_or_else(
                    || "the Kitling app has no Library open".to_owned(),
                    |library| format!("the Kitling app does not have {} open", library.display()),
                ),
            )
        })
    }
}

impl crate::ipc::Handler for HostDirectory {
    fn accept(&self, library: Option<&Path>) -> Result<(), ErrorBody> {
        self.find(library).map(|_| ())
    }

    /// `library` is the session's, which [`crate::ipc`] resolved once when it opened.
    fn handle(
        &self,
        library: Option<&Path>,
        envelope: RequestEnvelope,
        session: &Actor,
    ) -> Response {
        match self.find_resolved(library, library) {
            Ok(host) => host.handle_as(envelope, session),
            Err(error) => Response::failure(error, None),
        }
    }

    /// Cancels the served Libraries' active operations and closes their schedulers, which
    /// answers every waiting request with a cancellation. Only for process shutdown.
    fn interrupt(&self) {
        for served in self
            .hosts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
        {
            served.host.close();
        }
    }
}

mod evals;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod eval_tests;
