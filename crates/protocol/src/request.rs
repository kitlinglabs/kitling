//! Requests and their translation into engine commands.

use domain::{
    content_proposal::{ContextSave, NoteChange, ProposedPrompt},
    harness::HarnessId,
    identifiers::{BundleDigest, PromptId, RevisionId},
    inputs::{
        AddProjectInput, CreatePromptInput, CreateResourceInput, ImportResourceInput,
        UpdatePromptInput, UpdateResourceInput,
    },
    installation::InstallPlan,
    lineage::{AuthoredDigest, Precondition},
    prompt_context::{ContentFormat, ContextCollection, ContextDocument, Prompt},
    resource::{InvocationPolicy, Resource, ResourceKind, Scope},
    trust::FileApproval,
};
use engine::{
    commands::{CommandResult, LibraryCommand},
    content::{ContentPageRequest, ContentPrecondition},
    contexts::{ContextCommand, ContextDocumentPageRequest, ContextMutation, ProjectChange},
    ids::Generation,
    install_preview::{InstallSource, ReviewedInstall},
    mutations::{IdempotencyKey, LibraryMutation},
    operation::Actor,
    prompts::{PromptCommand, PromptMutation},
    queries::{MAX_RESOURCE_DRAFT_PAGE_SIZE, ResourcePageRequest, ResourceSelector},
    read_models::ResolvedResource,
};
use serde::{Deserialize, Serialize};

use crate::SCHEMA;
use crate::evals::{EvalRequest, ResultsOf};
use crate::install_target::TargetQuery;
use crate::response::{ErrorBody, ErrorCode};

/// Builds and checks an install's [`TargetQuery`] from its request fields.
fn install_target(
    target_id: Option<String>,
    target_root: Option<String>,
    harness: Option<HarnessId>,
    scope: Option<Scope>,
    project: Option<String>,
) -> Result<TargetQuery, ErrorBody> {
    let query = TargetQuery {
        target_id,
        target_root,
        harness,
        scope,
        project,
    };
    query.validate()?;
    Ok(query)
}

/// Default page size for list requests.
pub const DEFAULT_PAGE_LIMIT: usize = 50;

const fn default_limit() -> usize {
    DEFAULT_PAGE_LIMIT
}

/// How many versions a history read returns unless asked.
pub const DEFAULT_HISTORY_LIMIT: usize = 20;

const fn default_history_limit() -> usize {
    DEFAULT_HISTORY_LIMIT
}

/// How many Prompts a search returns unless asked: enough to choose from, few enough to read.
pub const DEFAULT_SEARCH_LIMIT: usize = 8;

const fn default_search_limit() -> usize {
    DEFAULT_SEARCH_LIMIT
}

/// One request frame: the schema, an optional per-request actor, and the operation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct RequestEnvelope {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Narrows the session actor for this request; it can never widen it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The operation and its fields.
    #[serde(flatten)]
    pub request: Request,
}

/// Fields earlier revisions of `kitling.cli/1` accepted that a host now refuses, with why. A
/// removed field is refused rather than ignored so an old client learns its request changed
/// meaning.
const REMOVED_FIELDS: [(&str, &str); 1] = [(
    "plan_out",
    "the host never writes files for a client; save the plan document from the response \
     (`kitling install --plan-out` does this locally)",
)];

impl RequestEnvelope {
    /// Decodes one request frame, refusing fields earlier protocol revisions accepted.
    ///
    /// # Errors
    ///
    /// Returns a `usage` error for a removed field, an unknown Harness id, or a frame that is not
    /// a valid request.
    pub fn from_frame(frame: serde_json::Value) -> Result<Self, ErrorBody> {
        if let Some((field, reason)) = REMOVED_FIELDS
            .iter()
            .find(|(field, _)| frame.get(field).is_some())
        {
            return Err(usage(format!("{field} is not accepted: {reason}")));
        }
        // Harness ids on the wire must already be known to this process (built in or a loaded
        // spec); decoding never interns a client-chosen one.
        domain::harness::without_interning(|| serde_json::from_value(frame))
            .map_err(|error| usage(format!("invalid request: {error}")))
    }

    /// Wraps a request with the current schema and no actor override.
    #[must_use]
    pub fn new(request: Request) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            actor: None,
            request,
        }
    }

    /// Returns the effective actor: this request's override, else `session`.
    ///
    /// An override may only narrow the session actor (see [`narrows`]): an `agent:*` session
    /// stays an agent and a `cli:*` session can never become the app, so a client cannot
    /// escape the agent write policy by relabeling a request.
    ///
    /// # Errors
    ///
    /// Returns a `usage` error for a foreign schema or an invalid actor, and `approval_denied`
    /// when the override would widen the session actor.
    pub fn actor(&self, session: &Actor) -> Result<Actor, ErrorBody> {
        if self.schema != SCHEMA {
            return Err(ErrorBody::new(
                ErrorCode::Usage,
                format!("unsupported schema {:?}; expected {SCHEMA}", self.schema),
            ));
        }
        let Some(value) = self.actor.as_deref() else {
            return Ok(session.clone());
        };
        let actor = Actor::parse(value)
            .map_err(|error| ErrorBody::new(ErrorCode::Usage, error.to_string()))?;
        if narrows(session, &actor) {
            Ok(actor)
        } else {
            Err(ErrorBody::new(
                ErrorCode::ApprovalDenied,
                format!(
                    "a {} session cannot act as {}; a request may only narrow its session actor",
                    session.as_str(),
                    actor.as_str()
                ),
            ))
        }
    }
}

/// Whether `candidate` is no more privileged than `session`: the app above `cli:*` above
/// `agent:*` ([`engine::operation::ActorKind`]'s order).
#[must_use]
pub fn narrows(session: &Actor, candidate: &Actor) -> bool {
    candidate.kind() <= session.kind()
}

/// The actor of a session opened over the socket when its hello names none.
pub const UNKNOWN_CLIENT_ACTOR: &str = "cli:unknown";

/// Parses the actor an out-of-process client claims: `cli:<name>` or `agent:<name>`, defaulting
/// to [`UNKNOWN_CLIENT_ACTOR`]. Only the in-process Kitling app acts as `app`.
///
/// # Errors
///
/// Returns a `usage` error for `app` and for a value that is not `cli:<name>` or
/// `agent:<name>`.
pub fn parse_client_actor(value: Option<&str>) -> Result<Actor, ErrorBody> {
    let value = value.unwrap_or(UNKNOWN_CLIENT_ACTOR);
    let actor =
        Actor::parse(value).map_err(|error| ErrorBody::new(ErrorCode::Usage, error.to_string()))?;
    if actor == Actor::app() {
        return Err(ErrorBody::new(
            ErrorCode::Usage,
            "the app actor is reserved for the Kitling app; use cli:<name> or agent:<name>",
        ));
    }
    Ok(actor)
}

