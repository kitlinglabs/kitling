//! Indexed library metadata backed by `SQLite`.

use super::LibraryError;
use domain::{
    identifiers::{ResourceId, ResourceSlug, RevisionId},
    library::Project,
    lineage::portable_source_path,
    resource::{NativeSourceRef, Scope},
    revision::{ResourceRevision, RevisionOrigin},
};
use engine::{
    insights::{activity::ActivityWindow, resource_ordering::ResourceSort},
    queries::ResourcePageRequest,
    read_models::ProjectSummary,
    recovery::RecoveryOperationSummary,
};
use rusqlite::Connection;
use std::collections::HashMap;
use std::path::PathBuf;

mod activity;
mod activity_ledger;
mod agent_eval_spend;
pub mod agent_lookup;
mod attempts;
mod authority;
mod authority_metadata;
mod content_proposals;
mod context_documents;
mod context_save;
mod delivery_exclusions;
mod drafts;
pub mod evals;
pub mod file_approvals;
mod file_repair;
pub(crate) mod file_verification;
mod followed_marketplaces;
pub mod harness_plugin_adoptions;
mod index_validation;
mod installation_history;
mod installations;
mod migrations;
mod native_sources;
mod open;
mod operations;
pub(crate) mod portable_history;
mod project_trust;
mod projects;
mod prompt_context;
mod publications;
mod read_model;
mod resource_authority;
mod resource_index;
mod resource_off;
pub mod retention;
mod revisions;
mod saved_copies;
mod schema;
pub use schema::DATABASE_SCHEMA_VERSION;
mod tags;
mod targets;
pub(crate) mod timestamps;
pub mod upstream_sources;
pub(crate) mod usage_evidence;

#[cfg(test)]
use prompt_context::encode_content_format;

const DATABASE_FILE: &str = "workspace.db";
const REVISIONS_DIR: &str = "revisions";
const REVISION_FILES_DIR: &str = "files";
const AUTHORITY_OPERATION_KEY: &str = "authority_operation";
const DEVICE_ID_KEY: &str = "device_id";
const LIBRARY_UUID_KEY: &str = "library_uuid";
/// This device's Harness home directory, recorded by the backend that resolves native sources.
/// Like the device identity it is machine-local and never part of portable Library data.
const HARNESS_HOME_KEY: &str = "harness_home";
const ACTIVITY_HISTORY_START_KEY: &str = "activity_history_start_ms";
/// Actor recorded for an operation whose caller does not name one.
pub(crate) const DEFAULT_OPERATION_ACTOR: &str = "app";
const MAX_PAGE_SIZE: usize = 512;
const MAX_OPERATION_RECORDS: usize = 1_024;
const MAX_RECOVERY_SUMMARIES: usize = 32;
/// How many names of Resources needing attention the status carries, for a notification that
/// names them ("pdf, xlsx and 3 more need a fix").
pub const MAX_ATTENTION_NAMES: usize = 2;
const MAX_RESOURCE_PAYLOAD_BYTES: usize = 1024 * 1024;
const MAX_GLOBAL_INSTRUCTION_ENTRIES: usize = 64;
/// How many installation history entries are kept; older ones are dropped. An availability
/// removal's entry is its evidence for recovery, so a run of removals publishes fewer than this
/// at once.
pub const MAX_HISTORY_ROWS: usize = 100;
const MAX_ACTIVITY_STRING_BYTES: usize = 512;
const MAX_ACTIVITY_CURSOR_BYTES: usize = 256 * 1024;
const MAX_ACTIVITY_FILE_SCANS: usize = 4_096;
const MAX_ACTIVITY_FILE_PATH_BYTES: usize = 4_096;
const MAX_CONTEXT_QUERY_BYTES: usize = 512;
const MAX_PROMPT_QUERY_BYTES: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct PreparedRevisionPublication {
    changes: Vec<PreparedRevisionChange>,
    /// Upstream source rows written in the same transaction as the authority.
    upstream: Vec<upstream_sources::UpstreamRowsChange>,
    /// History read from a Library file, inserted as it is (Import Library).
    imported: Option<portable_history::ImportedHistory>,
    /// `workspace_meta` rows inserted with the authority (an idempotent create's key), so they
    /// commit with it or not at all; a key already there is kept.
    meta: Vec<(String, String)>,
}

