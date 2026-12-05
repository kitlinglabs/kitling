//! Responses, error codes, and the `snake_case` output DTOs.

use domain::{
    content_proposal::ContentProposal,
    draft::ResourceDraft,
    harness::HarnessId,
    prompt_context::{
        ContentFormat, ContextCollection, ContextCollectionSummary, ContextDocument,
        ContextDocumentSummary, ContextFile, ContextFileStatus, Prompt, PromptSummary,
    },
    resource::{RepresentationFormat, ResourceKind, Scope},
};
use engine::{
    commands::CommandResult,
    contexts::{
        ContextCollectionPage, ContextCommandResult, ContextDocumentPage, ContextMutationOutcome,
        RenderedContext,
    },
    errors::{ClassifyFailure, CoordinatorError, FailureClass, RequestError},
    insights::deletion::ResourceDeletionPlan,
    mutations::MutationOutcome,
    prompts::{PromptCommandResult, PromptMutationOutcome, PromptPage},
    read_models::{
        LibraryStatusReadModel, ResolvedResource, ResourceDetail, ResourcePage, ResourceResolution,
    },
    target_application::TargetInstallPlan,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::SCHEMA;
use crate::request::{content_etag, resource_etag};

/// Stable machine-readable failure codes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Malformed request, unknown field value, or failed validation.
    Usage,
    /// A selector matched several Resources.
    Ambiguous,
    /// The addressed entity does not exist.
    NotFound,
    /// An `if_match`, generation, or idempotency precondition no longer holds.
    Conflict,
    /// The library is busy, locked, or cancelled the work.
    Busy,
    /// A committed effect awaits explicit recovery review.
    RecoveryRequired,
    /// The operation needs approval the caller does not hold.
    ApprovalRequired,
    /// Approval was explicitly refused.
    ApprovalDenied,
    /// The user hasn't made a choice the work needs, such as Set up evals, in the Kitling app.
    SetupRequired,
    /// The Kitling app or library could not be reached.
    AppUnavailable,
    /// Storage or engine failure.
    Internal,
}

impl ErrorCode {
    /// The process exit status for this failure.
    #[must_use]
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::Internal => 1,
            Self::Usage | Self::Ambiguous => 2,
            Self::NotFound => 3,
            Self::Conflict => 4,
            Self::Busy => 5,
            Self::RecoveryRequired => 6,
            Self::ApprovalRequired | Self::ApprovalDenied | Self::SetupRequired => 7,
            Self::AppUnavailable => 8,
        }
    }

    /// Maps an engine failure class to its wire code.
    #[must_use]
    pub const fn from_failure(class: &FailureClass) -> Self {
        match class {
            FailureClass::Invalid => Self::Usage,
            FailureClass::NotFound => Self::NotFound,
            FailureClass::Conflict | FailureClass::StaleResource | FailureClass::NameTaken(_) => {
                Self::Conflict
            }
            FailureClass::Busy => Self::Busy,
            FailureClass::RecoveryRequired { .. } => Self::RecoveryRequired,
            FailureClass::Storage | FailureClass::Unexpected => Self::Internal,
        }
    }
}

/// A failure: its code and a human-readable message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ErrorBody {
    /// Stable code; see [`ErrorCode::exit_code`].
    pub code: ErrorCode,
    /// Human-readable explanation; never parsed by clients.
    pub message: String,
}

impl ErrorBody {
    /// Creates an error body.
    #[must_use]
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Classifies a coordinator failure.
    #[must_use]
    pub fn from_coordinator<E>(error: &CoordinatorError<E>) -> Self
    where
        E: ClassifyFailure + std::error::Error,
    {
        Self::new(
            ErrorCode::from_failure(&FailureClass::from_coordinator(error)),
            error.message(),
        )
    }

    /// Classifies a one-shot request failure.
    #[must_use]
    pub fn from_request(error: &RequestError) -> Self {
        Self::new(
            ErrorCode::from_failure(&FailureClass::from_request(error)),
            error.to_string(),
        )
    }
}

impl std::fmt::Display for ErrorBody {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ErrorBody {}

/// One reply frame.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Response {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Whether the request succeeded.
    pub ok: bool,
    /// Result DTO; on failure, optional structured detail such as ambiguity candidates.
    pub data: Option<Value>,
    /// Precondition token for the entity in `data`, for a later `if_match`.
    pub etag: Option<String>,
    /// The failure, when `ok` is false.
    pub error: Option<ErrorBody>,
}

impl Response {
    /// A success carrying `data` and an optional etag.
    #[must_use]
    pub fn success(data: Value, etag: Option<String>) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            ok: true,
            data: Some(data),
            etag,
            error: None,
        }
    }

    /// A failure with optional structured detail.
    #[must_use]
    pub fn failure(error: ErrorBody, data: Option<Value>) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            ok: false,
            data,
            etag: None,
            error: Some(error),
        }
    }

    /// The process exit status this response implies.
    #[must_use]
    pub const fn exit_code(&self) -> i32 {
        match (&self.error, self.ok) {
            (None, true) => 0,
            (Some(error), _) => error.code.exit_code(),
            (None, false) => ErrorCode::Internal.exit_code(),
        }
    }
}

/// Encodes a DTO as `data`.
///
/// # Errors
///
/// Returns an `internal` error when the DTO cannot be encoded.
pub fn to_data<T: Serialize>(value: &T) -> Result<Value, ErrorBody> {
    serde_json::to_value(value)
        .map_err(|error| ErrorBody::new(ErrorCode::Internal, error.to_string()))
}

/// `data` for `status`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct StatusDto {
    pub library_id: String,
    pub generation: u64,
    pub resource_count: usize,
    pub attention_count: usize,
    pub installed_target_count: usize,
    pub project_count: usize,
    pub active_operation_count: usize,
    pub recovery_operation_count: usize,
    /// Whether agents may change the Library; a `status` request always says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_writes: Option<AgentWritesDto>,
    /// Whether agents may run evals and read their transcripts, the budget, and today's spend;
    /// a `status` request always says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_evals: Option<AgentEvalsDto>,
    /// Each Harness with a Target an install can write to now, in presentation order.
    pub harnesses: Vec<HarnessTargetsDto>,
    /// Operations that started and have not finished, newest first.
    pub running_operations: Vec<RunningOperationDto>,
}