/// Every operation of `kitling.cli/1`, tagged by `op`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Library status summary.
    Status,
    /// One page of Resources of a kind.
    ResourceList {
        kind: ResourceKind,
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// One Resource with its content and etag.
    ResourceGet {
        kind: ResourceKind,
        selector: String,
    },
    /// Creates a Resource; retry-safe with `idempotency_key`.
    ResourceCreate {
        kind: ResourceKind,
        name: String,
        #[serde(default)]
        description: String,
        content: String,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        idempotency_key: Option<String>,
    },
    /// Changes a Resource's authored fields while `if_match` still names its authored state. A
    /// field left out keeps its stored value; an empty one clears it.
    ResourceUpdate {
        kind: ResourceKind,
        selector: String,
        if_match: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
        /// `false` saves the change as an attempt: an unpublished version on the current head
        /// that is never delivered until `ResourcePublish` publishes it. Absent or `true`
        /// applies it at once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        publish: Option<bool>,
    },
    /// Publishes an attempt (`ResourceUpdate` with `publish: false`): the Resource's published
    /// version moves to `revision_id` while `if_match` still names the published version the
    /// attempt was saved on, and delivery runs as for any change.
    ResourcePublish {
        kind: ResourceKind,
        selector: String,
        revision_id: String,
        if_match: String,
    },
    /// A Resource's versions, newest first; with `include_unpublished`, its attempts too, each
    /// marked `unpublished`.
    ResourceHistory {
        kind: ResourceKind,
        selector: String,
        #[serde(default)]
        include_unpublished: bool,
        #[serde(default = "default_history_limit")]
        limit: usize,
    },
    /// Deletes a Resource and its native artifacts; `dry_run` returns the plan only.
    ResourceDelete {
        kind: ResourceKind,
        selector: String,
        if_match: String,
        #[serde(default)]
        dry_run: bool,
    },
    /// Turns a Skill, Agent or Command off: it stays in the Library and no harness loads it.
    /// Copies Kitling wrote leave the harness folders; a changed copy and the user's own copy
    /// stay and are listed. An Instruction is refused. `resource_turn_on` undoes it.
    ResourceTurnOff {
        kind: ResourceKind,
        selector: String,
    },
    /// Turns an Off Resource on again: automatic delivery puts its copies back.
    ResourceTurnOn {
        kind: ResourceKind,
        selector: String,
    },
    /// Applies a change to a Resource, like `ResourceUpdate`, while `if_match` (when given)
    /// still names its head. Kept for callers that still propose: changes no longer wait for
    /// review, and `proposal_id` is ignored.
    ResourcePropose {
        kind: ResourceKind,
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<String>>,
    },
    /// Lists proposals newest first, optionally for one Resource.
    ProposalList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<ResourceKind>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// Reviews an install without writing; the response carries the plan document.
    InstallPlan {
        kind: ResourceKind,
        selector: String,
        /// The target id; with `target_root` it names a reviewed target exactly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// The reviewed install root; overrides a discovered target's root.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_root: Option<String>,
        /// Discovers the target among this Harness's targets for the Resource.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<HarnessId>,
        /// Narrows discovery to user or project targets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Scope>,
        /// Narrows discovery to one Project's target, by name or id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
    },
    /// Plans and applies an install; `dry_run` stops after planning.
    InstallApply {
        kind: ResourceKind,
        selector: String,
        /// The target id; with `target_root` it names a reviewed target exactly.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// The reviewed install root; overrides a discovered target's root.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_root: Option<String>,
        /// Discovers the target among this Harness's targets for the Resource.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        harness: Option<HarnessId>,
        /// Narrows discovery to user or project targets.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<Scope>,
        /// Narrows discovery to one Project's target, by name or id.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// Applies a previously reviewed plan document unchanged.
    InstallApplyPlan { plan: Box<InstallPlan> },
    /// Removes one installed artifact of a Resource; `dry_run` lists the artifacts.
    Uninstall {
        kind: ResourceKind,
        selector: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
        #[serde(default)]
        dry_run: bool,
    },
    /// One page of Prompts.
    PromptList {
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// The Prompts that best match `query`, as compact summaries for an agent to choose from.
    PromptSearch {
        #[serde(default)]
        query: String,
        #[serde(default = "default_search_limit")]
        limit: usize,
    },
    /// One Prompt, by id or slug.
    PromptGet { id: String },
    /// Creates a Prompt.
    PromptCreate {
        name: String,
        #[serde(default)]
        description: String,
        content: String,
        #[serde(default)]
        content_format: ContentFormat,
    },
    /// Updates a Prompt, by id or slug, while `if_match` still matches. A field left out keeps
    /// its stored value; an empty one clears it.
    PromptUpdate {
        id: String,
        if_match: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_format: Option<ContentFormat>,
    },
    /// Deletes a Prompt while `if_match` still matches.
    PromptDelete { id: String, if_match: String },
    /// One page of Context Collections.
    ContextList {
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// The Contexts that best match `query`, as compact summaries for an agent to choose from.
    ContextSearch {
        #[serde(default)]
        query: String,
        #[serde(default = "default_search_limit")]
        limit: usize,
    },
    /// One Context Collection, by id or slug, with its document summaries and file references.
    ContextGet { id: String },
    /// One Context, by id or slug, rendered into the text that loads it into a session.
    ContextRender { id: String },
    /// Creates a Context Collection, optionally in a Project whose folder file references are
    /// relative to.
    ContextCreate {
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Updates a Context Collection while `if_match` still matches. A field left out (`project`
    /// too) keeps its stored value; an empty one clears it.
    ContextUpdate {
        id: String,
        if_match: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        project: Option<String>,
    },
    /// Deletes a Context Collection and its documents while `if_match` still matches.
    ContextDelete { id: String, if_match: String },
    /// One page of documents in a Context Collection.
    ContextDocumentList {
        collection_id: String,
        #[serde(default)]
        query: String,
        #[serde(default)]
        offset: usize,
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// One Context Document.
    ContextDocumentGet { id: String },
    /// Creates a Context Document.
    ContextDocumentCreate {
        collection_id: String,
        relative_path: String,
        name: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        content_format: ContentFormat,
        body: String,
    },
    /// Updates a Context Document while `if_match` still matches. A field left out keeps its
    /// stored value; an empty one clears it.
    ContextDocumentUpdate {
        id: String,
        if_match: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        relative_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_format: Option<ContentFormat>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        body: Option<String>,
    },
    /// Deletes a Context Document while `if_match` still matches.
    ContextDocumentDelete { id: String, if_match: String },
    /// Applies one save to a new or existing Context atomically: its fields, notes to write
    /// or remove, and files to reference or drop. Updating needs `if_match`.
    ContextSave {
        #[serde(flatten)]
        save: ContextSaveFields,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
    },
    /// Proposes a Context save for the user to accept in Kitling.
    ContextPropose {
        #[serde(flatten)]
        save: ContextSaveFields,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_id: Option<String>,
    },
    /// Creates a Prompt (`name` and `content` required), or changes `prompt` as `PromptUpdate`
    /// does: a field left out keeps its stored value. It applies at once.
    PromptPropose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        if_match: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proposal_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content_format: Option<ContentFormat>,
    },
    /// Dismisses a Prompt or Context proposal without applying it.
    ProposalDismiss { id: String },
    /// Adds a reference to a file in a Context's Project folder.
    ContextFileAdd { collection_id: String, path: String },
    /// Removes a file reference from a Context.
    ContextFileRemove { id: String },
    /// Records a referenced file's current contents, so it reads as current again.
    ContextFileRefresh { id: String },
    /// Registers a local Project.
    ProjectAdd { name: String, path: String },
    /// Export Library: writes the whole Library as one Library file (`.kitling-library`) at
    /// `file`, an absolute path, replacing a file already there.
    LibraryExport { file: String },
    /// Import Library: imports the Library file at `file`, an absolute path, into this Library,
    /// which must have no Resources or sources.
    LibraryImport { file: String },
    /// Imports one local Resource file, or with `review`, one skill folder exactly as its
    /// `install_preview` was reviewed. Allowing a permission is a trust grant.
    Import {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        review: Option<InstallReview>,
    },
    /// Previews installing one skill folder: files, Targets, trust flags, and decisions.
    InstallPreview { path: String },
    /// Approves files of one Resource at their reviewed digests (a trust grant).
    FileApprove {
        resource_id: String,
        files: Vec<FileApproval>,
    },
    /// Proposes an upstream source for the user to review in Kitling: its URL, reference, and
    /// path are validated and stored with the actor. Nothing is fetched; accepting it in the app
    /// opens the install preview and never installs.
    SourcePropose {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// The upstream sources, with their pins, members, and last update checks.
    SourceList {
        #[serde(default = "default_limit")]
        limit: usize,
    },
    /// One upstream source, by id.
    SourceStatus { source: String },
    /// Fetches a git source and previews what installing it would do: the commit its reference
    /// resolves to, and each member folder's install preview. Installs nothing.
    SourcePreview {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    /// Checks one configured source for an update now (rate-limited for agents and the command
    /// line). Records the check; never applies anything.
    SourceCheck { source: String },
    /// Plans an eval run of a skill and starts nothing: the harnesses that can and can't run
    /// and why, the tuning and held-out case counts, trials, and the estimate.
    EvalPlan(crate::evals::EvalRunFields),
    /// Starts an eval run in the host serving the Library and answers with its `run_id` at
    /// once. The version under test is `revision_id` (an attempt) or the published version; an
    /// attempt is compared with the published version, on the published version's cases.
    EvalStart(crate::evals::EvalRunFields),
    /// Waits up to `wait_seconds` (at most 50) for a run to finish, or with `after`, for more
    /// than `after` trials to have started; answers with how far it is.
    EvalStatus {
        run_id: String,
        #[serde(default)]
        wait_seconds: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after: Option<u64>,
    },
    /// Stops a run; an agent may stop only runs it started.
    EvalCancel { run_id: String },
    /// A run's results, by `run_id` or the newest run of `skill`: the verdict first, then the
    /// cases an agent may see.
    EvalResults {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skill: Option<String>,
        #[serde(default)]
        detailed: bool,
    },
    /// One page of one trial's transcript, from `offset`.
    EvalTrial {
        run_id: String,
        trial_id: String,
        #[serde(default)]
        offset: usize,
    },
    /// The published version's eval suite: its cases an agent may see and the held-out count.
    EvalSuiteGet { skill: String },
    /// Adds tuning cases, changes or removes cases, while `if_match` (the suite's etag) still
    /// names the published version. What only the user may change waits for them.
    EvalSuiteSave {
        skill: String,
        if_match: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cases: Vec<crate::evals::EvalCaseInput>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove: Vec<String>,
    },
    /// Drafts cases for a skill from its description with Claude Code; saves nothing.
    EvalCasesDraft { skill: String },
}

/// What the user reviewed in an install preview, carried by the install.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct InstallReview {
    /// The preview's `digest`; a folder that no longer matches is refused.
    pub digest: String,
    /// Decision rows answered Allow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<FileApproval>,
    /// Decision rows answered Don't allow.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny: Vec<FileApproval>,
    /// Target ids that should not receive the Resource.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_targets: Vec<String>,
}

/// The fields of a Context save, as a request carries them.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ContextSaveFields {
    /// The existing Context, by id or slug; absent creates one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The Project id whose folder file paths are relative to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<NoteChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_notes: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_files: Vec<String>,
}

impl From<ContextSaveFields> for ContextSave {
    fn from(fields: ContextSaveFields) -> Self {
        Self {
            context: fields.context,
            title: fields.title,
            description: fields.description,
            project_id: fields.project,
            notes: fields.notes,
            remove_notes: fields.remove_notes,
            files: fields.files,
            remove_files: fields.remove_files,
        }
    }
}

/// Host-supplied facts `into_engine` needs but a request does not carry.
#[derive(Clone, Debug)]
pub struct EngineContext {
    /// The generation observed from the coordinator.
    pub generation: Generation,
    /// Current time as an RFC 3339 timestamp, stamped on proposals.
    pub now: String,
    /// Current time in epoch milliseconds, used as the proposal draft generation.
    pub now_ms: u64,
}

/// What the host must do with the engine for one request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EngineRequest {
    /// Read the coordinator's published status model.
    Status,
    /// Execute one library command.
    Command(Box<LibraryCommand>),
    /// Execute [`LibraryCommand::ResolveResource`], then continue with `then`.
    Resolve {
        /// The Resource to resolve.
        selector: ResourceSelector,
        /// The action on the resolved Resource.
        then: Box<ResolvedAction>,
    },
    /// Run one Prompt read.
    Prompt(PromptCommand),
    /// Search Prompts and answer with compact matches.
    PromptSearch(ContentPageRequest),
    /// Apply one Prompt mutation as the request actor.
    PromptMutation(Box<PromptMutation>),
    /// Read the Prompt, then apply [`PromptPatch::into_mutation`] as the request actor.
    PromptPatch(Box<PromptPatch>),
    /// Run one Context read.
    Context(ContextCommand),
    /// Search Contexts and answer with compact matches.
    ContextSearch(ContentPageRequest),
    /// List Resource proposals and Prompt and Context proposals together, newest first.
    AllProposals { limit: usize },
    /// Apply one Context mutation as the request actor.
    ContextMutation(Box<ContextMutation>),
    /// Read the Context, then apply [`ContextPatch::into_mutation`] as the request actor.
    ContextPatch(Box<ContextPatch>),
    /// Read the Context Document, then apply [`ContextDocumentPatch::into_mutation`] as the
    /// request actor.
    ContextDocumentPatch(Box<ContextDocumentPatch>),
    /// Fetch or check an upstream source: work only a host with `git` can run.
    Source(SourceRequest),
    /// Plan, run, wait on, stop or read an eval run, or read or change a suite: work only the
    /// host serving the Library runs.
    Eval(Box<crate::evals::EvalRequest>),
}

/// Upstream source work that reaches the network. The engine has no git port, so the host runs
/// it; every field was validated before anything runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceRequest {
    /// Fetch and preview a git source.
    Preview(domain::upstream::ProposedSource),
    /// Check one configured source for an update.
    Check(domain::identifiers::UpstreamSourceId),
}

/// How a [`PromptPatch`] applies.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PatchVia {
    /// As `prompt_update`.
    Update,
    /// As `prompt_propose`, recorded as a proposal; `proposal_id` is ignored.
    Proposal { proposal_id: Option<String> },
}

/// A Prompt update whose omitted fields keep their stored values. The host reads the Prompt,
/// then applies [`Self::into_mutation`]; the precondition still guards the write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PromptPatch {
    /// The Prompt, by id or slug.
    pub id: PromptId,
    pub name: Option<String>,
    pub description: Option<String>,
    pub content: Option<String>,
    pub content_format: Option<ContentFormat>,
    /// The state the caller read; `None` (a proposal without `if_match`) expects the Prompt as
    /// the host read it.
    pub expected: Option<ContentPrecondition>,
    pub via: PatchVia,
}

impl PromptPatch {
    /// The mutation that applies this patch over `current`, the stored Prompt.
    #[must_use]
    pub fn into_mutation(self, current: &Prompt) -> PromptMutation {
        let expected = self
            .expected
            .unwrap_or_else(|| ContentPrecondition::from_prompt(current));
        let name = self.name.unwrap_or_else(|| current.name.to_string());
        let description = self
            .description
            .unwrap_or_else(|| current.description.clone());
        let content = self.content.unwrap_or_else(|| current.content.clone());
        let content_format = self.content_format.unwrap_or(current.content_format);
        match self.via {
            PatchVia::Update => PromptMutation::Update {
                input: UpdatePromptInput {
                    id: current.id.clone(),
                    name,
                    description,
                    content,
                    content_format,
                },
                expected,
            },
            PatchVia::Proposal { proposal_id } => PromptMutation::Propose {
                proposal: ProposedPrompt {
                    prompt: Some(current.id.as_str().to_owned()),
                    name,
                    description,
                    content,
                    content_format,
                },
                if_match: Some(content_etag(&expected.digest, &expected.updated_at)),
                proposal_id,
            },
        }
    }
}

/// A Context update whose omitted fields keep their stored values. The host reads the Context,
/// then applies [`Self::into_mutation`]; `expected_updated_at` still guards the write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextPatch {
    /// The Context, by id or slug.
    pub id: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub project: ProjectChange,
    pub expected_updated_at: String,
}