impl PreparedRevisionPublication {
    /// Writes `change` in the publication's transaction, so the source rows commit with the
    /// canonical bytes, baselines, and revisions or not at all.
    pub(crate) fn with_upstream(
        mut self,
        changes: Vec<upstream_sources::UpstreamRowsChange>,
    ) -> Self {
        self.upstream = changes;
        self
    }

    /// Inserts the `workspace_meta` rows `meta` in the publication's transaction.
    pub(crate) fn with_meta(mut self, meta: Vec<(String, String)>) -> Self {
        self.meta = meta;
        self
    }
}

#[derive(Clone, Debug)]
struct PreparedRevisionChange {
    expected_head: Option<RevisionId>,
    /// The sealed revision, carrying the display-only origin it is recorded with.
    revision: ResourceRevision,
    /// Whether the revision is already stored as an unpublished attempt, which publishing
    /// selects as the head instead of appending.
    existing: bool,
}

/// Display origins for the revisions one publication appends.
///
/// Origins never change revision identity. A Resource without an entry falls back to the
/// origin given for every Resource, if any.
#[derive(Clone, Debug, Default)]
pub(crate) struct RevisionOrigins {
    every: Option<RevisionOrigin>,
    /// Resources adopted from a native source. Their origin path is made portable only when
    /// the revision is prepared, where the Harness home and Project roots are known. `true`
    /// when the source is Kitling's own copy edited in its harness (`EditedInHarness`).
    adopted: HashMap<String, (NativeSourceRef, bool)>,
    /// Resources whose revision has its own origin, such as members of one upstream resolve.
    each: HashMap<String, RevisionOrigin>,
}

impl RevisionOrigins {
    /// Records `origin` on every revision the publication appends.
    pub(crate) fn every(origin: RevisionOrigin) -> Self {
        Self {
            every: Some(origin),
            ..Self::default()
        }
    }

    /// Records `origin` on one Resource's revision.
    pub(crate) fn insert(&mut self, resource_id: impl Into<String>, origin: RevisionOrigin) {
        self.each.insert(resource_id.into(), origin);
    }

    /// Records that one Resource's revision was adopted from `source`. The origin keeps the
    /// source's real path in its portable form, never the machine path itself.
    pub(crate) fn insert_adopted(
        &mut self,
        resource_id: impl Into<String>,
        source: &NativeSourceRef,
    ) {
        self.adopted
            .insert(resource_id.into(), (source.clone(), false));
    }

    /// Records that one Resource's revision is Kitling's copy at `source`, edited in its
    /// harness: "Edited in <harness>", with the copy's path in its portable form.
    pub(crate) fn insert_edited_in_harness(
        &mut self,
        resource_id: impl Into<String>,
        source: &NativeSourceRef,
    ) {
        self.adopted
            .insert(resource_id.into(), (source.clone(), true));
    }

    fn for_resource(&self, resource_id: &str, paths: &PortablePaths) -> Option<RevisionOrigin> {
        if let Some(origin) = self.each.get(resource_id) {
            return Some(origin.clone());
        }
        self.adopted.get(resource_id).map_or_else(
            || self.every.clone(),
            |(source, edited)| {
                let path = paths.source_path(
                    &source.real_path,
                    source.scope,
                    source.project_id.as_deref(),
                );
                Some(if *edited {
                    RevisionOrigin::EditedInHarness {
                        harness: source.harness,
                        path,
                    }
                } else {
                    RevisionOrigin::AdoptedFromSource { path }
                })
            },
        )
    }
}

/// The machine roots native paths are made portable against: this device's Harness home and
/// the Library's Project roots.
#[derive(Clone, Debug, Default)]
pub(crate) struct PortablePaths {
    home_dir: Option<PathBuf>,
    project_roots: HashMap<String, PathBuf>,
}