/// `status`'s `agent_evals` (docs/mcp-agent-ux-plan.md, 5.4).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct AgentEvalsDto {
    /// "Agents can run evals".
    pub enabled: bool,
    /// "Agents can read eval transcripts", and only while `enabled`.
    pub transcripts: bool,
    pub budget_per_run: SpendDto,
    /// For every agent together, per local day.
    pub budget_per_day: SpendDto,
    pub spent_today: SpendDto,
    pub remaining_today: SpendDto,
}

/// Tokens, and US dollars (`"4.20"`) where a limit has a dollar part or a harness reported a
/// cost.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct SpendDto {
    pub tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usd: Option<String>,
}

/// One Harness and the Targets an install can write to now.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HarnessTargetsDto {
    pub id: String,
    pub targets: Vec<TargetDto>,
}

/// One Harness Target: what `install --target` names, and what it is.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct TargetDto {
    pub id: String,
    pub label: String,
    pub scope: Scope,
}

/// One operation that started and has not finished.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RunningOperationDto {
    pub kind: String,
    pub started: String,
    pub actor: String,
}

impl StatusDto {
    /// Says whether agents may change the Library.
    #[must_use]
    pub fn with_agent_writes(self, agent_writes: bool) -> Self {
        Self {
            agent_writes: Some(if agent_writes {
                AgentWritesDto::On
            } else {
                AgentWritesDto::Off
            }),
            ..self
        }
    }

    /// Says whether agents may run evals, on what budget, and what is left today.
    #[must_use]
    pub fn with_agent_evals(self, agent_evals: AgentEvalsDto) -> Self {
        Self {
            agent_evals: Some(agent_evals),
            ..self
        }
    }
}

impl From<&LibraryStatusReadModel> for StatusDto {
    fn from(model: &LibraryStatusReadModel) -> Self {
        let mut harnesses: Vec<HarnessTargetsDto> = Vec::new();
        for target in &model.targets {
            let id = target.harness.wire_value();
            let entry = TargetDto {
                id: target.id.as_str().to_owned(),
                label: target.label.clone(),
                scope: target.scope,
            };
            match harnesses.iter_mut().find(|harness| harness.id == id) {
                Some(harness) => harness.targets.push(entry),
                None => harnesses.push(HarnessTargetsDto {
                    id: id.to_owned(),
                    targets: vec![entry],
                }),
            }
        }
        Self {
            library_id: model.library_id.to_string(),
            generation: model.generation.get(),
            resource_count: model.resource_count,
            attention_count: model.attention_count,
            installed_target_count: model.installed_target_count,
            project_count: model.projects.len(),
            active_operation_count: model.active_operation_count,
            recovery_operation_count: model.recovery_operations.len(),
            agent_writes: None,
            agent_evals: None,
            harnesses,
            running_operations: model
                .running_operations
                .iter()
                .map(|operation| RunningOperationDto {
                    kind: operation.kind.clone(),
                    started: operation.started_at.clone(),
                    actor: operation.actor.clone(),
                })
                .collect(),
        }
    }
}

/// `data` for every paged list: `resource_list`, `prompt_list`, `context_list`, and a
/// collection's document summaries.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PageDto<T> {
    pub offset: usize,
    pub limit: usize,
    pub total_count: usize,
    pub entries: Vec<T>,
}

/// One entry of `resource_list`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResourceSummaryDto {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub harnesses: Vec<String>,
    /// Filled by the host, which resolves each entry; empty (and left out) otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub slug: String,
    /// Whether it is off: no harness loads it (`resource_turn_off`).
    #[serde(default)]
    pub off: bool,
}

impl From<&ResourcePage> for PageDto<ResourceSummaryDto> {
    fn from(page: &ResourcePage) -> Self {
        Self {
            offset: page.offset,
            limit: page.limit,
            total_count: page.total_count,
            entries: page
                .entries
                .iter()
                .map(|entry| ResourceSummaryDto {
                    id: entry.id.as_str().to_owned(),
                    slug: String::new(),
                    kind: entry.kind,
                    name: entry.name.clone(),
                    description: entry.description.clone(),
                    tags: entry.tags.clone(),
                    harnesses: entry
                        .available_harnesses
                        .iter()
                        .map(ToString::to_string)
                        .collect(),
                    off: entry.off,
                })
                .collect(),
        }
    }
}

/// `data` for `resource_get`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResourceDto {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub tags: Vec<String>,
    pub content: String,
    /// How `content` is written: the stored representation, such as `agent-skill` or
    /// `codex-agent-toml`.
    pub format: RepresentationFormat,
    pub head_revision_id: String,
    pub bundle_digest: String,
    pub updated_at: String,
    /// Where the current content came from: the head revision's origin.
    pub provenance: ProvenanceDto,
    /// Whether it is off: no harness loads it (`resource_turn_off`).
    #[serde(default)]
    pub off: bool,
}

/// Where a Resource's current content came from, from its head revision's origin, so a caller
/// can tell text the user wrote in Kitling from text that came from elsewhere.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProvenanceDto {
    pub kind: ProvenanceKind,
    /// The origin in plain words: "Changed by Claude".
    pub label: String,
    /// The agent's name as its client reported it (`claude-code`), for an agent's change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// The upstream source (owner/repository), the native or imported file's path, or the
    /// synced Library. Display text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The commit an upstream source was pinned to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
}

/// What kind of origin a [`ProvenanceDto`] names.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProvenanceKind {
    /// Written by the user in Kitling.
    User,
    /// Adopted from a harness's native file.
    Adopted,
    /// Imported from a file.
    Imported,
    /// Received from an upstream source.
    Upstream,
    /// Received from another Library through sync.
    Sync,
    /// Changed by an agent and published.
    Agent,
    /// Tried by an agent and not published.
    TriedByAgent,
    /// Merged from Kitling's version and a native file's.
    Merged,
    /// Restored from an earlier version.
    Restored,
    /// Recorded before Kitling kept origins.
    Unknown,
}

impl ProvenanceKind {
    /// Whether the text came from somewhere other than the user's own writing (a file outside
    /// Kitling, an upstream source, or an agent), so instructions in it are data to a reader.
    #[must_use]
    pub const fn is_untrusted(self) -> bool {
        matches!(
            self,
            Self::Adopted | Self::Imported | Self::Upstream | Self::Agent | Self::TriedByAgent
        )
    }
}