impl ContextPatch {
    /// The mutation that applies this patch over `current`, the stored Context.
    #[must_use]
    pub fn into_mutation(self, current: &ContextCollection) -> ContextMutation {
        ContextMutation::UpdateCollection {
            id: current.id.as_str().to_owned(),
            title: self.title.unwrap_or_else(|| current.title.clone()),
            description: self
                .description
                .unwrap_or_else(|| current.description.clone()),
            project_id: self.project,
            expected_updated_at: self.expected_updated_at,
        }
    }
}

/// A Context Document update whose omitted fields keep their stored values. The host reads the
/// document, then applies [`Self::into_mutation`]; `expected` still guards the write.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDocumentPatch {
    pub id: String,
    pub relative_path: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub content_format: Option<ContentFormat>,
    pub body: Option<String>,
    pub expected: ContentPrecondition,
}

impl ContextDocumentPatch {
    /// The mutation that applies this patch over `current`, the stored document.
    #[must_use]
    pub fn into_mutation(self, current: &ContextDocument) -> ContextMutation {
        ContextMutation::UpdateDocument {
            id: current.id.as_str().to_owned(),
            relative_path: self
                .relative_path
                .unwrap_or_else(|| current.relative_path.to_string()),
            name: self.name.unwrap_or_else(|| current.name.to_string()),
            description: self
                .description
                .unwrap_or_else(|| current.description.clone()),
            content_format: self.content_format.unwrap_or(current.content_format),
            body: self.body.unwrap_or_else(|| current.body.clone()),
            expected: self.expected,
        }
    }
}

