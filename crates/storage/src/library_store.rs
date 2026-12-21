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
mod delivery_in_sync;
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
pub(crate) const DEFAULT_OPERATION_ACTOR: &str = "app";
const MAX_PAGE_SIZE: usize = 512;
const MAX_OPERATION_RECORDS: usize = 1_024;
const MAX_RECOVERY_SUMMARIES: usize = 32;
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
const MAX_CONTEXT_QUERY_BYTES: usize = 512;
const MAX_PROMPT_QUERY_BYTES: usize = 512;

#[derive(Clone, Debug)]
pub(crate) struct PreparedRevisionPublication {
    changes: Vec<PreparedRevisionChange>,
    upstream: Vec<upstream_sources::UpstreamRowsChange>,
    imported: Option<portable_history::ImportedHistory>,
    /// `workspace_meta` rows inserted with the authority (an idempotent create's key), so they
    /// commit with it or not at all; a key already there is kept.
    meta: Vec<(String, String)>,
}

impl PreparedRevisionPublication {
    pub(crate) fn with_upstream(
        mut self,
        changes: Vec<upstream_sources::UpstreamRowsChange>,
    ) -> Self {
        self.upstream = changes;
        self
    }

    pub(crate) fn with_meta(mut self, meta: Vec<(String, String)>) -> Self {
        self.meta = meta;
        self
    }