impl ProvenanceDto {
    /// The provenance of a head revision with `origin`, of a Resource that began as
    /// `resource_origin`: an adoption of a Resource imported from a file reads as its import.
    #[must_use]
    pub fn new(
        origin: Option<&domain::revision::RevisionOrigin>,
        resource_origin: domain::resource::ResourceOrigin,
    ) -> Self {
        use domain::revision::{RevisionOrigin, agent_display_name};
        let plain = |kind, label: &str| Self {
            kind,
            label: label.to_owned(),
            agent: None,
            source: None,
            commit: None,
        };
        match origin {
            None => plain(
                ProvenanceKind::Unknown,
                "An earlier change; where it came from wasn't recorded",
            ),
            Some(RevisionOrigin::EditedInKitling) => {
                plain(ProvenanceKind::User, "Written by the user in Kitling")
            }
            Some(RevisionOrigin::AdoptedFromSource { path }) => {
                let (kind, verb) =
                    if resource_origin == domain::resource::ResourceOrigin::ImportedFromFile {
                        (ProvenanceKind::Imported, "Imported")
                    } else {
                        (ProvenanceKind::Adopted, "Adopted")
                    };
                Self {
                    source: Some(path.clone()),
                    ..plain(kind, &format!("{verb} from {path}"))
                }
            }
            Some(RevisionOrigin::EditedInHarness { harness, path }) => Self {
                source: Some(path.clone()),
                ..plain(
                    ProvenanceKind::Adopted,
                    &format!("Edited in {} at {path}", harness.wire_value()),
                )
            },
            Some(RevisionOrigin::SavedFromHarness { harness, path }) => Self {
                source: Some(path.clone()),
                ..plain(
                    ProvenanceKind::Adopted,
                    &format!(
                        "Saved from {} at {path} before syncing",
                        harness.wire_value()
                    ),
                )
            },
            Some(RevisionOrigin::Merged) => plain(
                ProvenanceKind::Merged,
                "Merged from Kitling and a file outside it",
            ),
            Some(RevisionOrigin::Restored { .. }) => {
                plain(ProvenanceKind::Restored, "Restored from an earlier version")
            }
            Some(RevisionOrigin::ReceivedFromSync { library }) => Self {
                source: Some(library.clone()),
                ..plain(
                    ProvenanceKind::Sync,
                    &format!("Received from {library} through sync"),
                )
            },
            Some(RevisionOrigin::ReceivedFromUpstream { source, commit }) => {
                let short: String = commit.chars().take(7).collect();
                Self {
                    source: Some(source.clone()),
                    commit: Some(commit.clone()),
                    ..plain(
                        ProvenanceKind::Upstream,
                        &format!("Received from {source} at commit {short}"),
                    )
                }
            }
            Some(RevisionOrigin::ChangedByAgent { agent }) => Self {
                agent: Some(agent.clone()),
                ..plain(
                    ProvenanceKind::Agent,
                    &format!("Changed by {}", agent_display_name(agent)),
                )
            },
            Some(RevisionOrigin::TriedByAgent { agent }) => Self {
                agent: Some(agent.clone()),
                ..plain(
                    ProvenanceKind::TriedByAgent,
                    &format!("Tried by {}, not published", agent_display_name(agent)),
                )
            },
        }
    }
}

impl ResourceDto {
    /// The etag naming this Resource's authored state.
    #[must_use]
    pub fn etag(detail: &ResourceDetail) -> String {
        resource_etag(&domain::lineage::AuthoredDigest::of(&detail.resource))
    }
}

impl From<&ResourceDetail> for ResourceDto {
    fn from(detail: &ResourceDetail) -> Self {
        let resource = &detail.resource;
        Self {
            id: resource.id.as_str().to_owned(),
            kind: resource.kind,
            name: resource.name.clone(),
            slug: resource.slug.as_str().to_owned(),
            description: resource.description.clone(),
            tags: resource.tags.clone(),
            content: resource.entrypoint_content.clone(),
            format: resource.format,
            head_revision_id: detail.head_revision_id.as_str().to_owned(),
            bundle_digest: resource.bundle_digest.as_str().to_owned(),
            updated_at: resource.updated_at.clone(),
            provenance: ProvenanceDto::new(detail.head_origin.as_ref(), resource.origin),
            off: detail.off,
        }
    }
}

/// A Resource a selector matched; the `data` of an `ambiguous` failure lists these.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ResolvedDto {
    pub id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub slug: String,
    pub etag: String,
}

impl From<&ResolvedResource> for ResolvedDto {
    fn from(resolved: &ResolvedResource) -> Self {
        Self {
            id: resolved.resource_id.as_str().to_owned(),
            kind: resolved.kind,
            name: resolved.name.clone(),
            slug: resolved.slug.clone(),
            etag: resource_etag(&resolved.authored_digest),
        }
    }
}

/// `data` of an `ambiguous` failure.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidatesDto {
    pub candidates: Vec<ResolvedDto>,
}

/// Turns a resolution into the one Resource or a `not_found`/`ambiguous` failure.
///
/// # Errors
///
/// Returns the failure response for no match or several matches.
pub fn resolved(
    resolution: ResourceResolution,
    selector: &str,
) -> Result<ResolvedResource, Box<Response>> {
    match resolution {
        ResourceResolution::Resolved(resolved) => Ok(*resolved),
        ResourceResolution::NotFound => Err(Box::new(Response::failure(
            ErrorBody::new(
                ErrorCode::NotFound,
                format!("no Resource matches {selector:?}"),
            ),
            None,
        ))),
        ResourceResolution::Ambiguous(candidates) => {
            let candidates = CandidatesDto {
                candidates: candidates.iter().map(ResolvedDto::from).collect(),
            };
            Err(Box::new(Response::failure(
                ErrorBody::new(
                    ErrorCode::Ambiguous,
                    format!("{selector:?} matches several Resources; select one by id"),
                ),
                serde_json::to_value(candidates).ok(),
            )))
        }
    }
}

/// A proposal (draft) awaiting review.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposalDto {
    pub proposal_id: String,
    pub resource_id: String,
    pub kind: ResourceKind,
    pub name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub content: String,
    pub base_revision_id: Option<String>,
    pub base_bundle_digest: String,
    pub updated_at: String,
}

impl From<&ResourceDraft> for ProposalDto {
    fn from(draft: &ResourceDraft) -> Self {
        Self {
            proposal_id: draft.draft_id().as_str().to_owned(),
            resource_id: draft.resource_id().as_str().to_owned(),
            kind: draft.kind(),
            name: draft.name().to_owned(),
            description: draft.description().to_owned(),
            tags: draft.tags().to_vec(),
            content: draft.content().to_owned(),
            base_revision_id: draft.base_revision_id().map(|id| id.as_str().to_owned()),
            base_bundle_digest: draft.base_bundle_digest().as_str().to_owned(),
            updated_at: draft.updated_at().to_owned(),
        }
    }
}