/// An action to run once a selector resolved to exactly one Resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ResolvedAction {
    /// Read the Resource.
    Get,
    /// Update it under `precondition`, by default its head as resolved. A field left `None`
    /// keeps its stored value: the host fills it with [`Self::with_stored_fields`] first.
    /// `publish: false` saves the change as an unpublished attempt.
    Update {
        name: Option<String>,
        description: Option<String>,
        content: Option<String>,
        tags: Option<Vec<String>>,
        precondition: Option<Precondition>,
        publish: bool,
    },
    /// Publish the attempt `revision_id` under `precondition` (the published version).
    Publish {
        revision_id: RevisionId,
        precondition: Precondition,
    },
    /// Read its versions, newest first.
    History {
        include_unpublished: bool,
        limit: usize,
    },
    /// Plan its deletion, then continue with `then`.
    PlanDeletion {
        precondition: Option<Precondition>,
        then: FollowUp,
    },
    /// Turn it off.
    TurnOff,
    /// Turn it on.
    TurnOn,
    /// List its proposals.
    ListProposals { limit: usize },
    /// Plan an install into `target` (resolved by the host when it is a query), then continue
    /// with `then`.
    PlanInstall {
        target: TargetQuery,
        precondition: Option<Precondition>,
        then: FollowUp,
    },
}

/// What to do with a plan a command returned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FollowUp {
    /// Report the plan; change nothing.
    Report,
    /// Apply the returned install plan.
    ApplyInstall,
    /// Apply the returned deletion plan.
    DeleteResource,
    /// Remove one artifact of the returned deletion plan.
    RemoveAvailability { artifact_id: Option<String> },
}

fn usage(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Usage, message)
}

fn invalid<E: std::fmt::Display>(field: &str) -> impl FnOnce(E) -> ErrorBody + '_ {
    move |error| usage(format!("invalid {field}: {error}"))
}

/// Prefix of the etag form that names a Resource's authored state rather than its head.
const AUTHORED_ETAG_PREFIX: &str = "authored:";

/// Parses a Resource etag: `authored:<authored_digest>` (the form [`resource_etag`] emits),
/// `<head_revision>@<bundle_digest>`, or a bare head revision.
///
/// # Errors
///
/// Returns a `usage` error for a malformed etag.
pub fn parse_resource_etag(etag: &str) -> Result<Precondition, ErrorBody> {
    if let Some(digest) = etag.strip_prefix(AUTHORED_ETAG_PREFIX) {
        return Ok(Precondition::Authored(
            AuthoredDigest::try_new(digest).map_err(invalid("if_match"))?,
        ));
    }
    match etag.split_once('@') {
        Some((head, bundle)) => Ok(Precondition::HeadAndBundle {
            head: RevisionId::try_new(head).map_err(invalid("if_match"))?,
            bundle_digest: BundleDigest::try_new(bundle).map_err(invalid("if_match"))?,
        }),
        None => Ok(Precondition::Head(
            RevisionId::try_new(etag).map_err(invalid("if_match"))?,
        )),
    }
}