    /// A publication that appends no revision: removing Resources changes no other one.
    pub(crate) const fn without_revisions() -> Self {
        Self {
            changes: Vec::new(),
            upstream: Vec::new(),
            imported: None,
            meta: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
struct PreparedRevisionChange {
    expected_head: Option<RevisionId>,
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
    each: HashMap<String, RevisionOrigin>,
}

impl RevisionOrigins {
    pub(crate) fn every(origin: RevisionOrigin) -> Self {
        Self {
            every: Some(origin),
            ..Self::default()
        }
    }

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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationLedgerState {
    Planned,
    Applying,
    TargetWritten,
    ReceiptRecorded,
    /// The operation completed and its durable record is closed.
    Complete,
    Failed,
    Cancelled,
    /// The operation was interrupted and requires an idempotent recovery review.
    RecoveryRequired,
}

impl OperationLedgerState {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationRecord {
    pub operation_id: String,
    pub kind: String,
    pub generation: u64,
    pub state: OperationLedgerState,
    pub details_json: String,
    /// Last durable error or recovery explanation, when present.
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub actor: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryResourcePage {
    pub total_count: usize,
    pub on_count: usize,
    pub off_count: usize,
    pub kind_counts: [usize; 4],
    pub harness_counts: Vec<(domain::harness::HarnessId, usize)>,
    pub tag_counts: Vec<(String, usize)>,
    pub untagged_count: usize,
    pub entries: Vec<engine::read_models::ResourceListEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceActivityDay {
    pub day_start_ms: i64,
    pub load_count: u64,
    pub instruction_tokens: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceTokenFootprint {
    pub resource_id: String,
    pub bundle_digest: String,
    pub harness: String,
    pub scope: String,
    /// Stable, full Target identity used for rendering. This includes the Target id, harness,
    /// scope, label, and resource-kind-specific install root rather than only a display scope.
    pub target_identity: String,
    pub primary_relative_path: String,
    pub tokenizer_profile: String,
    pub adapter_contract_version: u32,
    pub instruction_tokens: u64,
    pub supporting_text_tokens: u64,
    pub full_text_tokens: u64,
    pub excluded_file_count: u32,
    pub computed_at_ms: i64,
    /// Tokens the harness loads every session for this Resource (idle cost): a Skill's, Agent's
    /// or Command's rendered name and description, or an Instruction's whole file. `None` when
    /// unknown, never a stand-in zero.
    pub listing_tokens: Option<u64>,
    pub listing_chars: Option<u64>,
}

pub enum OptimisticUpdate<T> {
    Updated(T),
    Conflict(T),
}

pub enum OptimisticDelete<T> {
    Deleted,
    Conflict(T),
}

/// The Resources an automatic Harness delivery is queued or running for.
///
/// Their `Outdated` copies are about to be brought to the new version, so they do not need the
/// person's attention until that delivery has finished; one still not in sync then does.
#[derive(Clone, Debug, Default, Eq, Hash, PartialEq)]
pub enum AwaitedDelivery {
    #[default]
    Nothing,
    Resources(std::sync::Arc<[ResourceId]>),
    Everything,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryAttention {
    pub count: usize,
    pub names: Vec<String>,
    pub resource_count: usize,
    /// `Outdated` copies left out of `count` because an [`AwaitedDelivery`] covers them.
    pub awaiting_delivery_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryReadModel {
    pub resource_count: usize,
    /// The person's own Skills, Agents and Commands: what Kitling's prefix renames.
    pub own_item_count: usize,
    pub installed_target_count: usize,
    pub attention_count: usize,
    pub attention_names: Vec<String>,
    pub attention_resource_count: usize,
    /// `Outdated` copies left out of `attention_count` because an [`AwaitedDelivery`] covers
    /// them.
    pub awaiting_delivery_count: usize,
    pub projects: Vec<ProjectSummary>,
    pub global_instructions: Vec<engine::read_models::GlobalInstructionEntry>,
    /// Bounded durable operations that require explicit recovery review.
    pub recovery_operations: Vec<RecoveryOperationSummary>,
    /// Bounded durable operations that started and have not finished, newest first.
    pub running_operations: Vec<engine::read_models::RunningOperationSummary>,
    pub tags: Vec<engine::read_models::TagSummary>,
    pub untagged_count: usize,
}

#[derive(Debug)]
pub struct LibraryStore {
    data_root: PathBuf,
    connection: Connection,
    page_cache: resource_index::PageCache,
    /// The last [`Self::waiting_approvals`] answer and the database generation it was read at.
    waiting_approvals_cache:
        std::cell::RefCell<Option<((i64, i64), engine::install_preview::WaitingApprovals)>>,
}

impl LibraryStore {
    fn from_connection(data_root: PathBuf, connection: Connection) -> Self {
        Self {
            data_root,
            connection,
            page_cache: resource_index::PageCache::default(),
            waiting_approvals_cache: std::cell::RefCell::new(None),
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

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ProjectLens {
    WithUserLevel,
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

pub(super) fn stored_harness(harness: &str) -> Result<domain::harness::HarnessId, LibraryError> {
    domain::harness::HarnessId::parse(harness)
        .map_err(|_| LibraryError::Invalid(format!("indexed harness {harness} is invalid")))
}

pub(super) fn stored_scope(scope: &str) -> Result<Scope, LibraryError> {
    Scope::from_wire(scope)
        .ok_or_else(|| LibraryError::Invalid(format!("indexed scope {scope} is invalid")))
}

pub(crate) trait SqliteResultExt<T> {
    fn context(self, context: &'static str) -> Result<T, LibraryError>;
}

impl<T> SqliteResultExt<T> for Result<T, rusqlite::Error> {
    fn context(self, context: &'static str) -> Result<T, LibraryError> {
        self.map_err(|source| sqlite_error(context, source))
    }
}

pub(super) fn query_vec<T>(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
    context: &'static str,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>, LibraryError> {
    connection
        .prepare_cached(sql)
        .and_then(|mut statement| statement.query_map(params, map)?.collect())
        .context(context)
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
    pub fn numbered_copies_reviewed(&self) -> Result<bool, LibraryError> {
        meta_get(&self.connection, NUMBERED_COPIES_REVIEWED_KEY)
            .map(|value| value.is_some())
            .context("read the numbered copies review")
    }

    pub fn record_numbered_copies_reviewed(&self) -> Result<(), LibraryError> {
        meta_set(&self.connection, NUMBERED_COPIES_REVIEWED_KEY, "1")
            .context("record the numbered copies review")
    }
}

/// What the cleanup of Kitling's copies beside a harness's own plugin did, for the one-time
/// notice: the receipts it removed and the edited copies it kept. Nothing is recorded after the
/// notice is dismissed.
const PLUGIN_DUPLICATE_CLEANUP_KEY: &str = "plugin_duplicate_cleanup";

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PluginDuplicateCleanup {
    /// Installation ids of the unedited copies removed.
    pub removed: Vec<String>,
    /// `(installation id, Resource id)` of each edited copy left in place.
    pub kept: Vec<(String, String)>,
    pub dismissed: bool,
}

impl LibraryStore {
    pub fn plugin_duplicate_cleanup(&self) -> Result<PluginDuplicateCleanup, LibraryError> {
        let value = meta_get(&self.connection, PLUGIN_DUPLICATE_CLEANUP_KEY)
            .context("read the plugin duplicate cleanup")?;
        // An unreadable record reads as no cleanup: the notice is informational.
        Ok(value
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default())
    }

    pub fn record_plugin_duplicate_removed(
        &self,
        installation_id: &str,
    ) -> Result<(), LibraryError> {
        self.update_plugin_duplicate_cleanup(|cleanup| {
            if cleanup.removed.iter().any(|id| id == installation_id) {
                return false;
            }
            cleanup.removed.push(installation_id.to_owned());
            true
        })
    }

    pub fn record_plugin_duplicate_kept(
        &self,
        installation_id: &str,
        resource_id: &str,
    ) -> Result<(), LibraryError> {
        self.update_plugin_duplicate_cleanup(|cleanup| {
            if cleanup.kept.iter().any(|(id, _)| id == installation_id) {
                return false;
            }
            cleanup
                .kept
                .push((installation_id.to_owned(), resource_id.to_owned()));
            true
        })
    }

    pub fn dismiss_plugin_duplicate_cleanup(&self) -> Result<(), LibraryError> {
        self.update_plugin_duplicate_cleanup(|cleanup| {
            cleanup.removed.clear();
            cleanup.kept.clear();
            !std::mem::replace(&mut cleanup.dismissed, true)
        })
    }

    fn update_plugin_duplicate_cleanup(
        &self,
        change: impl FnOnce(&mut PluginDuplicateCleanup) -> bool,
    ) -> Result<(), LibraryError> {
        let mut cleanup = self.plugin_duplicate_cleanup()?;
        let was_dismissed = cleanup.dismissed;
        if !change(&mut cleanup) || (was_dismissed && cleanup.dismissed) {
            return Ok(());
        }
        let value = serde_json::to_string(&cleanup).map_err(|error| {
            LibraryError::Invalid(format!(
                "plugin duplicate cleanup is not serializable: {error}"
            ))
        })?;
        meta_set(&self.connection, PLUGIN_DUPLICATE_CLEANUP_KEY, &value)
            .context("record the plugin duplicate cleanup")
    }
}

/// Folders from before Kitling that finishing Setup moved to the Trash, so the Ready screen can
/// show them there and a folder the person puts back is never moved again.
const OLD_FOLDERS_KEY: &str = "old_folders";

#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct OldFolders {
    pub moved: Vec<MovedFolder>,
    /// Folders that could not be moved; they stay as they are until Try again moves them.
    pub failed: Vec<UnmovedFolder>,
    /// Broken links that could not be removed; they stay until Try again removes them.
    #[serde(default)]
    pub failed_links: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct MovedFolder {
    /// Where the folder was, and where it went in the Trash.
    pub path: String,
    pub trashed: String,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct UnmovedFolder {
    pub resource_id: String,
    pub path: String,
}

impl LibraryStore {
    pub fn old_folders(&self) -> Result<OldFolders, LibraryError> {
        let value = meta_get(&self.connection, OLD_FOLDERS_KEY).context("read the old folders")?;
        // An unreadable record reads as nothing moved.
        Ok(value
            .and_then(|value| serde_json::from_str(&value).ok())
            .unwrap_or_default())
    }

    pub fn record_old_folders(&self, folders: &OldFolders) -> Result<(), LibraryError> {
        let value = serde_json::to_string(folders).map_err(|error| {
            LibraryError::Invalid(format!("the old folders are not serializable: {error}"))
        })?;
        meta_set(&self.connection, OLD_FOLDERS_KEY, &value).context("record the old folders")
    }
}

fn meta_get(connection: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension as _;
    connection
        .prepare_cached("SELECT value FROM workspace_meta WHERE key = ?1")?
        .query_row([key], |row| row.get(0))
        .optional()
}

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