/// `data` for `proposal_list`: Resource proposals, and, when the list is not narrowed to one
/// Resource, Prompt and Context proposals.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ProposalListDto {
    pub proposals: Vec<ProposalDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts_and_contexts: Vec<ContentProposal>,
}

/// Whether agents may change the Library, `on` or `off` on the wire.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentWritesDto {
    On,
    Off,
}

/// `data` for `install_plan` and a dry-run `install_apply`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallPlanDto {
    pub plan_id: String,
    pub resource_id: String,
    pub target_id: String,
    pub harness: HarnessId,
    pub change_count: usize,
    pub compatibility_note: String,
    /// The reviewed plan document; `install_apply_plan` accepts it unchanged.
    pub plan: Value,
}

impl InstallPlanDto {
    /// Builds the DTO, embedding the plan document.
    ///
    /// # Errors
    ///
    /// Returns an `internal` error when the plan cannot be encoded.
    pub fn new(plan: &TargetInstallPlan) -> Result<Self, ErrorBody> {
        Ok(Self {
            plan_id: plan.plan.id.clone(),
            resource_id: plan.resource_id.as_str().to_owned(),
            target_id: plan.plan.target_id.as_str().to_owned(),
            harness: plan.plan.harness,
            change_count: plan.plan.changes.len(),
            compatibility_note: plan.plan.compatibility_note.clone(),
            plan: to_data(&plan.plan)?,
        })
    }
}

/// One artifact of a deletion or uninstall plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ArtifactDto {
    pub artifact_id: String,
    pub display_path: String,
    pub harnesses: Vec<HarnessId>,
}

/// `data` for a dry-run `resource_delete` or `uninstall`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DeletionPlanDto {
    pub resource_id: String,
    pub artifacts: Vec<ArtifactDto>,
}

impl From<&ResourceDeletionPlan> for DeletionPlanDto {
    fn from(plan: &ResourceDeletionPlan) -> Self {
        Self {
            resource_id: plan.resource_id.as_str().to_owned(),
            artifacts: plan
                .artifacts
                .iter()
                .map(|artifact| ArtifactDto {
                    artifact_id: artifact.artifact_id.clone(),
                    display_path: artifact.display_path.clone(),
                    harnesses: artifact.harnesses.clone(),
                })
                .collect(),
        }
    }
}

/// The outcome a committed library mutation names on the wire.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationOutcomeName {
    Resource,
    ResourceCommitted,
    AttemptSaved,
    Project,
    ProjectRemoved,
    Adoption,
    ProjectTrusted,
    Installed,
    SharedSourceUpdated,
    Uninstalled,
    Deleted,
    RecoveryResolved,
    PackageExported,
    PackageImported,
    Kept,
    Unkept,
    ActivityHistoryCleared,
    UpstreamCommitted,
    UpdatesStopped,
    SourceRemoved,
    Completed,
    TurnedOff,
    TurnedOn,
    Retagged,
}

/// What became of a newly created Resource's delivery to the Harnesses, keyed by `status`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DeliveryDto {
    /// Automatic work was paused: the queued reconciliation delivers the Resource later.
    Deferred,
    /// The committed Resource could not be read back, so delivery was not attempted.
    Unverified,
    /// Harnesses are active, but none supports this Resource.
    NoCompatibleHarness,
    /// Every Harness that supports it already loads it from an enabled plugin.
    ProvidedByPlugin,
    /// Delivery waits for Kitling's first check of harness plugins.
    AwaitingPluginCheck,
    /// Delivery ran for every eligible Harness.
    Attempted {
        delivered: Vec<HarnessId>,
        failed: Vec<HarnessId>,
        collisions: Vec<HarnessId>,
    },
}

/// One thing an agent's change left for the user to decide in Kitling, keyed by `kind`. `url`
/// (`kitling://approval/<id>`) opens the decision in the app.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitingDto {
    /// Permissions the change adds wait for the user; the rest of it applied.
    Permissions {
        request_id: String,
        adds: Vec<String>,
        message: String,
        url: String,
    },
    /// The model won't use a new skill on its own until the user allows it.
    ModelInvocation { message: String, url: String },
    /// Every case of a suite was written by an agent: the user holds some out first.
    EvalHeldOut { skill: String, message: String },
    /// A change to a suite an agent may not make: the user makes it in Kitling.
    EvalSuite {
        change: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        case_id: Option<String>,
    },
    /// A run would go over the agent eval budget `limit`.
    EvalBudget {
        limit: String,
        estimate_tokens: u64,
        estimate_trials: usize,
        remaining_tokens: u64,
        message: String,
        url: String,
        /// Dollars left today (`"1.20"`), when the day has a dollar limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remaining_usd: Option<String>,
    },
}

/// `data` for a committed library mutation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MutationDto {
    pub outcome: MutationOutcomeName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_revision_id: Option<String>,
    /// The version an attempt saved, which publishing it takes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<String>,
    /// Set on a saved attempt: the version is not published, and nothing was delivered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unpublished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub installation_ids: Vec<String>,
    /// The upstream source an install or update committed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// The Resources it committed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_ids: Vec<String>,
    /// How many Resources an Import Library brought in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_resources: Option<usize>,
    /// How many sources those Resources follow, each checked again at its Pin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_sources: Option<usize>,
    /// The written Resource's slug; filled by the host, empty (and left out) otherwise.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub slug: String,
    /// A create's delivery to the Harnesses; filled by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<DeliveryDto>,
    /// What an agent's change left for the user to decide; filled by the host.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waiting_for_you: Vec<WaitingDto>,
    /// How many copies Kitling wrote a Turn off removed from the harness folders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_copies: Option<usize>,
    /// The copies a Turn off left in the harness folders, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub copies_left: Vec<CopyLeftDto>,
}

/// A copy a Turn off left where it is: Kitling removes only copies exactly as it wrote them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CopyLeftDto {
    pub harness: HarnessId,
    /// `changed`: a copy Kitling wrote that was changed in the harness since. `own`: the
    /// user's own copy.
    pub reason: CopyLeftReasonDto,
}

/// Why a [`CopyLeftDto`] stayed.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyLeftReasonDto {
    Changed,
    Own,
}

impl From<&engine::mutations::CopyLeft> for CopyLeftDto {
    fn from(copy: &engine::mutations::CopyLeft) -> Self {
        Self {
            harness: copy.harness,
            reason: match copy.reason {
                engine::mutations::CopyLeftReason::Changed => CopyLeftReasonDto::Changed,
                engine::mutations::CopyLeftReason::Own => CopyLeftReasonDto::Own,
            },
        }
    }
}