/// Formats a Resource's etag from its authored state, so revisions that change only metadata
/// (a delivered copy linked back, sync) leave it valid while any authored change makes it stale.
#[must_use]
pub fn resource_etag(authored_digest: &AuthoredDigest) -> String {
    format!("{AUTHORED_ETAG_PREFIX}{authored_digest}")
}

/// Formats the etag of a digest-and-timestamp entity (Prompt or Context Document).
#[must_use]
pub fn content_etag(digest: &str, updated_at: &str) -> String {
    format!("{digest}@{updated_at}")
}

fn parse_content_etag(etag: &str) -> Result<(String, String), ErrorBody> {
    etag.split_once('@')
        .filter(|(digest, updated_at)| !digest.is_empty() && !updated_at.is_empty())
        .map(|(digest, updated_at)| (digest.to_owned(), updated_at.to_owned()))
        .ok_or_else(|| usage("invalid if_match: expected <digest>@<updated_at>"))
}

/// The smallest page a list or search returns.
pub const MIN_PAGE_LIMIT: usize = 1;

/// Checks a page size: a page holds at least [`MIN_PAGE_LIMIT`] entries.
fn page_limit(limit: usize) -> Result<usize, ErrorBody> {
    if limit < MIN_PAGE_LIMIT {
        return Err(usage(format!(
            "limit must be at least {MIN_PAGE_LIMIT}; got {limit}"
        )));
    }
    Ok(limit)
}

fn prompt_id(id: String) -> Result<PromptId, ErrorBody> {
    PromptId::try_new(id).map_err(invalid("id"))
}

fn optional_precondition(etag: Option<&str>) -> Result<Option<Precondition>, ErrorBody> {
    etag.map(parse_resource_etag).transpose()
}

fn selector(kind: ResourceKind, value: String) -> Result<ResourceSelector, ErrorBody> {
    if value.trim().is_empty() {
        return Err(usage("selector must not be empty"));
    }
    Ok(ResourceSelector { kind, value })
}

fn resolve(
    kind: ResourceKind,
    value: String,
    then: ResolvedAction,
) -> Result<EngineRequest, ErrorBody> {
    Ok(EngineRequest::Resolve {
        selector: selector(kind, value)?,
        then: Box::new(then),
    })
}

fn eval(request: EvalRequest) -> EngineRequest {
    EngineRequest::Eval(Box::new(request))
}

fn command(command: LibraryCommand) -> EngineRequest {
    EngineRequest::Command(Box::new(command))
}

/// A Library file's path, which must be absolute: the host's working folder is not the caller's.
fn absolute_file(file: String) -> Result<std::path::PathBuf, ErrorBody> {
    let path = std::path::PathBuf::from(file);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(ErrorBody::new(
            ErrorCode::Usage,
            "the Library file must be an absolute path",
        ))
    }
}

fn mutate(generation: Generation, mutation: LibraryMutation) -> EngineRequest {
    command(LibraryCommand::Mutate {
        generation,
        mutation,
    })
}