impl PortablePaths {
    fn new(home_dir: Option<PathBuf>, projects: &[Project]) -> Self {
        Self {
            home_dir,
            project_roots: projects
                .iter()
                .map(|project| (project.id.clone(), PathBuf::from(&project.path)))
                .collect(),
        }
    }

    /// The portable form of one native path; see [`portable_source_path`].
    fn source_path(&self, native_path: &str, scope: Scope, project_id: Option<&str>) -> String {
        portable_source_path(
            native_path,
            scope,
            project_id
                .and_then(|id| self.project_roots.get(id))
                .map(PathBuf::as_path),
            self.home_dir.as_deref(),
        )
    }
}

// An Instruction is global when its placement is `user` or any user-scoped native source is not
// missing: placement is the durable hint, while an active user-scoped source is live evidence of
// global delivery, so older metadata cannot hide a user instruction. `resource_filters` rewrites
// the `resources.` alias for its own table alias.
const GLOBAL_INSTRUCTION_SQL_RESOURCES: &str = "(
    COALESCE(resources.instruction_placement, 'projectRoot') = 'user'
    OR EXISTS (
        SELECT 1 FROM native_sources AS source
        WHERE source.resource_id = resources.id
          AND source.scope = 'user'
          AND source.status != 'missing'
    )
)";
const MAX_ACTIVITY_EVENTS: usize = 16_384;
const MAX_ACTIVITY_DAY_BUCKETS: usize = 366;

/// Durable states for an operation that may span `SQLite` and native filesystem writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationLedgerState {
    /// The operation has been admitted but has not started applying changes.
    Planned,
    /// The operation is applying a staged or canonical change.
    Applying,
    /// The target or canonical bytes were changed, but metadata completion is not proven.
    TargetWritten,
    /// The operation's receipt or metadata publication was recorded.
    ReceiptRecorded,
    /// The operation completed and its durable record is closed.
    Complete,
    /// The operation failed before a successful completion was recorded.
    Failed,
    /// The operation was cancelled before its commit section completed.
    Cancelled,
    /// The operation was interrupted and requires an idempotent recovery review.
    RecoveryRequired,
}

impl OperationLedgerState {
    /// Returns the stable persisted ledger value.
    #[must_use]
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Applying => "applying",
            Self::TargetWritten => "target-written",
            Self::ReceiptRecorded => "receipt-recorded",
            Self::Complete => "complete",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::RecoveryRequired => "recovery-required",
        }
    }

    const fn as_wire(self) -> &'static str {
        self.wire_name()
    }

    fn from_wire(value: &str) -> Option<Self> {
        match value {
            "planned" => Some(Self::Planned),
            "applying" => Some(Self::Applying),
            "target-written" => Some(Self::TargetWritten),
            "receipt-recorded" => Some(Self::ReceiptRecorded),
            "complete" => Some(Self::Complete),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "recovery-required" => Some(Self::RecoveryRequired),
            _ => None,
        }
    }
}

/// A durable operation record retained by the local library store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationRecord {
    /// Stable operation identity generated by the engine for one process attempt.
    pub operation_id: String,
    /// Stable operation kind, such as `mutation`.
    pub kind: String,
    /// Read-model generation observed when the operation started.
    pub generation: u64,
    /// Current durable lifecycle state.
    pub state: OperationLedgerState,
    /// Bounded JSON metadata describing the operation inputs and recovery context.
    pub details_json: String,
    /// Last durable error or recovery explanation, when present.
    pub error: Option<String>,
    /// Creation timestamp in RFC 3339 form.
    pub created_at: String,
    /// Last transition timestamp in RFC 3339 form.
    pub updated_at: String,
    /// Who started the operation: `app`, `cli:<name>`, or `agent:<name>`.
    pub actor: String,
}