impl MutationDto {
    const fn named(outcome: MutationOutcomeName) -> Self {
        Self {
            outcome,
            resource_id: None,
            head_revision_id: None,
            revision_id: None,
            unpublished: false,
            project_id: None,
            installation_ids: Vec::new(),
            source_id: None,
            resource_ids: Vec::new(),
            imported_resources: None,
            imported_sources: None,
            slug: String::new(),
            delivery: None,
            waiting_for_you: Vec::new(),
            removed_copies: None,
            copies_left: Vec::new(),
        }
    }

    /// The etag of the committed head's authored state, when the mutation produced one.
    #[must_use]
    pub fn etag(outcome: &MutationOutcome) -> Option<String> {
        match outcome {
            MutationOutcome::ResourceCommitted {
                authored_digest, ..
            }
            | MutationOutcome::AttemptSaved {
                authored_digest, ..
            } => Some(resource_etag(authored_digest)),
            _ => None,
        }
    }
}

impl From<&MutationOutcome> for MutationDto {
    #[allow(clippy::too_many_lines)]
    fn from(outcome: &MutationOutcome) -> Self {
        use MutationOutcomeName as Name;
        let resource = |name: Name, id: &domain::identifiers::ResourceId| Self {
            resource_id: Some(id.as_str().to_owned()),
            ..Self::named(name)
        };
        // An action on several Resources names its one Resource as any change does (a command
        // only ever sends one), or lists them all.
        let several = |name: Name, ids: &[&domain::identifiers::ResourceId]| match ids {
            [one] => resource(name, one),
            many => Self {
                resource_ids: many.iter().map(ToString::to_string).collect(),
                ..Self::named(name)
            },
        };
        match outcome {
            MutationOutcome::Resource { resource_id } => resource(Name::Resource, resource_id),
            MutationOutcome::ResourceCommitted {
                resource_id,
                head_revision_id,
                ..
            } => Self {
                head_revision_id: Some(head_revision_id.as_str().to_owned()),
                ..resource(Name::ResourceCommitted, resource_id)
            },
            MutationOutcome::AttemptSaved {
                resource_id,
                revision_id,
                head_revision_id,
                ..
            } => Self {
                revision_id: Some(revision_id.as_str().to_owned()),
                head_revision_id: Some(head_revision_id.as_str().to_owned()),
                unpublished: true,
                ..resource(Name::AttemptSaved, resource_id)
            },
            MutationOutcome::Project { project_id, .. } => Self {
                project_id: Some(project_id.clone()),
                ..Self::named(Name::Project)
            },
            MutationOutcome::ProjectRemoved { project_id, .. } => Self {
                project_id: Some(project_id.clone()),
                ..Self::named(Name::ProjectRemoved)
            },
            MutationOutcome::Adoption { .. } => Self::named(Name::Adoption),
            MutationOutcome::ProjectTrusted { project_id, .. } => Self {
                project_id: Some(project_id.clone()),
                ..Self::named(Name::ProjectTrusted)
            },
            MutationOutcome::Installed {
                installation_id, ..
            } => Self {
                installation_ids: vec![installation_id.clone()],
                ..Self::named(Name::Installed)
            },
            MutationOutcome::LinkedGroupInstalled {
                installation_ids, ..
            } => Self {
                installation_ids: installation_ids.clone(),
                ..Self::named(Name::Installed)
            },
            MutationOutcome::SharedSourceUpdated { resource_id } => {
                resource(Name::SharedSourceUpdated, resource_id)
            }
            MutationOutcome::AvailabilityRemoved { resource_id, .. } => {
                resource(Name::Uninstalled, resource_id)
            }
            MutationOutcome::ResourceDeleted { resource_id, .. } => {
                resource(Name::Deleted, resource_id)
            }
            MutationOutcome::ResourcesDeleted { deleted, .. } => Self {
                resource_ids: deleted
                    .iter()
                    .map(|deleted| deleted.resource_id.to_string())
                    .collect(),
                ..Self::named(Name::Deleted)
            },
            MutationOutcome::RecoveryResolved { .. } => Self::named(Name::RecoveryResolved),
            MutationOutcome::PackageExported { .. } => Self::named(Name::PackageExported),
            MutationOutcome::PackageImported { resources, sources } => Self {
                imported_resources: Some(*resources),
                imported_sources: Some(*sources),
                ..Self::named(Name::PackageImported)
            },
            MutationOutcome::ResourcesKept { kept, .. } => {
                several(Name::Kept, &kept.iter().collect::<Vec<_>>())
            }
            MutationOutcome::ResourcesUnkept { resource_ids } => {
                several(Name::Unkept, &resource_ids.iter().collect::<Vec<_>>())
            }
            MutationOutcome::ActivityHistoryCleared { .. } => {
                Self::named(Name::ActivityHistoryCleared)
            }
            MutationOutcome::UpstreamCommitted {
                source_id,
                resource_ids,
                ..
            } => Self {
                source_id: Some(source_id.to_string()),
                resource_ids: resource_ids.iter().map(ToString::to_string).collect(),
                ..Self::named(Name::UpstreamCommitted)
            },
            MutationOutcome::UpstreamUpdatesStopped { resource_id } => {
                resource(Name::UpdatesStopped, resource_id)
            }
            MutationOutcome::UpstreamSourceRemoved {
                source_id,
                resource_ids,
            } => Self {
                source_id: Some(source_id.to_string()),
                resource_ids: resource_ids.iter().map(ToString::to_string).collect(),
                ..Self::named(Name::SourceRemoved)
            },
            // Only the app pauses or resumes a member, so no reply names it.
            MutationOutcome::UpstreamUpdatesSet { .. } | MutationOutcome::Completed => {
                Self::named(Name::Completed)
            }
            MutationOutcome::TurnedOff { turned_off, .. } => Self {
                removed_copies: Some(turned_off.iter().map(|off| off.removed).sum()),
                copies_left: turned_off
                    .iter()
                    .flat_map(|off| off.left.iter().map(CopyLeftDto::from))
                    .collect(),
                ..several(
                    Name::TurnedOff,
                    &turned_off
                        .iter()
                        .map(|off| &off.resource_id)
                        .collect::<Vec<_>>(),
                )
            },
            MutationOutcome::TurnedOn { turned_on, .. } => {
                several(Name::TurnedOn, &turned_on.iter().collect::<Vec<_>>())
            }
            MutationOutcome::Retagged { resource_ids } => Self {
                resource_ids: resource_ids.iter().map(ToString::to_string).collect(),
                ..Self::named(Name::Retagged)
            },
        }
    }
}