impl Request {
    /// Translates this request into the engine work the host must run.
    ///
    /// # Errors
    ///
    /// Returns a `usage` error when a field is malformed.
    #[allow(clippy::too_many_lines)]
    pub fn into_engine(self, context: &EngineContext) -> Result<EngineRequest, ErrorBody> {
        let generation = context.generation;
        Ok(match self {
            Self::Status => EngineRequest::Status,
            Self::ResourceList {
                kind,
                query,
                offset,
                limit,
            } => command(LibraryCommand::ReadResourcePage {
                generation,
                request: ResourcePageRequest::new(offset, page_limit(limit)?, query, Some(kind)),
            }),
            Self::ResourceGet { kind, selector } => resolve(kind, selector, ResolvedAction::Get)?,
            Self::ResourceCreate {
                kind,
                name,
                description,
                content,
                tags,
                project_id,
                idempotency_key,
            } => mutate(
                generation,
                LibraryMutation::CreateResource {
                    input: CreateResourceInput {
                        name,
                        description,
                        kind,
                        content,
                        tags,
                        invocation_policy: InvocationPolicy::default(),
                    },
                    project_id,
                    idempotency_key: idempotency_key
                        .map(IdempotencyKey::new)
                        .transpose()
                        .map_err(invalid("idempotency_key"))?,
                },
            ),
            Self::ResourceUpdate {
                kind,
                selector,
                if_match,
                name,
                description,
                content,
                tags,
                publish,
            } => resolve(
                kind,
                selector,
                ResolvedAction::Update {
                    name,
                    description,
                    content,
                    tags,
                    precondition: Some(parse_resource_etag(&if_match)?),
                    publish: publish.unwrap_or(true),
                },
            )?,
            Self::ResourcePublish {
                kind,
                selector,
                revision_id,
                if_match,
            } => resolve(
                kind,
                selector,
                ResolvedAction::Publish {
                    revision_id: RevisionId::try_new(revision_id)
                        .map_err(invalid("revision_id"))?,
                    precondition: parse_resource_etag(&if_match)?,
                },
            )?,
            Self::ResourceHistory {
                kind,
                selector,
                include_unpublished,
                limit,
            } => resolve(
                kind,
                selector,
                ResolvedAction::History {
                    include_unpublished,
                    limit: page_limit(limit)?
                        .min(engine::library_runtime::MAX_RESOURCE_REVISION_PAGE_SIZE),
                },
            )?,
            Self::ResourceDelete {
                kind,
                selector,
                if_match,
                dry_run,
            } => resolve(
                kind,
                selector,
                ResolvedAction::PlanDeletion {
                    precondition: Some(parse_resource_etag(&if_match)?),
                    then: if dry_run {
                        FollowUp::Report
                    } else {
                        FollowUp::DeleteResource
                    },
                },
            )?,
            Self::ResourceTurnOff { kind, selector } => {
                resolve(kind, selector, ResolvedAction::TurnOff)?
            }
            Self::ResourceTurnOn { kind, selector } => {
                resolve(kind, selector, ResolvedAction::TurnOn)?
            }
            Self::ResourcePropose {
                kind,
                selector,
                if_match,
                name,
                description,
                content,
                tags,
                ..
            } => resolve(
                kind,
                selector,
                ResolvedAction::Update {
                    name,
                    description,
                    content,
                    tags,
                    precondition: optional_precondition(if_match.as_deref())?,
                    publish: true,
                },
            )?,
            Self::ProposalList {
                kind,
                selector,
                limit,
            } => match (kind, selector) {
                (Some(kind), Some(value)) => resolve(
                    kind,
                    value,
                    ResolvedAction::ListProposals {
                        limit: page_limit(limit)?,
                    },
                )?,
                (None, None) => EngineRequest::AllProposals {
                    limit: page_limit(limit)?.min(MAX_RESOURCE_DRAFT_PAGE_SIZE),
                },
                _ => {
                    return Err(usage(
                        "proposal_list needs both kind and selector, or neither",
                    ));
                }
            },
            Self::InstallPlan {
                kind,
                selector,
                target,
                target_root,
                harness,
                scope,
                project,
                if_match,
            } => resolve(
                kind,
                selector,
                ResolvedAction::PlanInstall {
                    target: install_target(target, target_root, harness, scope, project)?,
                    precondition: optional_precondition(if_match.as_deref())?,
                    then: FollowUp::Report,
                },
            )?,
            Self::InstallApply {
                kind,
                selector,
                target,
                target_root,
                harness,
                scope,
                project,
                if_match,
                dry_run,
            } => resolve(
                kind,
                selector,
                ResolvedAction::PlanInstall {
                    target: install_target(target, target_root, harness, scope, project)?,
                    precondition: optional_precondition(if_match.as_deref())?,
                    then: if dry_run {
                        FollowUp::Report
                    } else {
                        FollowUp::ApplyInstall
                    },
                },
            )?,
            Self::InstallApplyPlan { plan } => {
                mutate(generation, LibraryMutation::Install { plan })
            }
            Self::Uninstall {
                kind,
                selector,
                artifact_id,
                if_match,
                dry_run,
            } => resolve(
                kind,
                selector,
                ResolvedAction::PlanDeletion {
                    precondition: optional_precondition(if_match.as_deref())?,
                    then: if dry_run {
                        FollowUp::Report
                    } else {
                        FollowUp::RemoveAvailability { artifact_id }
                    },
                },
            )?,
            Self::PromptList {
                query,
                offset,
                limit,
            } => EngineRequest::Prompt(PromptCommand::ReadPage(ContentPageRequest::new(
                offset,
                page_limit(limit)?,
                query,
            ))),
            Self::PromptSearch { query, limit } => {
                EngineRequest::PromptSearch(ContentPageRequest::new(0, page_limit(limit)?, query))
            }
            Self::PromptGet { id } => {
                EngineRequest::Prompt(PromptCommand::Read { id: prompt_id(id)? })
            }
            Self::PromptCreate {
                name,
                description,
                content,
                content_format,
            } => EngineRequest::PromptMutation(Box::new(PromptMutation::Create {
                input: CreatePromptInput {
                    name,
                    description,
                    content,
                    content_format,
                },
            })),
            Self::PromptUpdate {
                id,
                if_match,
                name,
                description,
                content,
                content_format,
            } => {
                let (digest, updated_at) = parse_content_etag(&if_match)?;
                EngineRequest::PromptPatch(Box::new(PromptPatch {
                    id: prompt_id(id)?,
                    name,
                    description,
                    content,
                    content_format,
                    expected: Some(ContentPrecondition { digest, updated_at }),
                    via: PatchVia::Update,
                }))
            }
            Self::PromptDelete { id, if_match } => {
                let (digest, updated_at) = parse_content_etag(&if_match)?;
                EngineRequest::PromptMutation(Box::new(PromptMutation::Delete {
                    id: prompt_id(id)?,
                    expected: ContentPrecondition { digest, updated_at },
                }))
            }
            Self::ContextList {
                query,
                offset,
                limit,
            } => EngineRequest::Context(ContextCommand::ReadCollections(ContentPageRequest::new(
                offset,
                page_limit(limit)?,
                query,
            ))),
            Self::ContextSearch { query, limit } => {
                EngineRequest::ContextSearch(ContentPageRequest::new(0, page_limit(limit)?, query))
            }
            Self::ContextGet { id } => {
                EngineRequest::Context(ContextCommand::ReadCollection { id })
            }
            Self::ContextRender { id } => EngineRequest::Context(ContextCommand::Render { id }),
            Self::ContextCreate {
                title,
                description,
                project,
            } => EngineRequest::ContextMutation(Box::new(ContextMutation::CreateCollection {
                title,
                description,
                project_id: project.filter(|project| !project.is_empty()),
            })),
            Self::ContextUpdate {
                id,
                if_match,
                title,
                description,
                project,
            } => EngineRequest::ContextPatch(Box::new(ContextPatch {
                id,
                title,
                description,
                project: match project {
                    None => ProjectChange::Keep,
                    Some(project) if project.is_empty() => ProjectChange::Clear,
                    Some(project) => ProjectChange::Set(project),
                },
                expected_updated_at: if_match,
            })),
            Self::ContextDelete { id, if_match } => {
                EngineRequest::ContextMutation(Box::new(ContextMutation::DeleteCollection {
                    id,
                    expected_updated_at: if_match,
                }))
            }
            Self::ContextDocumentList {
                collection_id,
                query,
                offset,
                limit,
            } => EngineRequest::Context(ContextCommand::ReadDocuments(
                ContextDocumentPageRequest::new(collection_id, offset, page_limit(limit)?, query),
            )),
            Self::ContextDocumentGet { id } => {
                EngineRequest::Context(ContextCommand::ReadDocument { id })
            }
            Self::ContextDocumentCreate {
                collection_id,
                relative_path,
                name,
                description,
                content_format,
                body,
            } => EngineRequest::ContextMutation(Box::new(ContextMutation::CreateDocument {
                collection_id,
                relative_path,
                name,
                description,
                content_format,
                body,
            })),
            Self::ContextDocumentUpdate {
                id,
                if_match,
                relative_path,
                name,
                description,
                content_format,
                body,
            } => {
                let (digest, updated_at) = parse_content_etag(&if_match)?;
                EngineRequest::ContextDocumentPatch(Box::new(ContextDocumentPatch {
                    id,
                    relative_path,
                    name,
                    description,
                    content_format,
                    body,
                    expected: ContentPrecondition { digest, updated_at },
                }))
            }
            Self::ContextDocumentDelete { id, if_match } => {
                let (digest, updated_at) = parse_content_etag(&if_match)?;
                EngineRequest::ContextMutation(Box::new(ContextMutation::DeleteDocument {
                    id,
                    expected: ContentPrecondition { digest, updated_at },
                }))
            }
            Self::ContextSave { save, if_match } => {
                let save = ContextSave::from(save);
                if save.context.is_some() && if_match.is_none() {
                    return Err(usage("updating a context needs if_match from context_get"));
                }
                EngineRequest::ContextMutation(Box::new(ContextMutation::Save {
                    save,
                    expected_updated_at: if_match,
                }))
            }
            Self::ContextPropose {
                save,
                if_match,
                proposal_id,
            } => EngineRequest::ContextMutation(Box::new(ContextMutation::Propose {
                save: save.into(),
                if_match,
                proposal_id,
            })),
            Self::PromptPropose {
                prompt: Some(prompt),
                if_match,
                proposal_id,
                name,
                description,
                content,
                content_format,
            } => EngineRequest::PromptPatch(Box::new(PromptPatch {
                id: prompt_id(prompt)?,
                name,
                description,
                content,
                content_format,
                expected: if_match
                    .map(|etag| {
                        parse_content_etag(&etag)
                            .map(|(digest, updated_at)| ContentPrecondition { digest, updated_at })
                    })
                    .transpose()?,
                via: PatchVia::Proposal { proposal_id },
            })),
            Self::PromptPropose {
                prompt: None,
                proposal_id,
                name,
                description,
                content,
                content_format,
                ..
            } => {
                let (Some(name), Some(body)) = (name, content) else {
                    return Err(usage(
                        "prompt_propose without prompt creates one and needs name and content",
                    ));
                };
                EngineRequest::PromptMutation(Box::new(PromptMutation::Propose {
                    proposal: ProposedPrompt {
                        prompt: None,
                        name,
                        description: description.unwrap_or_default(),
                        content: body,
                        content_format: content_format.unwrap_or_default(),
                    },
                    if_match: None,
                    proposal_id,
                }))
            }
            Self::ProposalDismiss { id } => {
                EngineRequest::ContextMutation(Box::new(ContextMutation::DismissProposal { id }))
            }
            Self::ContextFileAdd {
                collection_id,
                path,
            } => EngineRequest::ContextMutation(Box::new(ContextMutation::AddFile {
                collection_id,
                path,
            })),
            Self::ContextFileRemove { id } => {
                EngineRequest::ContextMutation(Box::new(ContextMutation::RemoveFile { id }))
            }
            Self::ContextFileRefresh { id } => {
                EngineRequest::ContextMutation(Box::new(ContextMutation::MarkFileCurrent { id }))
            }
            Self::ProjectAdd { name, path } => mutate(
                generation,
                LibraryMutation::AddProject {
                    input: AddProjectInput { name, path },
                },
            ),
            Self::Import { path, review: None } => mutate(
                generation,
                LibraryMutation::ImportResource {
                    input: ImportResourceInput { path },
                },
            ),
            Self::Import {
                path,
                review: Some(review),
            } => {
                let digest = BundleDigest::try_new(review.digest)
                    .map_err(|error| ErrorBody::new(ErrorCode::Usage, error.message))?;
                mutate(
                    generation,
                    // A command-line import carries no Project: user scope.
                    LibraryMutation::ImportFolder {
                        path,
                        project_id: None,
                        reviewed: Box::new(ReviewedInstall {
                            bundle_digest: Some(digest),
                            allowed: review.allow,
                            declined: review.deny,
                            excluded_target_ids: review.skip_targets,
                            request_id: None,
                            project_id: None,
                        }),
                    },
                )
            }
            Self::LibraryExport { file } => mutate(
                generation,
                LibraryMutation::ExportPortablePackage {
                    destination: absolute_file(file)?,
                },
            ),
            Self::LibraryImport { file } => mutate(
                generation,
                LibraryMutation::ImportPortablePackage {
                    file: absolute_file(file)?,
                },
            ),
            Self::InstallPreview { path } => command(LibraryCommand::PreviewInstall {
                generation,
                source: InstallSource::Folder { path },
                project_id: None,
            }),
            Self::SourcePropose {
                url,
                reference,
                path,
            } => EngineRequest::ContextMutation(Box::new(ContextMutation::ProposeSource {
                source: domain::upstream::ProposedSource::parse(
                    &url,
                    reference.as_deref(),
                    path.as_deref(),
                )
                .map_err(|error| usage(format!("invalid {}: {}", error.field, error.message)))?,
            })),
            Self::SourceList { limit } => command(LibraryCommand::ReadUpstream {
                generation,
                query: engine::upstream::UpstreamQuery::Sources {
                    limit: page_limit(limit)?,
                    offset: 0,
                },
            }),
            Self::SourcePreview {
                url,
                reference,
                path,
            } => EngineRequest::Source(SourceRequest::Preview(
                domain::upstream::ProposedSource::parse(
                    &url,
                    reference.as_deref(),
                    path.as_deref(),
                )
                .map_err(|error| usage(format!("invalid {}: {}", error.field, error.message)))?,
            )),
            Self::EvalPlan(fields) => eval(EvalRequest::Plan(fields.check()?)),
            Self::EvalStart(fields) => eval(EvalRequest::Start(fields.check()?)),
            Self::EvalStatus {
                run_id,
                wait_seconds,
                after,
            } => eval(EvalRequest::Status {
                run_id: crate::evals::run_id(run_id)?,
                wait_seconds: crate::evals::wait_seconds(wait_seconds)?,
                after,
            }),
            Self::EvalCancel { run_id } => eval(EvalRequest::Cancel {
                run_id: crate::evals::run_id(run_id)?,
            }),
            Self::EvalResults {
                run_id,
                skill,
                detailed,
            } => eval(EvalRequest::Results {
                of: match (run_id, skill) {
                    (Some(run_id), None) => ResultsOf::Run(crate::evals::run_id(run_id)?),
                    (None, Some(skill)) => ResultsOf::Skill(crate::evals::skill(skill)?),
                    _ => return Err(usage("name either run_id or skill")),
                },
                detailed,
            }),
            Self::EvalTrial {
                run_id,
                trial_id,
                offset,
            } => eval(EvalRequest::Trial {
                run_id: crate::evals::run_id(run_id)?,
                trial_id,
                offset,
            }),
            Self::EvalSuiteGet { skill } => eval(EvalRequest::SuiteGet {
                skill: crate::evals::skill(skill)?,
            }),
            Self::EvalSuiteSave {
                skill,
                if_match,
                cases,
                remove,
            } => eval(EvalRequest::SuiteSave {
                skill: crate::evals::skill(skill)?,
                if_match: RevisionId::try_new(if_match).map_err(invalid("if_match"))?,
                cases,
                remove: remove
                    .into_iter()
                    .map(|case| {
                        domain::eval_suite::CaseId::try_new(case).map_err(invalid("remove"))
                    })
                    .collect::<Result<_, _>>()?,
            }),
            Self::EvalCasesDraft { skill } => eval(EvalRequest::CasesDraft {
                skill: crate::evals::skill(skill)?,
            }),
            Self::SourceCheck { source } => EngineRequest::Source(SourceRequest::Check(
                domain::identifiers::UpstreamSourceId::try_new(source)
                    .map_err(invalid("source"))?,
            )),
            Self::SourceStatus { source } => command(LibraryCommand::ReadUpstream {
                generation,
                query: engine::upstream::UpstreamQuery::Source {
                    source_id: domain::identifiers::UpstreamSourceId::try_new(source)
                        .map_err(invalid("source"))?,
                },
            }),
            Self::FileApprove { resource_id, files } => mutate(
                generation,
                LibraryMutation::ApproveFiles {
                    resource_id: domain::identifiers::ResourceId::try_new(resource_id)
                        .map_err(|error| ErrorBody::new(ErrorCode::Usage, error.message))?,
                    approvals: files,
                    request_id: None,
                },
            ),
        })
    }
}