/// A bounded metadata page returned by the indexed library store.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryResourcePage {
    /// Number of resources matching the query across all pages.
    pub total_count: usize,
    /// Counts by kind across the complete indexed library.
    pub kind_counts: [usize; 4],
    /// Non-zero counts per built-in harness in the workspace scope, independent of filters.
    pub harness_counts: Vec<(domain::harness::HarnessId, usize)>,
    /// Resource list entries for this page. Activity coverage status is left for the caller.
    pub entries: Vec<engine::read_models::ResourceListEntry>,
}

/// One UTC-day aggregate for a Resource activity detail view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceActivityDay {
    /// Start of the UTC day in epoch milliseconds.
    pub day_start_ms: i64,
    /// Number of loads observed during the day.
    pub load_count: u64,
    /// Sum of sampled instruction tokens during the day.
    pub instruction_tokens: u64,
}

/// One bounded, idempotently persisted local activity observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceActivityEvent {
    /// Stable event identity supplied by the harness observer.
    pub event_key: String,
    /// Owning Resource identity.
    pub resource_id: String,
    /// Harness that supplied the observation.
    pub harness: String,
    /// Adapter-owned evidence source within the harness.
    pub source_id: String,
    /// Optional harness scope, such as a project or account.
    pub scope: Option<String>,
    /// Observation timestamp in Unix milliseconds.
    pub observed_at_ms: i64,
    /// Resource revision digest observed by the harness, when known.
    pub bundle_digest: Option<String>,
    /// Bounded evidence classification, kept opaque to storage.
    pub confidence: String,
    /// Bounded observer method, kept opaque to storage.
    pub detection_method: String,
    /// Estimated rendered instruction tokens, when available.
    pub instruction_tokens: Option<u64>,
    /// Tokenizer profile used for the estimate, when available.
    pub tokenizer_profile: Option<String>,
    /// Renderer/observer contract version used for the estimate.
    pub adapter_contract_version: Option<u32>,
}

/// One top-level harness session, recorded once by its key. Metadata only: the key is a digest
/// of the source identity and the transcript's relative path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSessionRecord {
    /// Lowercase hex SHA-256 session key supplied by the harness observer.
    pub session_key: String,
    /// Harness that ran the session.
    pub harness: String,
    /// Adapter-owned evidence source within the harness.
    pub source_id: String,
    /// Timestamp of the session's first record in Unix milliseconds.
    pub started_at_ms: i64,
}

/// One Resource a recorded session offered, kept once per pair. Metadata only: the key is the
/// session's digest ([`UsageSessionRecord::session_key`]).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSessionOfferRecord {
    /// Lowercase hex SHA-256 key of the offering session.
    pub session_key: String,
    /// The Resource the session offered.
    pub resource_id: String,
}

/// A cached rendered token footprint for one Resource revision and harness scope.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceTokenFootprint {
    /// Owning Resource identity.
    pub resource_id: String,
    /// Canonical bundle digest used to render the footprint.
    pub bundle_digest: String,
    /// Harness used to render the Resource.
    pub harness: String,
    /// Harness scope used to render the Resource.
    pub scope: String,
    /// Stable, full Target identity used for rendering. This includes the Target id, harness,
    /// scope, label, and resource-kind-specific install root rather than only a display scope.
    pub target_identity: String,
    /// Exact Target-relative primary file path selected by the renderer.
    pub primary_relative_path: String,
    /// Tokenizer profile used for the estimate.
    pub tokenizer_profile: String,
    /// Renderer/adapter contract version used for the estimate.
    pub adapter_contract_version: u32,
    /// Tokens in the primary instruction/entrypoint file.
    pub instruction_tokens: u64,
    /// Tokens in supporting readable files.
    pub supporting_text_tokens: u64,
    /// Tokens across all readable rendered files.
    pub full_text_tokens: u64,
    /// Number of files excluded from readable-token counting.
    pub excluded_file_count: u32,
    /// Computation timestamp in Unix milliseconds.
    pub computed_at_ms: i64,
    /// Tokens the harness loads every session for this Resource (idle cost): a Skill's, Agent's
    /// or Command's rendered name and description, or an Instruction's whole file. `None` when
    /// unknown, never a stand-in zero.
    pub listing_tokens: Option<u64>,
    /// Characters of the same listing, for a harness's listing budget. `None` when unknown.
    pub listing_chars: Option<u64>,
}