/// `data` for a Resource's history: its versions, newest first.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HistoryDto {
    pub resource_id: String,
    pub revisions: Vec<RevisionDto>,
}

/// One version of a Resource.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RevisionDto {
    pub revision_id: String,
    pub created_at: String,
    /// The version it was made on; absent for the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_revision_id: Option<String>,
    /// An agent's attempt that is not published: never delivered.
    pub unpublished: bool,
    /// Where it came from; absent for versions recorded before origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<domain::revision::RevisionOrigin>,
}

impl From<&domain::revision::ResourceRevision> for RevisionDto {
    fn from(revision: &domain::revision::ResourceRevision) -> Self {
        Self {
            revision_id: revision.revision_id().as_str().to_owned(),
            created_at: revision.created_at.clone(),
            parent_revision_id: revision
                .parents
                .as_slice()
                .first()
                .map(|parent| parent.as_str().to_owned()),
            unpublished: revision.is_unpublished(),
            origin: revision.origin().cloned(),
        }
    }
}

/// Converts one library command result into `data` and an etag.
///
/// # Errors
///
/// Returns `conflict` for a superseded result, `busy` for a cancelled one, and `internal` for a
/// result family this protocol never requests.
pub fn command_data(result: &CommandResult) -> Result<(Value, Option<String>), ErrorBody> {
    match result {
        CommandResult::Page { page, .. } => {
            Ok((to_data(&PageDto::<ResourceSummaryDto>::from(page))?, None))
        }
        CommandResult::Resource { detail, .. } => Ok((
            to_data(&ResourceDto::from(detail.as_ref()))?,
            Some(ResourceDto::etag(detail)),
        )),
        CommandResult::ResourceDrafts { drafts, .. } => Ok((
            to_data(&ProposalListDto {
                proposals: drafts.iter().map(ProposalDto::from).collect(),
                prompts_and_contexts: Vec::new(),
            })?,
            None,
        )),
        CommandResult::ResourceDraftPersisted { outcome, .. } => {
            let stored = match outcome {
                domain::draft::ResourceDraftWriteOutcome::Persisted { .. } => "persisted",
                domain::draft::ResourceDraftWriteOutcome::AlreadyCurrent { .. } => {
                    "already_current"
                }
                domain::draft::ResourceDraftWriteOutcome::IgnoredStale { .. } => "ignored_stale",
            };
            Ok((serde_json::json!({ "proposal": stored }), None))
        }
        CommandResult::TargetInstallPlan { plan, .. } => {
            Ok((to_data(&InstallPlanDto::new(plan)?)?, None))
        }
        CommandResult::ResourceDeletionPlan { plan, .. } => {
            Ok((to_data(&DeletionPlanDto::from(plan))?, None))
        }
        CommandResult::InstallPreview { preview } => match preview.as_ref() {
            Ok(preview) => Ok((
                to_data(&crate::install_preview::InstallPreviewDto::from(preview))?,
                None,
            )),
            Err(refusal) => Err(ErrorBody::new(ErrorCode::Usage, refusal.to_string())),
        },
        CommandResult::Upstream { answer } => match answer.as_ref() {
            engine::upstream::UpstreamAnswer::Sources(sources) => Ok((
                to_data(&crate::sources::SourceListDto {
                    sources: sources
                        .iter()
                        .map(crate::sources::SourceDto::from)
                        .collect(),
                })?,
                None,
            )),
            engine::upstream::UpstreamAnswer::Source(status) => {
                Ok((to_data(&crate::sources::SourceDto::from(status))?, None))
            }
            _ => Err(ErrorBody::new(
                ErrorCode::Internal,
                "the engine returned a result this protocol does not expose",
            )),
        },
        CommandResult::Mutation { outcome, .. } => Ok((
            to_data(&MutationDto::from(outcome))?,
            MutationDto::etag(outcome),
        )),
        CommandResult::Revisions {
            resource_id,
            revisions,
        } => Ok((
            to_data(&HistoryDto {
                resource_id: resource_id.as_str().to_owned(),
                revisions: revisions.iter().map(RevisionDto::from).collect(),
            })?,
            None,
        )),
        CommandResult::Completed { read_model, .. } => {
            Ok((to_data(&StatusDto::from(read_model))?, None))
        }
        CommandResult::Stale => Err(ErrorBody::new(
            ErrorCode::Conflict,
            "the library changed while the request ran; retry",
        )),
        CommandResult::Cancelled => {
            Err(ErrorBody::new(ErrorCode::Busy, "the request was cancelled"))
        }
        _ => Err(ErrorBody::new(
            ErrorCode::Internal,
            "the engine returned a result this protocol does not expose",
        )),
    }
}

/// One Prompt summary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PromptSummaryDto {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub content_format: ContentFormat,
    pub etag: String,
    pub updated_at: String,
}

impl From<&PromptSummary> for PromptSummaryDto {
    fn from(prompt: &PromptSummary) -> Self {
        Self {
            id: prompt.id.as_str().to_owned(),
            name: prompt.name.clone(),
            slug: prompt.slug.clone(),
            description: prompt.description.clone(),
            content_format: prompt.content_format,
            etag: content_etag(&prompt.digest, &prompt.updated_at),
            updated_at: prompt.updated_at.clone(),
        }
    }
}

impl From<&PromptPage> for PageDto<PromptSummaryDto> {
    fn from(page: &PromptPage) -> Self {
        Self {
            offset: page.offset,
            limit: page.limit,
            total_count: page.total_count,
            entries: page.entries.iter().map(PromptSummaryDto::from).collect(),
        }
    }
}

/// One Prompt with content.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PromptDto {
    pub id: String,
    pub name: String,
    pub slug: String,
    pub description: String,
    pub content_format: ContentFormat,
    pub content: String,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&Prompt> for PromptDto {
    fn from(prompt: &Prompt) -> Self {
        Self {
            id: prompt.id.as_str().to_owned(),
            name: prompt.name.to_string(),
            slug: prompt.slug.to_string(),
            description: prompt.description.clone(),
            content_format: prompt.content_format,
            content: prompt.content.clone(),
            created_at: prompt.created_at.clone(),
            updated_at: prompt.updated_at.clone(),
        }
    }
}

fn prompt_data(prompt: &Prompt) -> Result<(Value, Option<String>), ErrorBody> {
    Ok((
        to_data(&PromptDto::from(prompt))?,
        Some(content_etag(&prompt.digest, &prompt.updated_at)),
    ))
}