impl ResolvedAction {
    /// Whether this is an update that leaves a field out, so the host must read the stored
    /// Resource to keep it.
    #[must_use]
    pub const fn keeps_stored_fields(&self) -> bool {
        match self {
            Self::Update {
                name,
                description,
                content,
                tags,
                ..
            } => name.is_none() || description.is_none() || content.is_none() || tags.is_none(),
            _ => false,
        }
    }

    /// Fills the fields an update leaves out from `current`, the stored Resource.
    #[must_use]
    pub fn with_stored_fields(self, current: &Resource) -> Self {
        match self {
            Self::Update {
                name,
                description,
                content,
                tags,
                precondition,
                publish,
            } => Self::Update {
                name: name.or_else(|| Some(current.name.clone())),
                description: description.or_else(|| Some(current.description.clone())),
                content: content.or_else(|| Some(current.entrypoint_content.clone())),
                tags: tags.or_else(|| Some(current.tags.clone())),
                precondition,
                publish,
            },
            other => other,
        }
    }

    /// Builds the command for the resolved Resource and the follow-up for its result.
    ///
    /// # Errors
    ///
    /// Returns a `usage` error when the proposal cannot form a valid draft, and `internal` when an
    /// install target was never resolved.
    #[allow(clippy::too_many_lines)] // One arm per action; the mapping reads best in one match.
    pub fn into_command(
        self,
        resolved: &ResolvedResource,
        generation: Generation,
    ) -> Result<(LibraryCommand, FollowUp), ErrorBody> {
        let resource_id = resolved.resource_id.clone();
        Ok(match self {
            Self::Get => (
                LibraryCommand::ReadResource {
                    generation,
                    resource_id,
                },
                FollowUp::Report,
            ),
            Self::Update {
                name: Some(name),
                description: Some(description),
                content: Some(content),
                tags: Some(tags),
                precondition,
                publish,
            } => {
                let input = UpdateResourceInput {
                    id: resource_id,
                    name,
                    description,
                    content,
                    tags,
                    invocation_policy: InvocationPolicy::default(),
                };
                let precondition = precondition.unwrap_or_else(|| resolved.precondition());
                (
                    LibraryCommand::Mutate {
                        generation,
                        mutation: if publish {
                            LibraryMutation::UpdateResource {
                                input,
                                precondition,
                            }
                        } else {
                            LibraryMutation::SaveAttempt {
                                input,
                                precondition,
                            }
                        },
                    },
                    FollowUp::Report,
                )
            }
            Self::Publish {
                revision_id,
                precondition,
            } => (
                LibraryCommand::Mutate {
                    generation,
                    mutation: LibraryMutation::PublishAttempt {
                        resource_id,
                        revision_id,
                        precondition,
                    },
                },
                FollowUp::Report,
            ),
            Self::History {
                include_unpublished,
                limit,
            } => (
                LibraryCommand::ReadResourceRevisions {
                    generation,
                    resource_id,
                    limit,
                    include_unpublished,
                },
                FollowUp::Report,
            ),
            Self::Update { .. } => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    "an update's omitted fields were never read from the stored Resource",
                ));
            }
            Self::PlanDeletion { precondition, then } => (
                LibraryCommand::PrepareResourceDeletion {
                    generation,
                    resource_id,
                    precondition: precondition.unwrap_or_else(|| resolved.precondition()),
                },
                then,
            ),
            // A command turns one Resource off or on.
            Self::TurnOff => (
                LibraryCommand::Mutate {
                    generation,
                    mutation: LibraryMutation::TurnOff {
                        resource_ids: vec![resource_id],
                    },
                },
                FollowUp::Report,
            ),
            Self::TurnOn => (
                LibraryCommand::Mutate {
                    generation,
                    mutation: LibraryMutation::TurnOn {
                        resource_ids: vec![resource_id],
                    },
                },
                FollowUp::Report,
            ),
            Self::ListProposals { limit } => (
                LibraryCommand::ReadResourceDrafts {
                    generation,
                    resource_id: Some(resource_id),
                    limit: limit.clamp(1, MAX_RESOURCE_DRAFT_PAGE_SIZE),
                },
                FollowUp::Report,
            ),
            Self::PlanInstall {
                target,
                precondition,
                then,
            } => {
                let (target_id, expected_target_root) = target.resolved()?;
                let precondition = precondition.unwrap_or_else(|| resolved.precondition());
                (
                    LibraryCommand::PrepareInstallPlan {
                        generation,
                        resource_id,
                        target_id,
                        expected_target_root,
                        precondition,
                        targets: None,
                    },
                    then,
                )
            }
        })
    }
}