pub enum OptimisticUpdate<T> {
    Updated(T),
    Conflict(T),
}

/// Result of a delete guarded by an optimistic precondition.
pub enum OptimisticDelete<T> {
    /// The entity matched the precondition and was deleted.
    Deleted,
    /// The entity changed; nothing was deleted. Carries its current state.
    Conflict(T),
}

/// Incremental cursor for a harness activity observer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityObserverCursor {
    /// Harness whose source is being scanned.
    pub harness: String,
    /// Exact adapter-owned source being scanned.
    pub source_id: String,
    /// Version of the observer cursor format.
    pub observer_version: u32,
    /// Opaque bounded cursor owned by the adapter.
    pub cursor_json: String,
    /// First timestamp from which the observer claims coverage.
    pub observing_since_ms: i64,
    /// Last completed scan timestamp.
    pub last_scan_at_ms: Option<i64>,
    /// Adapter-owned status string.
    pub status: String,
}

/// Bounded metadata for one source-local evidence file scan.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityObserverFileScan {
    /// Harness owning the evidence source.
    pub harness: String,
    /// Adapter-owned source identity.
    pub source_id: String,
    /// Root-relative evidence file path.
    pub relative_path: String,
    /// Last safe JSONL byte offset.
    pub offset: u64,
    /// Native device identity.
    pub device: u64,
    /// Native inode identity.
    pub inode: u64,
    /// Timestamp when this file was scanned completely.
    pub last_scanned_at_ms: i64,
}

/// The Resources an automatic Harness delivery is queued or running for.
///
/// Their `Outdated` copies are about to be brought to the new version, so they do not need the
/// person's attention until that delivery has finished; one still not in sync then does.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum AwaitedDelivery {
    /// No automatic delivery is queued or running, or automatic work is paused.
    #[default]
    Nothing,
    /// Deliveries cover these Resources, sorted and each once.
    Resources(std::sync::Arc<[ResourceId]>),
    /// A delivery covers every Resource: a whole-Library pass or one for a Harness.
    Everything,
}

/// What needs the person's attention, as the status counts it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryAttention {
    /// Installation records needing attention plus interrupted changes waiting for review.
    pub count: usize,
    /// The names of the first [`MAX_ATTENTION_NAMES`] Resources needing attention, by name.
    pub names: Vec<String>,
    /// How many Resources need attention (a Resource with several such records counts once).
    pub resource_count: usize,
    /// `Outdated` copies left out of `count` because an [`AwaitedDelivery`] covers them.
    pub awaiting_delivery_count: usize,
}

/// Compact persisted counts used by the engine status read model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryReadModel {
    /// Number of resources the Library lists: every indexed resource but global instructions.
    pub resource_count: usize,
    /// Number of installed targets that are not marked `not-installed`.
    pub installed_target_count: usize,
    /// Number of source and installation records requiring attention.
    pub attention_count: usize,
    /// The names of the first [`MAX_ATTENTION_NAMES`] Resources needing attention, by name.
    pub attention_names: Vec<String>,
    /// How many Resources need attention (a Resource with several such records counts once).
    pub attention_resource_count: usize,
    /// `Outdated` copies left out of `attention_count` because an [`AwaitedDelivery`] covers
    /// them.
    pub awaiting_delivery_count: usize,
    /// Bounded registered project catalogue with current local-folder availability.
    pub projects: Vec<ProjectSummary>,
    /// Global user instructions shown above the paginated resource list.
    pub global_instructions: Vec<engine::read_models::GlobalInstructionEntry>,
    /// Bounded durable operations that require explicit recovery review.
    pub recovery_operations: Vec<RecoveryOperationSummary>,
    /// Bounded durable operations that started and have not finished, newest first.
    pub running_operations: Vec<engine::read_models::RunningOperationSummary>,
    /// The tags listed Resources carry, by name ([`LibraryStore::tag_summaries`]).
    pub tags: Vec<engine::read_models::TagSummary>,
    /// How many listed Resources carry no tag.
    pub untagged_count: usize,
    /// Pending count for the one-time automatic-sync notice (D1).
    pub auto_sync_notice_count: u64,
}