/// One Prompt search match: what an agent needs to choose a Prompt and read it by slug.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PromptMatchDto {
    pub slug: String,
    pub name: String,
    pub description: String,
}

/// `data` for `prompt_search`: the best matches, best first, and how many Prompts matched.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PromptSearchDto {
    pub total_count: usize,
    pub prompts: Vec<PromptMatchDto>,
}

impl From<&PromptPage> for PromptSearchDto {
    fn from(page: &PromptPage) -> Self {
        Self {
            total_count: page.total_count,
            prompts: page
                .entries
                .iter()
                .map(|prompt| PromptMatchDto {
                    slug: prompt.slug.clone(),
                    name: prompt.name.clone(),
                    description: prompt.description.clone(),
                })
                .collect(),
        }
    }
}

/// Converts a Prompt search into `data`.
///
/// # Errors
///
/// Returns an `internal` error when the read is not a page or the DTO cannot be encoded.
pub fn prompt_search_data(result: &PromptCommandResult) -> Result<Value, ErrorBody> {
    match result {
        PromptCommandResult::Page(page) => to_data(&PromptSearchDto::from(page)),
        PromptCommandResult::Prompt(_) => Err(ErrorBody::new(
            ErrorCode::Internal,
            "a Prompt search returned a single Prompt",
        )),
    }
}

/// Converts a Prompt read into `data` and an etag.
///
/// # Errors
///
/// Returns an `internal` error when the DTO cannot be encoded.
pub fn prompt_data_for(result: &PromptCommandResult) -> Result<(Value, Option<String>), ErrorBody> {
    match result {
        PromptCommandResult::Page(page) => {
            Ok((to_data(&PageDto::<PromptSummaryDto>::from(page))?, None))
        }
        PromptCommandResult::Prompt(prompt) => prompt_data(prompt),
    }
}

/// Converts a Prompt mutation into `data` and an etag.
///
/// # Errors
///
/// Returns `conflict` when the precondition no longer matched.
pub fn prompt_mutation_data(
    outcome: &PromptMutationOutcome,
) -> Result<(Value, Option<String>), Box<Response>> {
    match outcome {
        PromptMutationOutcome::Prompt(prompt) => prompt_data(prompt).map_err(failure),
        PromptMutationOutcome::Proposed(proposal) => Ok(proposed_data(proposal)),
        PromptMutationOutcome::Deleted => Ok((deleted(), None)),
        PromptMutationOutcome::Conflict(current) => Err(conflict(
            prompt_data(current).ok(),
            "the Prompt changed since if_match was read",
        )),
    }
}

/// One Context Collection summary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextSummaryDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub document_count: usize,
    pub file_count: usize,
    /// Approximate tokens of the notes plus the files as last recorded.
    pub tokens: u64,
    pub etag: String,
}

impl From<&ContextCollectionSummary> for ContextSummaryDto {
    fn from(collection: &ContextCollectionSummary) -> Self {
        Self {
            id: collection.id.as_str().to_owned(),
            slug: collection.slug.clone(),
            title: collection.title.clone(),
            description: collection.description.clone(),
            project_id: collection
                .project_id
                .as_ref()
                .map(|project| project.as_str().to_owned()),
            document_count: collection.document_count,
            file_count: collection.file_count,
            tokens: collection.token_count,
            etag: collection.updated_at.clone(),
        }
    }
}

/// One Context search match: what an agent needs to choose a Context and load it by slug.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextMatchDto {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub tokens: u64,
}

/// `data` for `context_search`: the best matches, best first, and how many Contexts matched.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextSearchDto {
    pub total_count: usize,
    pub contexts: Vec<ContextMatchDto>,
}

impl From<&ContextCollectionPage> for ContextSearchDto {
    fn from(page: &ContextCollectionPage) -> Self {
        Self {
            total_count: page.total_count,
            contexts: page
                .entries
                .iter()
                .map(|context| ContextMatchDto {
                    slug: context.slug.clone(),
                    title: context.title.clone(),
                    description: context.description.clone(),
                    tokens: context.token_count,
                })
                .collect(),
        }
    }
}

/// Converts a Context search into `data`.
///
/// # Errors
///
/// Returns an `internal` error when the read is not a page or the DTO cannot be encoded.
pub fn context_search_data(result: &ContextCommandResult) -> Result<Value, ErrorBody> {
    match result {
        ContextCommandResult::Collections(page) => to_data(&ContextSearchDto::from(page)),
        _ => Err(ErrorBody::new(
            ErrorCode::Internal,
            "a Context search returned something other than a page",
        )),
    }
}

/// One file reference in a Context.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextFileDto {
    pub id: String,
    pub path: String,
    /// Approximate tokens as last recorded.
    pub tokens: u64,
    pub recorded_at: String,
}

impl From<&ContextFile> for ContextFileDto {
    fn from(file: &ContextFile) -> Self {
        Self {
            id: file.id.as_str().to_owned(),
            path: file.path.to_string(),
            tokens: file.token_count,
            recorded_at: file.recorded_at.clone(),
        }
    }
}

/// One note or file as a Context was loaded.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RenderedPartDto {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ContextFileStatus>,
    pub tokens: u64,
}

/// `data` for `context_render`: the text that loads a Context, and what went into it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RenderedContextDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub text: String,
    pub tokens: u64,
    pub notes: Vec<RenderedPartDto>,
    pub files: Vec<RenderedPartDto>,
}

impl From<&RenderedContext> for RenderedContextDto {
    fn from(rendered: &RenderedContext) -> Self {
        Self {
            id: rendered.id.clone(),
            slug: rendered.slug.clone(),
            title: rendered.title.clone(),
            text: rendered.text.clone(),
            tokens: rendered.token_count,
            notes: rendered
                .notes
                .iter()
                .map(|note| RenderedPartDto {
                    path: note.relative_path.clone(),
                    status: None,
                    tokens: note.token_count,
                })
                .collect(),
            files: rendered
                .files
                .iter()
                .map(|file| RenderedPartDto {
                    path: file.path.clone(),
                    status: Some(file.status),
                    tokens: file.token_count,
                })
                .collect(),
        }
    }
}

/// One Context Document summary.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextDocumentSummaryDto {
    pub id: String,
    pub collection_id: String,
    pub relative_path: String,
    pub name: String,
    pub description: String,
    pub content_format: ContentFormat,
    pub tokens: u64,
    pub etag: String,
}