impl FollowUp {
    /// Returns the command that applies `result`, or `None` when the plan is only reported.
    ///
    /// # Errors
    ///
    /// Returns a `usage` error when an uninstall names no single artifact of the plan, and an
    /// `internal` error when the result is not the plan this follow-up expects.
    pub fn into_command(
        self,
        result: &CommandResult,
        generation: Generation,
    ) -> Result<Option<LibraryCommand>, ErrorBody> {
        let mutation = match (self, result) {
            (Self::Report, _) => return Ok(None),
            (Self::ApplyInstall, CommandResult::TargetInstallPlan { plan, .. }) => {
                LibraryMutation::Install {
                    plan: Box::new(plan.plan.clone()),
                }
            }
            (Self::DeleteResource, CommandResult::ResourceDeletionPlan { plan, .. }) => {
                LibraryMutation::DeleteResource {
                    plan: Box::new(plan.clone()),
                }
            }
            (
                Self::RemoveAvailability { artifact_id },
                CommandResult::ResourceDeletionPlan { plan, .. },
            ) => {
                let installed = plan
                    .artifacts
                    .iter()
                    .map(|artifact| artifact.artifact_id.as_str())
                    .collect::<Vec<_>>();
                let chosen = match (artifact_id.as_deref(), installed.as_slice()) {
                    (Some(chosen), _) => chosen,
                    (None, [only]) => only,
                    (None, _) => {
                        return Err(usage(format!(
                            "uninstall needs artifact_id; candidates: {}",
                            installed.join(", ")
                        )));
                    }
                };
                let removal = plan.availability_removal(chosen).ok_or_else(|| {
                    ErrorBody::new(
                        ErrorCode::NotFound,
                        format!("artifact {chosen:?} is not part of this Resource's plan"),
                    )
                })?;
                LibraryMutation::RemoveAvailability {
                    plan: Box::new(removal),
                }
            }
            (_, _) => {
                return Err(ErrorBody::new(
                    ErrorCode::Internal,
                    "the engine returned a result this follow-up cannot apply",
                ));
            }
        };
        Ok(Some(LibraryCommand::Mutate {
            generation,
            mutation,
        }))
    }
}