/// `SQLite` metadata/index state for one local library.
#[derive(Debug)]
pub struct LibraryStore {
    data_root: PathBuf,
    connection: Connection,
    page_cache: resource_index::PageCache,
}

impl LibraryStore {
    fn from_connection(data_root: PathBuf, connection: Connection) -> Self {
        Self {
            data_root,
            connection,
            page_cache: resource_index::PageCache::default(),
        }
    }
}

/// Converts an unsigned count or position to a `SQLite` integer, rejecting values that do not fit.
///
/// Persisted integers must never be silently saturated: a clamped offset or identity would be
/// indistinguishable from a real one.
fn sqlite_integer<T>(value: T, field: &str) -> Result<i64, LibraryError>
where
    T: Copy + std::fmt::Display + TryInto<i64>,
{
    value.try_into().map_err(|_| {
        LibraryError::Invalid(format!("{field} {value} exceeds the SQLite integer range"))
    })
}

fn usize_from_i64(value: i64, context: &str) -> Result<usize, LibraryError> {
    usize::try_from(value)
        .map_err(|_| LibraryError::Invalid(format!("{context} is outside the usize range")))
}

fn usize_from_i64_sql(value: i64, column: usize) -> rusqlite::Result<usize> {
    usize::try_from(value).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Integer,
            format!("integer {value} is outside the usize range").into(),
        )
    })
}

fn u64_from_i64_sql(value: i64, column: usize) -> rusqlite::Result<u64> {
    u64::try_from(value).map_err(|_| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Integer,
            format!("integer {value} is outside the u64 range").into(),
        )
    })
}

fn fts_query(value: &str) -> Option<String> {
    let terms = value
        .split_whitespace()
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .collect::<Vec<_>>();
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

/// `base`, or `base` with the first numeric suffix (`-2`, `-3`, ...) that `taken` does not reject.
/// Each candidate trims `base` so the whole slug fits [`ResourceSlug::MAX_BYTES`].
fn free_slug(
    base: &str,
    mut taken: impl FnMut(&str) -> Result<bool, LibraryError>,
) -> Result<String, LibraryError> {
    let suffixes =
        std::iter::once(String::new()).chain((2_u32..=u32::MAX).map(|suffix| format!("-{suffix}")));
    for suffix in suffixes {
        let mut end = ResourceSlug::MAX_BYTES
            .saturating_sub(suffix.len())
            .min(base.len());
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        let slug = format!("{}{suffix}", base[..end].trim_end_matches('-'));
        if !taken(&slug)? {
            return Ok(slug);
        }
    }
    Err(LibraryError::Invalid(format!(
        "no free slug is left for {base}"
    )))
}

/// Which Resources a project lens adds to the user-level ones.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ProjectLens {
    /// User-level Resources plus those connected to the project.
    WithUserLevel,
    /// Only Resources connected to the project that are not user-level.
    Only,
}

impl ProjectLens {
    const fn of(scope: &engine::queries::ResourceScope) -> Self {
        match scope {
            engine::queries::ResourceScope::ProjectOnly(_) => Self::Only,
            engine::queries::ResourceScope::User | engine::queries::ResourceScope::Project(_) => {
                Self::WithUserLevel
            }
        }
    }
}