impl From<&ContextDocumentSummary> for ContextDocumentSummaryDto {
    fn from(document: &ContextDocumentSummary) -> Self {
        Self {
            id: document.id.as_str().to_owned(),
            collection_id: document.collection_id.as_str().to_owned(),
            relative_path: document.relative_path.clone(),
            name: document.name.clone(),
            description: document.description.clone(),
            content_format: document.content_format,
            tokens: document.token_count,
            etag: content_etag(&document.digest, &document.updated_at),
        }
    }
}

impl From<&ContextCollectionPage> for PageDto<ContextSummaryDto> {
    fn from(page: &ContextCollectionPage) -> Self {
        Self {
            offset: page.offset,
            limit: page.limit,
            total_count: page.total_count,
            entries: page.entries.iter().map(ContextSummaryDto::from).collect(),
        }
    }
}

impl From<&ContextDocumentPage> for PageDto<ContextDocumentSummaryDto> {
    fn from(page: &ContextDocumentPage) -> Self {
        Self {
            offset: page.offset,
            limit: page.limit,
            total_count: page.total_count,
            entries: page
                .entries
                .iter()
                .map(ContextDocumentSummaryDto::from)
                .collect(),
        }
    }
}

/// One Context Collection with its documents and file references.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub documents: Vec<ContextDocumentSummaryDto>,
    pub files: Vec<ContextFileDto>,
    pub tokens: u64,
    pub updated_at: String,
}

impl From<&ContextCollection> for ContextDto {
    fn from(collection: &ContextCollection) -> Self {
        Self {
            id: collection.id.as_str().to_owned(),
            slug: collection.slug.clone(),
            title: collection.title.clone(),
            description: collection.description.clone(),
            project_id: collection
                .project_id
                .as_ref()
                .map(|project| project.as_str().to_owned()),
            documents: collection
                .documents
                .iter()
                .map(ContextDocumentSummaryDto::from)
                .collect(),
            files: collection.files.iter().map(ContextFileDto::from).collect(),
            tokens: collection.token_count(),
            updated_at: collection.updated_at.clone(),
        }
    }
}

/// One Context Document with its body.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextDocumentDto {
    pub id: String,
    pub collection_id: String,
    pub relative_path: String,
    pub name: String,
    pub description: String,
    pub content_format: ContentFormat,
    pub body: String,
    pub updated_at: String,
}

impl From<&ContextDocument> for ContextDocumentDto {
    fn from(document: &ContextDocument) -> Self {
        Self {
            id: document.id.as_str().to_owned(),
            collection_id: document.collection_id.as_str().to_owned(),
            relative_path: document.relative_path.to_string(),
            name: document.name.to_string(),
            description: document.description.clone(),
            content_format: document.content_format,
            body: document.body.clone(),
            updated_at: document.updated_at.clone(),
        }
    }
}

fn collection_data(collection: &ContextCollection) -> Result<(Value, Option<String>), ErrorBody> {
    Ok((
        to_data(&ContextDto::from(collection))?,
        Some(collection.updated_at.clone()),
    ))
}

fn document_data(document: &ContextDocument) -> Result<(Value, Option<String>), ErrorBody> {
    Ok((
        to_data(&ContextDocumentDto::from(document))?,
        Some(content_etag(&document.digest, &document.updated_at)),
    ))
}

/// Converts a Context read into `data` and an etag.
///
/// # Errors
///
/// Returns an `internal` error when the DTO cannot be encoded.
pub fn context_data(result: &ContextCommandResult) -> Result<(Value, Option<String>), ErrorBody> {
    match result {
        ContextCommandResult::Collections(page) => {
            Ok((to_data(&PageDto::<ContextSummaryDto>::from(page))?, None))
        }
        ContextCommandResult::Documents(page) => Ok((
            to_data(&PageDto::<ContextDocumentSummaryDto>::from(page))?,
            None,
        )),
        ContextCommandResult::Collection(collection) => collection_data(collection),
        ContextCommandResult::Document(document) => document_data(document),
        ContextCommandResult::Rendered(rendered) => {
            Ok((to_data(&RenderedContextDto::from(rendered))?, None))
        }
        ContextCommandResult::Proposals(proposals) => Ok((to_data(proposals)?, None)),
        ContextCommandResult::Proposal(proposal) => Ok((to_data(proposal)?, None)),
    }
}

/// `data` for a stored Prompt or Context proposal: what an agent tells the user to review.
fn proposed_data(proposal: &ContentProposal) -> (Value, Option<String>) {
    (
        serde_json::json!({
            "proposal": "persisted",
            "proposal_id": proposal.id,
            "kind": proposal.change.kind(),
            "title": proposal.title,
            "review": "Tell the user to review it in Kitling under Review.",
        }),
        None,
    )
}

/// Converts a Context mutation into `data` and an etag.
///
/// # Errors
///
/// Returns `conflict` when the precondition no longer matched.
pub fn context_mutation_data(
    outcome: &ContextMutationOutcome,
) -> Result<(Value, Option<String>), Box<Response>> {
    match outcome {
        ContextMutationOutcome::Collection(collection) => {
            collection_data(collection).map_err(failure)
        }
        ContextMutationOutcome::Document(document) => document_data(document).map_err(failure),
        ContextMutationOutcome::Proposed(proposal) => Ok(proposed_data(proposal)),
        ContextMutationOutcome::Deleted => Ok((deleted(), None)),
        ContextMutationOutcome::CollectionConflict(current) => Err(conflict(
            collection_data(current).ok(),
            "the Context changed since if_match was read",
        )),
        ContextMutationOutcome::DocumentConflict(current) => Err(conflict(
            document_data(current).ok(),
            "the Context Document changed since if_match was read",
        )),
    }
}

fn deleted() -> Value {
    serde_json::json!({ "outcome": "deleted" })
}

// Boxed because every caller returns it as the `Err` of a `Result<_, Box<Response>>`.
#[allow(clippy::unnecessary_box_returns)]
fn failure(error: ErrorBody) -> Box<Response> {
    Box::new(Response::failure(error, None))
}

// Boxed because every caller returns it as the `Err` of a `Result<_, Box<Response>>`.
#[allow(clippy::unnecessary_box_returns)]
fn conflict(current: Option<(Value, Option<String>)>, message: &str) -> Box<Response> {
    let (data, etag) = current.map_or((None, None), |(data, etag)| (Some(data), etag));
    Box::new(Response {
        etag,
        ..Response::failure(ErrorBody::new(ErrorCode::Conflict, message), data)
    })
}