fn resource_project_scope_filter(
    resource_alias: &str,
    project_parameter: &str,
    lens: ProjectLens,
) -> String {
    let user_level = format!(
        r"(NOT EXISTS (
             SELECT 1
             FROM project_resources AS owned_resource
             WHERE owned_resource.resource_id = {resource_alias}.id
         ) AND (
             NOT EXISTS (
                 SELECT 1
                 FROM native_sources AS project_source
                 WHERE project_source.resource_id = {resource_alias}.id
                   AND project_source.status != 'missing'
                   AND project_source.scope = 'project'
             ) OR EXISTS (
                 SELECT 1
                 FROM native_sources AS user_source
                 WHERE user_source.resource_id = {resource_alias}.id
                   AND user_source.status != 'missing'
                   AND user_source.scope = 'user'
             )
         ))"
    );
    // The project lens keeps user-level Resources; the project-only lens leaves them out.
    let user_level_choice = match lens {
        ProjectLens::WithUserLevel => format!("{user_level} OR"),
        ProjectLens::Only => format!("NOT {user_level} AND ("),
    };
    let close = match lens {
        ProjectLens::WithUserLevel => "",
        ProjectLens::Only => ")",
    };
    format!(
        r"(({project_parameter} IS NULL AND {user_level}) OR (
         {project_parameter} IS NOT NULL AND (
         EXISTS (
             SELECT 1
             FROM projects AS selected_project
             WHERE selected_project.id = {project_parameter}
         ) AND (
         {user_level_choice} EXISTS (
             SELECT 1
             FROM project_resources AS membership
             WHERE membership.project_id = {project_parameter}
               AND membership.resource_id = {resource_alias}.id
         ) OR EXISTS (
             SELECT 1
             FROM native_sources AS source
             WHERE source.resource_id = {resource_alias}.id
               AND source.status != 'missing'
               AND source.scope = 'project'
               AND source.project_id = {project_parameter}
         ) OR EXISTS (
             SELECT 1
             FROM installations AS installation
             JOIN targets AS target ON target.id = installation.target_id
             WHERE installation.resource_id = {resource_alias}.id
               AND installation.status NOT IN ('missing', 'not-installed')
               AND target.scope = 'project'
               AND target.project_id = {project_parameter}
         ){close}))))"
    )
}

const fn sqlite_error(context: &'static str, source: rusqlite::Error) -> LibraryError {
    LibraryError::Sqlite { context, source }
}

/// Maps a failed `COMMIT`. Deferred foreign keys are checked only there, where `SQLite` does not
/// name the row, so a foreign-key failure is reported as the invalid publication it is.
fn commit_error(context: &'static str, source: rusqlite::Error) -> LibraryError {
    match &source {
        rusqlite::Error::SqliteFailure(error, _)
            if error.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY =>
        {
            LibraryError::Invalid(format!(
                "{context}: an installation receipt references a missing Resource or Target, \
                 or a native source references a missing Project"
            ))
        }
        _ => sqlite_error(context, source),
    }
}

/// Set once the person decided on the copies an older Kitling made by mistake (`<slug>-<n>`
/// folders), so that review runs once per Library.
const NUMBERED_COPIES_REVIEWED_KEY: &str = "numbered_copies_reviewed";

impl LibraryStore {
    /// Whether the person already decided on the copies an older Kitling made by mistake.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the marker cannot be read.
    pub fn numbered_copies_reviewed(&self) -> Result<bool, LibraryError> {
        meta_get(&self.connection, NUMBERED_COPIES_REVIEWED_KEY)
            .map(|value| value.is_some())
            .map_err(|source| sqlite_error("read the numbered copies review", source))
    }

    /// Records that the person decided on those copies.
    ///
    /// # Errors
    ///
    /// Returns a storage error when the marker cannot be written.
    pub fn record_numbered_copies_reviewed(&self) -> Result<(), LibraryError> {
        meta_set(&self.connection, NUMBERED_COPIES_REVIEWED_KEY, "1")
            .map_err(|source| sqlite_error("record the numbered copies review", source))
    }
}

/// Reads one `workspace_meta` value through the connection's statement cache.
fn meta_get(connection: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    connection
        .prepare_cached("SELECT value FROM workspace_meta WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()
}

/// Inserts or replaces one `workspace_meta` value through the connection's statement cache.
fn meta_set(connection: &Connection, key: &str, value: &str) -> rusqlite::Result<()> {
    connection
        .prepare_cached(
            "INSERT INTO workspace_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )?
        .execute([key, value])
        .map(|_| ())
}

#[cfg(test)]
mod tests;
