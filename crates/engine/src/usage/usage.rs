//! Cross-harness usage observation contracts and orchestration.

use std::{collections::HashSet, error::Error, fmt, path::PathBuf};

use domain::{
    harness::HarnessId,
    identifiers::ResourceId,
    installation::InstallationReceipt,
    resource::{NativeSourceRef, ResourceKind},
};

use crate::applications::OperationResult;
use crate::insights::activity::{
    ActivityContractError, ActivityObservation, MAX_ACTIVITY_OBSERVATIONS_PER_SCAN,
    MAX_SESSION_MODELS_PER_SCAN, MAX_SESSION_OBSERVATIONS_PER_SCAN, MAX_SESSION_OFFERS_PER_SCAN,
    SessionModel, SessionObservation, SessionOffer,
};
use crate::operation::OperationContext;

/// Maximum bytes in an adapter-owned usage source identity.
pub const MAX_USAGE_SOURCE_ID_BYTES: usize = 128;
/// Maximum changed paths accepted for one usage source.
pub const MAX_USAGE_CHANGED_PATHS: usize = 4_096;
/// Maximum bytes in one changed path relative to its evidence root.
pub const MAX_USAGE_CHANGED_PATH_BYTES: usize = 4_096;
/// Maximum bytes in an opaque adapter checkpoint.
pub const MAX_USAGE_CURSOR_BYTES: usize = 256 * 1_024;
/// Maximum source-local file states retained by one usage snapshot or batch.
pub const MAX_USAGE_FILE_SCAN_STATES: usize = 4_096;

/// Stable identity of one native usage evidence source within a harness.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UsageSourceId(String);

impl UsageSourceId {
    /// Creates a bounded source identity.
    ///
    /// # Errors
    ///
    /// Returns [`UsageContractError::InvalidSourceId`] for an empty or oversized value.
    pub fn try_new(value: impl Into<String>) -> Result<Self, UsageContractError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_USAGE_SOURCE_ID_BYTES || value.contains('\0') {
            return Err(UsageContractError::InvalidSourceId);
        }
        Ok(Self(value))
    }

    /// Returns the adapter-owned source identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for UsageSourceId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Globally unambiguous identity of one harness usage source.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct UsageSourceKey {
    /// Harness that owns the evidence format.
    pub harness: HarnessId,
    /// Stable source identity within that harness.
    pub source_id: UsageSourceId,
}

impl Ord for UsageSourceKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.harness
            .cmp(&other.harness)
            .then_with(|| self.source_id.cmp(&other.source_id))
    }
}

impl PartialOrd for UsageSourceKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl UsageSourceKey {
    /// Creates a source key.
    #[must_use]
    pub const fn new(harness: HarnessId, source_id: UsageSourceId) -> Self {
        Self { harness, source_id }
    }
}

/// Whether Kitling has a trustworthy observer for a harness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageSupport {
    /// At least one declared native evidence source is supported.
    Supported,
    /// No trustworthy native evidence source is currently known.
    Unsupported,
}

/// One adapter-declared evidence source and the roots that can invalidate it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceDescriptor {
    /// Stable source identity.
    pub key: UsageSourceKey,
    /// Native roots watched for changes, including roots that do not exist yet.
    pub watch_roots: Vec<PathBuf>,
}

/// Usage capability declared by one harness adapter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessUsageCatalog {
    /// Harness whose capability is described.
    pub harness: HarnessId,
    /// Explicit support state.
    pub support: UsageSupport,
    /// Native evidence sources. Unsupported harnesses have no sources.
    pub sources: Vec<UsageSourceDescriptor>,
}

/// Complete usage capability catalog for the installed harness adapters.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageSourceCatalog {
    /// One entry for every supported harness identity.
    pub harnesses: Vec<HarnessUsageCatalog>,
}

impl UsageSourceCatalog {
    /// Returns every declared evidence source in deterministic catalog order.
    pub fn sources(&self) -> impl Iterator<Item = &UsageSourceDescriptor> {
        self.harnesses.iter().flat_map(|entry| entry.sources.iter())
    }

    /// Validates support/source consistency and identity uniqueness.
    ///
    /// # Errors
    ///
    /// Returns a contract error for duplicate harnesses/sources or contradictory support state.
    pub fn validate(&self) -> Result<(), UsageContractError> {
        if self.harnesses.len() > MAX_CATALOG_HARNESSES {
            return Err(UsageContractError::InvalidCatalog);
        }
        let mut harnesses = HashSet::with_capacity(self.harnesses.len());
        let mut sources = HashSet::new();
        for entry in &self.harnesses {
            if !harnesses.insert(entry.harness)
                || matches!(entry.support, UsageSupport::Supported) == entry.sources.is_empty()
                || entry.sources.iter().any(|source| {
                    source.key.harness != entry.harness || !sources.insert(source.key.clone())
                })
            {
                return Err(UsageContractError::InvalidCatalog);
            }
        }
        if HarnessId::BUILT_IN
            .iter()
            .any(|harness| !harnesses.contains(harness))
        {
            return Err(UsageContractError::InvalidCatalog);
        }
        Ok(())
    }
}

/// One changed path confined relative to an adapter-declared evidence root.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UsageChangedPath(PathBuf);

impl UsageChangedPath {
    /// Creates a safe bounded relative path.
    ///
    /// # Errors
    ///
    /// Returns [`UsageContractError::InvalidChangedPath`] for an absolute, escaping, or oversized
    /// path.
    pub fn try_new(path: impl Into<PathBuf>) -> Result<Self, UsageContractError> {
        let path = path.into();
        if path.as_os_str().is_empty()
            || path.is_absolute()
            || path.as_os_str().as_encoded_bytes().len() > MAX_USAGE_CHANGED_PATH_BYTES
            || path.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            return Err(UsageContractError::InvalidChangedPath);
        }
        Ok(Self(path))
    }

    /// Returns the confined relative path.
    #[must_use]
    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }
}

/// Changed paths localized to one evidence source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceChange {
    /// Evidence source invalidated by the change.
    pub source: UsageSourceKey,
    /// Deduplicated paths relative to one of that source's roots; empty means the whole source.
    pub relative_paths: Vec<UsageChangedPath>,
}

impl UsageSourceChange {
    /// Creates a normalized source change.
    ///
    /// # Errors
    ///
    /// Returns a contract error when the path count exceeds the bound.
    pub fn new(
        source: UsageSourceKey,
        paths: impl IntoIterator<Item = UsageChangedPath>,
    ) -> Result<Self, UsageContractError> {
        let mut relative_paths = paths.into_iter().collect::<Vec<_>>();
        relative_paths.sort();
        relative_paths.dedup();
        if relative_paths.len() > MAX_USAGE_CHANGED_PATHS {
            return Err(UsageContractError::TooManyChangedPaths);
        }
        Ok(Self {
            source,
            relative_paths,
        })
    }
}

/// Typed selection for one usage observation request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageScanSelection {
    /// Scan every declared source.
    All,
    /// Scan every declared source belonging to these harnesses.
    Harnesses(Vec<HarnessId>),
    /// Scan only these invalidated sources and paths.
    Sources(Vec<UsageSourceChange>),
}

/// Bounded request for incremental cross-harness usage observation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityScanRequest {
    selection: UsageScanSelection,
}

impl Default for ActivityScanRequest {
    fn default() -> Self {
        Self::dirty_harnesses([])
    }
}

impl ActivityScanRequest {
    /// Requests every declared evidence source.
    #[must_use]
    pub const fn full_scan() -> Self {
        Self {
            selection: UsageScanSelection::All,
        }
    }

    /// Requests every source belonging to the supplied harnesses.
    #[must_use]
    pub fn dirty_harnesses(harnesses: impl IntoIterator<Item = HarnessId>) -> Self {
        let mut harnesses = harnesses.into_iter().collect::<Vec<_>>();
        harnesses.sort();
        harnesses.dedup();
        Self {
            selection: UsageScanSelection::Harnesses(harnesses),
        }
    }

    /// Requests exact invalidated evidence sources.
    #[must_use]
    pub fn dirty_sources(changes: Vec<UsageSourceChange>) -> Self {
        Self {
            selection: UsageScanSelection::Sources(normalize_source_changes(changes)),
        }
    }

    /// Returns the typed scan selection.
    #[must_use]
    pub const fn selection(&self) -> &UsageScanSelection {
        &self.selection
    }

    /// Returns whether every declared source is selected.
    #[must_use]
    pub const fn is_full_scan(&self) -> bool {
        matches!(self.selection, UsageScanSelection::All)
    }

    /// Returns whether a source is selected.
    #[must_use]
    pub fn selects(&self, source: &UsageSourceKey) -> bool {
        match &self.selection {
            UsageScanSelection::All => true,
            UsageScanSelection::Harnesses(harnesses) => harnesses.contains(&source.harness),
            UsageScanSelection::Sources(changes) => {
                changes.iter().any(|change| change.source == *source)
            }
        }
    }

    /// Returns changed relative paths for a selected source; empty means the whole source.
    #[must_use]
    pub fn changed_paths(&self, source: &UsageSourceKey) -> &[UsageChangedPath] {
        match &self.selection {
            UsageScanSelection::Sources(changes) => changes
                .iter()
                .find(|change| change.source == *source)
                .map_or(&[], |change| change.relative_paths.as_slice()),
            UsageScanSelection::All | UsageScanSelection::Harnesses(_) => &[],
        }
    }

    /// Merges another request while retaining the safest necessary selection. Once a source's
    /// merged paths exceed [`MAX_USAGE_CHANGED_PATHS`] the request collapses to a full scan, as
    /// a source refresh does, so coalescing watcher bursts stays bounded and always valid.
    pub fn merge(&mut self, other: Self) {
        self.selection = merge_selections(
            std::mem::replace(
                &mut self.selection,
                UsageScanSelection::Harnesses(Vec::new()),
            ),
            other.selection,
        );
        if self.validate().is_err() {
            *self = Self::full_scan();
        }
    }

    /// Validates path-count bounds after merged watcher input.
    ///
    /// # Errors
    ///
    /// Returns [`UsageContractError::TooManyChangedPaths`] when a source exceeds the bound.
    pub fn validate(&self) -> Result<(), UsageContractError> {
        if let UsageScanSelection::Sources(changes) = &self.selection
            && changes
                .iter()
                .any(|change| change.relative_paths.len() > MAX_USAGE_CHANGED_PATHS)
        {
            return Err(UsageContractError::TooManyChangedPaths);
        }
        Ok(())
    }
}

fn merge_selections(left: UsageScanSelection, right: UsageScanSelection) -> UsageScanSelection {
    match (left, right) {
        (UsageScanSelection::All, _) | (_, UsageScanSelection::All) => UsageScanSelection::All,
        (UsageScanSelection::Harnesses(mut left), UsageScanSelection::Harnesses(right)) => {
            left.extend(right);
            left.sort();
            left.dedup();
            UsageScanSelection::Harnesses(left)
        }
        (UsageScanSelection::Sources(mut left), UsageScanSelection::Sources(right)) => {
            left.extend(right);
            UsageScanSelection::Sources(normalize_source_changes(left))
        }
        (UsageScanSelection::Harnesses(mut harnesses), UsageScanSelection::Sources(changes))
        | (UsageScanSelection::Sources(changes), UsageScanSelection::Harnesses(mut harnesses)) => {
            harnesses.extend(changes.into_iter().map(|change| change.source.harness));
            harnesses.sort();
            harnesses.dedup();
            UsageScanSelection::Harnesses(harnesses)
        }
    }
}

fn normalize_source_changes(mut changes: Vec<UsageSourceChange>) -> Vec<UsageSourceChange> {
    changes.sort_by(|left, right| left.source.cmp(&right.source));
    let mut merged = Vec::<UsageSourceChange>::with_capacity(changes.len());
    for change in changes {
        if let Some(existing) = merged
            .last_mut()
            .filter(|existing| existing.source == change.source)
        {
            if existing.relative_paths.is_empty() || change.relative_paths.is_empty() {
                existing.relative_paths.clear();
            } else {
                existing.relative_paths.extend(change.relative_paths);
                existing.relative_paths.sort();
                existing.relative_paths.dedup();
            }
        } else {
            merged.push(change);
        }
    }
    merged
}

/// Metadata needed by harness observers to map native evidence to Resources.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageResourceBinding {
    /// Resource identity.
    pub resource_id: ResourceId,
    /// Stable resource name.
    pub name: String,
    /// Native slug used by harness paths.
    pub slug: String,
    /// Entrypoint path relative to a native resource root.
    pub entrypoint_path: String,
    /// Resource kind.
    pub kind: ResourceKind,
    /// Native sources associated with the Resource.
    pub native_sources: Vec<NativeSourceRef>,
    /// Tracked installations associated with the Resource.
    pub installations: Vec<InstallationReceipt>,
}

/// Why native evidence does not provide complete coverage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageCoverageReason {
    /// A configured scan bound left evidence unread.
    Bounded,
    /// The declared native root is absent.
    SourceMissing,
    /// Native evidence could not be read safely.
    SourceUnreadable,
}

/// Coverage established by one source checkpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageSourceCoverage {
    /// The source was covered from its available boundary through the completed scan.
    Complete {
        /// Earliest timestamp represented by the observer.
        available_since_ms: Option<i64>,
        /// Latest completed scan timestamp.
        covered_through_ms: i64,
    },
    /// Usable evidence was recorded, but gaps remain.
    Partial {
        /// Earliest known coverage boundary.
        available_since_ms: Option<i64>,
        /// Last complete high-water mark, when available.
        covered_through_ms: Option<i64>,
        /// Reason coverage remains partial.
        reason: UsageCoverageReason,
    },
    /// No authoritative result is currently available.
    Unavailable {
        /// Reason the source could not provide evidence.
        reason: UsageCoverageReason,
    },
    /// This harness has no declared trustworthy evidence source.
    Unsupported,
}

impl UsageSourceCoverage {
    /// Returns the stable storage status label.
    #[must_use]
    pub const fn status(&self) -> &'static str {
        match self {
            Self::Complete { .. } => "complete",
            Self::Partial { .. } => "partial",
            Self::Unavailable { .. } => "unavailable",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Opaque, per-source observer checkpoint.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageCheckpoint {
    /// Source whose cursor is represented.
    pub source: UsageSourceKey,
    /// Adapter cursor contract version.
    pub observer_version: u32,
    /// Opaque bounded cursor data owned by the adapter.
    pub cursor: String,
    /// First timestamp included by collection policy.
    pub observing_since_ms: i64,
    /// Last completed scan timestamp.
    pub last_scan_at_ms: Option<i64>,
    /// Honest source coverage.
    pub coverage: UsageSourceCoverage,
}

/// Bounded source-local state for one native evidence file.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct UsageFileScanState {
    /// Evidence source owning the file.
    pub source: UsageSourceKey,
    /// Path relative to one of the source's declared roots.
    pub relative_path: UsageChangedPath,
    /// Byte offset through the file represented by this state.
    pub offset: u64,
    /// Native device identity of the file.
    pub device: u64,
    /// Native inode identity of the file.
    pub inode: u64,
    /// Last time this file was scanned completely.
    pub last_scanned_at_ms: i64,
}

/// Repository snapshot needed by one usage run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageRepositorySnapshot {
    /// Resource/native-path bindings.
    pub resources: Vec<UsageResourceBinding>,
    /// Existing per-source checkpoints.
    pub checkpoints: Vec<UsageCheckpoint>,
    /// Existing source-local file scan state.
    pub file_states: Vec<UsageFileScanState>,
    /// User-established history baseline.
    pub history_start_ms: Option<i64>,
}

impl UsageRepositorySnapshot {
    /// Validates repository identity uniqueness and timestamp bounds.
    ///
    /// # Errors
    ///
    /// Returns a contract error when indexed usage inputs are inconsistent.
    pub fn validate(&self) -> Result<(), UsageContractError> {
        if self.history_start_ms.is_some_and(|value| value < 0) {
            return Err(UsageContractError::InvalidSnapshot);
        }
        let mut resources = HashSet::with_capacity(self.resources.len());
        if self
            .resources
            .iter()
            .any(|resource| !resources.insert(&resource.resource_id))
        {
            return Err(UsageContractError::InvalidSnapshot);
        }
        let mut checkpoints = HashSet::with_capacity(self.checkpoints.len());
        if self.checkpoints.iter().any(|checkpoint| {
            !checkpoints.insert(&checkpoint.source)
                || checkpoint.observing_since_ms < 0
                || checkpoint.last_scan_at_ms.is_some_and(|value| value < 0)
                || checkpoint.cursor.len() > MAX_USAGE_CURSOR_BYTES
        }) {
            return Err(UsageContractError::InvalidSnapshot);
        }
        if validate_file_scan_states(&self.file_states, None).is_err() {
            return Err(UsageContractError::InvalidSnapshot);
        }
        Ok(())
    }
}

/// Adapter input for one declared evidence source.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceScan {
    /// Selected source.
    pub source: UsageSourceDescriptor,
    /// Resource/native-path bindings.
    pub resources: Vec<UsageResourceBinding>,
    /// Prior checkpoint for this exact source.
    pub checkpoint: Option<UsageCheckpoint>,
    /// Existing source-local file scan state.
    pub file_states: Vec<UsageFileScanState>,
    /// User-established history baseline.
    pub history_start_ms: Option<i64>,
    /// Wall-clock timestamp captured once for the run.
    pub observed_at_ms: i64,
    /// Whether the caller requested a fresh complete cycle.
    pub full_scan: bool,
    /// Changed paths localized to this source.
    pub changed_paths: Vec<UsageChangedPath>,
}

impl UsageSourceScan {
    /// Validates source-local state passed to an adapter.
    ///
    /// # Errors
    ///
    /// Returns a contract error when file state is not bounded or belongs to another source.
    pub fn validate(&self) -> Result<(), UsageContractError> {
        validate_file_scan_states(&self.file_states, Some(&self.source.key))
            .map_err(|_| UsageContractError::InvalidBatch)
    }
}

/// Metadata-only observations and the checkpoint committed atomically with them.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageObservationBatch {
    /// Exact source that produced the batch.
    pub source: UsageSourceKey,
    /// Deduplicated metadata-only observations.
    pub observations: Vec<ActivityObservation>,
    /// Top-level sessions whose start this batch read, whether or not they loaded a Resource.
    /// Storage keeps each session key once, so a rescanned transcript is not counted again.
    pub sessions: Vec<SessionObservation>,
    /// Resources the batch's sessions offered, from the lists the harness recorded. Storage
    /// keeps each pair once, so a rescanned transcript offers nothing twice.
    pub offers: Vec<SessionOffer>,
    /// Models the batch's sessions ran on, by model id only. Storage keeps each pair once.
    pub models: Vec<SessionModel>,
    /// Next source checkpoint.
    pub checkpoint: UsageCheckpoint,
    /// Updated source-local file scan state.
    pub file_states: Vec<UsageFileScanState>,
    /// Whether this source has a deterministic checkpoint that can make progress immediately.
    pub resume_recommended: bool,
}

impl UsageObservationBatch {
    /// Validates identities, bounds, and checkpoint consistency.
    ///
    /// # Errors
    ///
    /// Returns a contract error when adapter output is inconsistent or exceeds a bound.
    pub fn validate(&self) -> Result<(), UsageContractError> {
        if self.source != self.checkpoint.source
            || self.observations.len() > MAX_ACTIVITY_OBSERVATIONS_PER_SCAN
            || self.checkpoint.cursor.len() > MAX_USAGE_CURSOR_BYTES
            || self.checkpoint.observing_since_ms < 0
            || (self.resume_recommended
                && !matches!(
                    self.checkpoint.coverage,
                    UsageSourceCoverage::Partial {
                        reason: UsageCoverageReason::Bounded,
                        ..
                    }
                ))
            || self
                .checkpoint
                .last_scan_at_ms
                .is_some_and(|value| value < 0)
            || validate_file_scan_states(&self.file_states, Some(&self.source)).is_err()
            || self.observations.iter().any(|observation| {
                observation.harness != self.source.harness
                    || observation.source_id != self.source.source_id
            })
            || self.sessions.len() > MAX_SESSION_OBSERVATIONS_PER_SCAN
            || self.sessions.iter().any(|session| {
                session.harness != self.source.harness || session.source_id != self.source.source_id
            })
            || self.offers.len() > MAX_SESSION_OFFERS_PER_SCAN
            || self.models.len() > MAX_SESSION_MODELS_PER_SCAN
        {
            return Err(UsageContractError::InvalidBatch);
        }
        for observation in &self.observations {
            observation.validate()?;
        }
        for session in &self.sessions {
            session.validate()?;
        }
        for offer in &self.offers {
            offer.validate()?;
        }
        for model in &self.models {
            model.validate()?;
        }
        Ok(())
    }
}

fn validate_file_scan_states(
    states: &[UsageFileScanState],
    expected_source: Option<&UsageSourceKey>,
) -> Result<(), UsageContractError> {
    if states.len() > MAX_USAGE_FILE_SCAN_STATES
        || states.iter().any(|state| {
            expected_source.is_some_and(|source| source != &state.source)
                || state.last_scanned_at_ms < 0
                || i64::try_from(state.offset).is_err()
                || i64::try_from(state.device).is_err()
                || i64::try_from(state.inode).is_err()
        })
    {
        return Err(UsageContractError::InvalidBatch);
    }
    let mut identities = HashSet::with_capacity(states.len());
    if states
        .iter()
        .any(|state| !identities.insert((&state.source, &state.relative_path)))
    {
        return Err(UsageContractError::InvalidBatch);
    }
    Ok(())
}

/// Persistence boundary for usage bindings, checkpoints, and observations.
pub trait UsageRepository: Send {
    /// Adapter-specific failure type.
    type Error: Error + Send + Sync + 'static;

    /// Loads the bounded inputs for one observation run.
    ///
    /// # Errors
    ///
    /// Returns a repository error when indexed metadata cannot be loaded.
    fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error>;

    /// Atomically commits observations and their exact source checkpoint.
    ///
    /// # Errors
    ///
    /// Returns a repository error when the batch cannot be durably committed.
    fn commit_usage_batch(&mut self, batch: &UsageObservationBatch) -> Result<usize, Self::Error>;
}

/// Harness boundary for native usage evidence discovery and parsing.
pub trait UsageEvidenceGateway: Send + Sync {
    /// Adapter-specific failure type.
    type Error: Error + Send + Sync + 'static;

    /// Returns explicit support, source identities, and watch roots for every harness.
    fn source_catalog(&self) -> UsageSourceCatalog;

    /// Observes one declared source without returning raw native content.
    ///
    /// # Errors
    ///
    /// Returns an adapter error when native evidence cannot be read safely.
    fn observe(&self, scan: &UsageSourceScan) -> Result<UsageObservationBatch, Self::Error>;
}

/// One source failure that did not prevent other sources from completing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceFailure {
    /// Failed source identity.
    pub source: UsageSourceKey,
    /// Bounded adapter error display.
    pub message: String,
}

/// Result of one cross-harness observation run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageObservationRun {
    /// Number of newly persisted semantic observations.
    pub observations_recorded: usize,
    /// Number of selected sources attempted.
    pub sources_attempted: usize,
    /// Source-local failures; other sources were still processed.
    pub failures: Vec<UsageSourceFailure>,
    /// Exact source changes with bounded historical work left to resume.
    pub pending_sources: Vec<UsageSourceChange>,
    /// Whether observations or checkpoint metadata changed.
    pub state_changed: bool,
}

/// Failure of cross-harness usage orchestration.
#[derive(Debug, thiserror::Error)]
pub enum UsageObservationApplicationError<R> {
    /// Engine or adapter output violated a usage contract.
    #[error("usage contract failed: {0}")]
    Contract(#[source] UsageContractError),
    /// Indexed state could not be loaded or committed safely.
    #[error("usage repository failed: {0}")]
    Repository(#[source] R),
}

/// Why a usage request or adapter result violates engine-owned bounds.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum UsageContractError {
    /// A source identity was empty or exceeded its bound.
    #[error("usage source identity is invalid")]
    InvalidSourceId,
    /// A changed path was not safe and relative.
    #[error("usage changed path is invalid")]
    InvalidChangedPath,
    /// One source exceeded the changed-path bound.
    #[error("too many usage changed paths")]
    TooManyChangedPaths,
    /// Catalog support, harness, or source identities were inconsistent.
    #[error("usage source catalog is inconsistent")]
    InvalidCatalog,
    /// Adapter output did not match its requested source or engine bounds.
    #[error("usage observation batch is inconsistent")]
    InvalidBatch,
    /// Repository inputs contained duplicate identities or invalid bounds.
    #[error("usage repository snapshot is invalid")]
    InvalidSnapshot,
    /// An observation violated the existing metadata-only activity contract.
    #[error("{0}")]
    Observation(#[from] ActivityContractError),
}

/// Engine application service coordinating repository and harness usage ports.
pub struct UsageObservationApplication<R, G> {
    repository: R,
    gateway: G,
}

impl<R, G> UsageObservationApplication<R, G>
where
    R: UsageRepository,
    G: UsageEvidenceGateway,
{
    /// Creates a usage observation application over explicit ports.
    #[must_use]
    pub const fn new(repository: R, gateway: G) -> Self {
        Self {
            repository,
            gateway,
        }
    }

    /// Runs selected sources independently and commits each batch atomically.
    ///
    /// Cancellation is checked before every source: a cancelled run stops at the next source
    /// boundary, keeping the batches already committed (each is atomic) and returning
    /// [`OperationResult::Cancelled`].
    ///
    /// # Errors
    ///
    /// Returns a contract or repository error. Source-local gateway failures are returned in the
    /// successful run result so one harness cannot block the others.
    #[allow(clippy::too_many_lines)]
    pub fn observe(
        &mut self,
        request: &ActivityScanRequest,
        observed_at_ms: i64,
        operation: &OperationContext,
    ) -> Result<OperationResult<UsageObservationRun>, UsageObservationApplicationError<R::Error>>
    {
        request
            .validate()
            .map_err(UsageObservationApplicationError::Contract)?;
        if observed_at_ms < 0 {
            return Err(UsageObservationApplicationError::Contract(
                UsageContractError::InvalidBatch,
            ));
        }
        let catalog = self.gateway.source_catalog();
        catalog
            .validate()
            .map_err(UsageObservationApplicationError::Contract)?;
        let snapshot = self
            .repository
            .load_usage_snapshot()
            .map_err(UsageObservationApplicationError::Repository)?;
        snapshot
            .validate()
            .map_err(UsageObservationApplicationError::Contract)?;
        let mut run = UsageObservationRun::default();
        for source in catalog
            .sources()
            .filter(|source| request.selects(&source.key))
        {
            if operation.is_cancelled() {
                return Ok(OperationResult::Cancelled);
            }
            run.sources_attempted = run.sources_attempted.saturating_add(1);
            let scan = UsageSourceScan {
                source: source.clone(),
                resources: snapshot.resources.clone(),
                checkpoint: snapshot
                    .checkpoints
                    .iter()
                    .find(|checkpoint| checkpoint.source == source.key)
                    .cloned(),
                file_states: snapshot
                    .file_states
                    .iter()
                    .filter(|state| state.source == source.key)
                    .cloned()
                    .collect(),
                history_start_ms: snapshot.history_start_ms,
                observed_at_ms,
                full_scan: request.is_full_scan(),
                changed_paths: request.changed_paths(&source.key).to_vec(),
            };
            scan.validate()
                .map_err(UsageObservationApplicationError::Contract)?;
            let batch = match self.gateway.observe(&scan) {
                Ok(batch) => batch,
                Err(error) => {
                    run.failures.push(UsageSourceFailure {
                        source: source.key.clone(),
                        message: bounded_error_message(&error.to_string()),
                    });
                    let checkpoint = scan.checkpoint.clone().map_or_else(
                        || UsageCheckpoint {
                            source: source.key.clone(),
                            observer_version: 0,
                            cursor: "{}".to_owned(),
                            observing_since_ms: snapshot.history_start_ms.unwrap_or(observed_at_ms),
                            last_scan_at_ms: None,
                            coverage: UsageSourceCoverage::Unavailable {
                                reason: UsageCoverageReason::SourceUnreadable,
                            },
                        },
                        |mut checkpoint| {
                            checkpoint.coverage = UsageSourceCoverage::Unavailable {
                                reason: UsageCoverageReason::SourceUnreadable,
                            };
                            checkpoint
                        },
                    );
                    let unavailable = UsageObservationBatch {
                        source: source.key.clone(),
                        observations: Vec::new(),
                        sessions: Vec::new(),
                        offers: Vec::new(),
                        models: Vec::new(),
                        file_states: scan.file_states.clone(),
                        checkpoint,
                        resume_recommended: false,
                    };
                    unavailable
                        .validate()
                        .map_err(UsageObservationApplicationError::Contract)?;
                    run.state_changed |= scan.checkpoint.as_ref() != Some(&unavailable.checkpoint);
                    self.repository
                        .commit_usage_batch(&unavailable)
                        .map_err(UsageObservationApplicationError::Repository)?;
                    continue;
                }
            };
            batch
                .validate()
                .map_err(UsageObservationApplicationError::Contract)?;
            let checkpoint_changed = scan.checkpoint.as_ref() != Some(&batch.checkpoint);
            let recorded = self
                .repository
                .commit_usage_batch(&batch)
                .map_err(UsageObservationApplicationError::Repository)?;
            run.observations_recorded = run.observations_recorded.saturating_add(recorded);
            run.state_changed |= checkpoint_changed || recorded > 0;
            if batch.resume_recommended {
                let relative_paths = localized_resume_paths(&scan, &batch);
                let change = UsageSourceChange::new(source.key.clone(), relative_paths)
                    .map_err(UsageObservationApplicationError::Contract)?;
                run.pending_sources.push(change);
            }
        }
        Ok(OperationResult::Completed(run))
    }
}

fn localized_resume_paths(
    scan: &UsageSourceScan,
    batch: &UsageObservationBatch,
) -> Vec<UsageChangedPath> {
    if scan.full_scan || scan.changed_paths.is_empty() {
        return Vec::new();
    }
    let Some(checkpoint) = scan.checkpoint.as_ref() else {
        return Vec::new();
    };
    let checkpoint_scan_ms = checkpoint.last_scan_at_ms;
    let baseline_invalidated = scan.history_start_ms.is_some_and(|history_start_ms| {
        checkpoint_scan_ms.is_none_or(|checkpoint_ms| history_start_ms > checkpoint_ms)
    });
    let prior_coverage_is_complete = !baseline_invalidated
        && matches!(checkpoint.coverage, UsageSourceCoverage::Complete { .. });
    let batch_is_bounded = matches!(
        batch.checkpoint.coverage,
        UsageSourceCoverage::Partial {
            reason: UsageCoverageReason::Bounded,
            ..
        }
    );
    if prior_coverage_is_complete && batch_is_bounded {
        scan.changed_paths.clone()
    } else {
        Vec::new()
    }
}

fn bounded_error_message(message: &str) -> String {
    message.chars().take(1_024).collect()
}

/// Most Harness entries (every built-in plus custom Harnesses) one usage catalog may declare.
const MAX_CATALOG_HARNESSES: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn source(harness: HarnessId, id: &str) -> UsageSourceKey {
        UsageSourceKey::new(
            harness,
            UsageSourceId::try_new(id).unwrap_or_else(|error| panic!("{error}")),
        )
    }

    fn descriptor(harness: HarnessId, id: &str) -> UsageSourceDescriptor {
        UsageSourceDescriptor {
            key: source(harness, id),
            watch_roots: Vec::new(),
        }
    }

    fn file_state(harness: HarnessId, id: &str, path: &str) -> UsageFileScanState {
        UsageFileScanState {
            source: source(harness, id),
            relative_path: UsageChangedPath::try_new(path)
                .unwrap_or_else(|error| panic!("{error}")),
            offset: 42,
            device: 7,
            inode: 11,
            last_scanned_at_ms: 1_000,
        }
    }

    struct TestRepository {
        commits: Arc<AtomicUsize>,
    }

    impl UsageRepository for TestRepository {
        type Error = std::io::Error;

        fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error> {
            Ok(UsageRepositorySnapshot::default())
        }

        fn commit_usage_batch(
            &mut self,
            _batch: &UsageObservationBatch,
        ) -> Result<usize, Self::Error> {
            self.commits.fetch_add(1, Ordering::Relaxed);
            Ok(0)
        }
    }

    struct SnapshotRepository {
        snapshot: UsageRepositorySnapshot,
    }

    impl UsageRepository for SnapshotRepository {
        type Error = std::io::Error;

        fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error> {
            Ok(self.snapshot.clone())
        }

        fn commit_usage_batch(
            &mut self,
            _batch: &UsageObservationBatch,
        ) -> Result<usize, Self::Error> {
            Ok(0)
        }
    }

    struct TestGateway;

    impl UsageEvidenceGateway for TestGateway {
        type Error = std::io::Error;

        fn source_catalog(&self) -> UsageSourceCatalog {
            UsageSourceCatalog {
                harnesses: HarnessId::BUILT_IN
                    .into_iter()
                    .map(|harness| {
                        let source = match harness {
                            HarnessId::Codex => Some("bad"),
                            HarnessId::Cursor => Some("good"),
                            _ => None,
                        };
                        HarnessUsageCatalog {
                            harness,
                            support: if source.is_some() {
                                UsageSupport::Supported
                            } else {
                                UsageSupport::Unsupported
                            },
                            sources: source
                                .map(|source_id| descriptor(harness, source_id))
                                .into_iter()
                                .collect(),
                        }
                    })
                    .collect(),
            }
        }

        fn observe(&self, scan: &UsageSourceScan) -> Result<UsageObservationBatch, Self::Error> {
            if scan.source.key.source_id.as_str() == "bad" {
                return Err(std::io::Error::other("fixture source failed"));
            }
            Ok(UsageObservationBatch {
                source: scan.source.key.clone(),
                observations: Vec::new(),
                sessions: Vec::new(),
                offers: Vec::new(),
                models: Vec::new(),
                file_states: scan.file_states.clone(),
                checkpoint: UsageCheckpoint {
                    source: scan.source.key.clone(),
                    observer_version: 1,
                    cursor: "{}".to_owned(),
                    observing_since_ms: scan.observed_at_ms,
                    last_scan_at_ms: Some(scan.observed_at_ms),
                    coverage: UsageSourceCoverage::Complete {
                        available_since_ms: Some(scan.observed_at_ms),
                        covered_through_ms: scan.observed_at_ms,
                    },
                },
                resume_recommended: false,
            })
        }
    }

    struct PendingGateway;

    impl UsageEvidenceGateway for PendingGateway {
        type Error = std::io::Error;

        fn source_catalog(&self) -> UsageSourceCatalog {
            UsageSourceCatalog {
                harnesses: HarnessId::BUILT_IN
                    .into_iter()
                    .map(|harness| {
                        let supported = harness == HarnessId::Codex;
                        HarnessUsageCatalog {
                            harness,
                            support: if supported {
                                UsageSupport::Supported
                            } else {
                                UsageSupport::Unsupported
                            },
                            sources: supported
                                .then(|| descriptor(harness, "pending"))
                                .into_iter()
                                .collect(),
                        }
                    })
                    .collect(),
            }
        }

        fn observe(&self, scan: &UsageSourceScan) -> Result<UsageObservationBatch, Self::Error> {
            Ok(UsageObservationBatch {
                source: scan.source.key.clone(),
                observations: Vec::new(),
                sessions: Vec::new(),
                offers: Vec::new(),
                models: Vec::new(),
                file_states: scan.file_states.clone(),
                checkpoint: UsageCheckpoint {
                    source: scan.source.key.clone(),
                    observer_version: 1,
                    cursor: "{}".to_owned(),
                    observing_since_ms: 0,
                    last_scan_at_ms: Some(1_000),
                    coverage: UsageSourceCoverage::Partial {
                        available_since_ms: Some(0),
                        covered_through_ms: Some(1_000),
                        reason: UsageCoverageReason::Bounded,
                    },
                },
                resume_recommended: true,
            })
        }
    }

    #[test]
    fn source_selection_merge_cannot_mix_full_and_partial_state() {
        let mut request = ActivityScanRequest::dirty_harnesses([HarnessId::Codex]);
        request.merge(ActivityScanRequest::full_scan());
        assert_eq!(request.selection(), &UsageScanSelection::All);
    }

    #[test]
    fn source_selection_merge_collapses_to_a_full_scan_past_the_path_bound() {
        let key = source(HarnessId::Codex, "sessions-jsonl-v1");
        let paths = |range: std::ops::Range<usize>| {
            range.map(|index| {
                UsageChangedPath::try_new(format!("{index}.jsonl"))
                    .unwrap_or_else(|error| panic!("{error}"))
            })
        };
        let change = |range| {
            UsageSourceChange::new(key.clone(), paths(range))
                .unwrap_or_else(|error| panic!("{error}"))
        };
        let mut request =
            ActivityScanRequest::dirty_sources(vec![change(0..MAX_USAGE_CHANGED_PATHS)]);
        // Paths already selected keep the request exact.
        request.merge(ActivityScanRequest::dirty_sources(vec![change(0..1)]));
        assert_eq!(request.changed_paths(&key).len(), MAX_USAGE_CHANGED_PATHS);
        request.merge(ActivityScanRequest::dirty_sources(vec![change(
            MAX_USAGE_CHANGED_PATHS..MAX_USAGE_CHANGED_PATHS + 1,
        )]));
        assert!(request.is_full_scan());
        assert_eq!(request.validate(), Ok(()));
    }

    #[test]
    fn source_selection_retains_source_identity() {
        let key = source(HarnessId::Codex, "sessions-jsonl-v1");
        let path = UsageChangedPath::try_new("2026/08/rollout.jsonl")
            .unwrap_or_else(|error| panic!("{error}"));
        let change =
            UsageSourceChange::new(key.clone(), [path]).unwrap_or_else(|error| panic!("{error}"));
        let request = ActivityScanRequest::dirty_sources(vec![change]);
        assert!(request.selects(&key));
        assert_eq!(request.changed_paths(&key).len(), 1);
    }

    #[test]
    fn source_resume_dominates_exact_dirty_paths() {
        let key = source(HarnessId::Codex, "sessions-jsonl-v1");
        let resume =
            UsageSourceChange::new(key.clone(), []).unwrap_or_else(|error| panic!("{error}"));
        let path = UsageChangedPath::try_new("2026/08/rollout.jsonl")
            .unwrap_or_else(|error| panic!("{error}"));
        let dirty =
            UsageSourceChange::new(key.clone(), [path]).unwrap_or_else(|error| panic!("{error}"));
        let mut request = ActivityScanRequest::dirty_sources(vec![resume]);
        request.merge(ActivityScanRequest::dirty_sources(vec![dirty]));
        assert!(request.changed_paths(&key).is_empty());
    }

    #[test]
    fn localized_resume_preserves_exact_paths_only_after_a_complete_baseline() {
        let key = source(HarnessId::Codex, "sessions-jsonl-v1");
        let path = UsageChangedPath::try_new("2026/08/rollout.jsonl")
            .unwrap_or_else(|error| panic!("{error}"));
        let scan = UsageSourceScan {
            source: descriptor(HarnessId::Codex, "sessions-jsonl-v1"),
            resources: Vec::new(),
            checkpoint: Some(UsageCheckpoint {
                source: key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: Some(1_000),
                coverage: UsageSourceCoverage::Complete {
                    available_since_ms: Some(0),
                    covered_through_ms: 1_000,
                },
            }),
            file_states: Vec::new(),
            history_start_ms: Some(0),
            observed_at_ms: 2_000,
            full_scan: false,
            changed_paths: vec![path.clone()],
        };
        let batch = UsageObservationBatch {
            source: key,
            observations: Vec::new(),
            sessions: Vec::new(),
            offers: Vec::new(),
            models: Vec::new(),
            file_states: Vec::new(),
            checkpoint: UsageCheckpoint {
                source: scan.source.key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: Some(1_000),
                coverage: UsageSourceCoverage::Partial {
                    available_since_ms: Some(0),
                    covered_through_ms: Some(1_000),
                    reason: UsageCoverageReason::Bounded,
                },
            },
            resume_recommended: true,
        };

        assert_eq!(localized_resume_paths(&scan, &batch), [path]);
        let mut reset_scan = scan;
        reset_scan.history_start_ms = Some(2_000);
        assert!(localized_resume_paths(&reset_scan, &batch).is_empty());
    }

    #[test]
    fn application_requeues_exact_paths_for_a_bounded_localized_batch() {
        let key = source(HarnessId::Codex, "pending");
        let path = UsageChangedPath::try_new("2026/08/rollout.jsonl")
            .unwrap_or_else(|error| panic!("{error}"));
        let snapshot = UsageRepositorySnapshot {
            checkpoints: vec![UsageCheckpoint {
                source: key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: Some(1_000),
                coverage: UsageSourceCoverage::Complete {
                    available_since_ms: Some(0),
                    covered_through_ms: 1_000,
                },
            }],
            file_states: Vec::new(),
            history_start_ms: Some(0),
            ..UsageRepositorySnapshot::default()
        };
        let mut application =
            UsageObservationApplication::new(SnapshotRepository { snapshot }, PendingGateway);
        let change = UsageSourceChange::new(key.clone(), [path.clone()])
            .unwrap_or_else(|error| panic!("{error}"));
        let request = ActivityScanRequest::dirty_sources(vec![change]);

        let run = application
            .observe(&request, 2_000, &crate::test_support::test_operation())
            .unwrap_or_else(|error| panic!("{error}"));
        let OperationResult::Completed(run) = run else {
            panic!("an uncancelled observation completes");
        };

        assert_eq!(
            run.pending_sources,
            vec![UsageSourceChange {
                source: key,
                relative_paths: vec![path],
            }]
        );
    }

    #[test]
    fn changed_paths_reject_escape_and_absolute_paths() {
        assert!(UsageChangedPath::try_new("../session.jsonl").is_err());
        assert!(UsageChangedPath::try_new("/tmp/session.jsonl").is_err());
    }

    #[test]
    fn catalog_distinguishes_unsupported_from_empty_supported_sources() {
        let catalog = UsageSourceCatalog {
            harnesses: HarnessId::BUILT_IN
                .into_iter()
                .map(|harness| HarnessUsageCatalog {
                    harness,
                    support: UsageSupport::Unsupported,
                    sources: Vec::new(),
                })
                .collect(),
        };
        assert!(catalog.validate().is_ok());
        let invalid = UsageSourceCatalog {
            harnesses: HarnessId::BUILT_IN
                .into_iter()
                .map(|harness| HarnessUsageCatalog {
                    harness,
                    support: if harness == HarnessId::Cursor {
                        UsageSupport::Supported
                    } else {
                        UsageSupport::Unsupported
                    },
                    sources: Vec::new(),
                })
                .collect(),
        };
        assert_eq!(invalid.validate(), Err(UsageContractError::InvalidCatalog));
    }

    #[test]
    fn source_failure_does_not_block_another_harness() {
        let commits = Arc::new(AtomicUsize::new(0));
        let mut application = UsageObservationApplication::new(
            TestRepository {
                commits: Arc::clone(&commits),
            },
            TestGateway,
        );
        let run = application
            .observe(
                &ActivityScanRequest::full_scan(),
                1_000,
                &crate::test_support::test_operation(),
            )
            .unwrap_or_else(|error| panic!("{error}"));
        let OperationResult::Completed(run) = run else {
            panic!("an uncancelled observation completes");
        };
        assert_eq!(run.sources_attempted, 2);
        assert_eq!(run.failures.len(), 1);
        assert_eq!(commits.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn cancelled_observation_stops_before_committing_any_source() {
        let commits = Arc::new(AtomicUsize::new(0));
        let mut application = UsageObservationApplication::new(
            TestRepository {
                commits: Arc::clone(&commits),
            },
            TestGateway,
        );
        let operation = crate::test_support::test_operation();
        operation.cancellation.cancel();

        let run = application
            .observe(&ActivityScanRequest::full_scan(), 1_000, &operation)
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(matches!(run, OperationResult::Cancelled));
        assert_eq!(commits.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn empty_complete_and_unavailable_batches_are_not_equivalent() {
        let key = source(HarnessId::Codex, "sessions");
        let complete = UsageSourceCoverage::Complete {
            available_since_ms: Some(0),
            covered_through_ms: 1_000,
        };
        let unavailable = UsageSourceCoverage::Unavailable {
            reason: UsageCoverageReason::SourceMissing,
        };
        assert_ne!(complete, unavailable);
        assert_eq!(complete.status(), "complete");
        assert_eq!(unavailable.status(), "unavailable");
        assert_eq!(key.source_id.as_str(), "sessions");
    }

    #[test]
    fn file_scan_state_is_source_local_and_carried_through_scan_and_batch() {
        let state = file_state(HarnessId::Codex, "sessions", "2026/08/rollout.jsonl");
        let key = state.source.clone();
        let scan = UsageSourceScan {
            source: descriptor(HarnessId::Codex, "sessions"),
            resources: Vec::new(),
            checkpoint: None,
            file_states: vec![state.clone()],
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: false,
            changed_paths: Vec::new(),
        };
        assert!(scan.validate().is_ok());
        let batch = UsageObservationBatch {
            source: key,
            observations: Vec::new(),
            sessions: Vec::new(),
            offers: Vec::new(),
            models: Vec::new(),
            file_states: vec![state],
            checkpoint: UsageCheckpoint {
                source: scan.source.key,
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: Some(2_000),
                coverage: UsageSourceCoverage::Complete {
                    available_since_ms: Some(0),
                    covered_through_ms: 2_000,
                },
            },
            resume_recommended: false,
        };
        assert!(batch.validate().is_ok());
    }

    #[test]
    fn session_observations_are_validated_and_bound_to_their_source() {
        use crate::insights::activity::SessionObservation;
        let key = source(HarnessId::ClaudeCode, "projects");
        let session =
            |harness: HarnessId, session_key: &str, started_at_ms: i64| SessionObservation {
                session_key: session_key.to_owned(),
                harness,
                source_id: key.source_id.clone(),
                started_at_ms,
            };
        let batch = |sessions: Vec<SessionObservation>| UsageObservationBatch {
            source: key.clone(),
            observations: Vec::new(),
            sessions,
            offers: Vec::new(),
            models: Vec::new(),
            file_states: Vec::new(),
            checkpoint: UsageCheckpoint {
                source: key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: None,
                coverage: UsageSourceCoverage::Unsupported,
            },
            resume_recommended: false,
        };
        let digest = "a".repeat(64);
        assert!(
            batch(vec![session(HarnessId::ClaudeCode, &digest, 1)])
                .validate()
                .is_ok()
        );
        assert_eq!(
            batch(vec![session(HarnessId::Codex, &digest, 1)]).validate(),
            Err(UsageContractError::InvalidBatch)
        );
        assert_eq!(
            batch(vec![session(
                HarnessId::ClaudeCode,
                "/Users/me/session.jsonl",
                1
            )])
            .validate(),
            Err(UsageContractError::Observation(
                ActivityContractError::InvalidSessionKey
            ))
        );
        assert_eq!(
            batch(vec![session(
                HarnessId::ClaudeCode,
                &digest.to_uppercase(),
                1
            )])
            .validate(),
            Err(UsageContractError::Observation(
                ActivityContractError::InvalidSessionKey
            ))
        );
        assert_eq!(
            batch(vec![session(HarnessId::ClaudeCode, &digest, -1)]).validate(),
            Err(UsageContractError::Observation(
                ActivityContractError::InvalidTimestamp
            ))
        );
        assert_eq!(
            batch(vec![
                session(HarnessId::ClaudeCode, &digest, 1);
                crate::insights::activity::MAX_SESSION_OBSERVATIONS_PER_SCAN
                    + 1
            ])
            .validate(),
            Err(UsageContractError::InvalidBatch)
        );
    }

    /// An offer names its session by the same digest, never by a path.
    #[test]
    fn session_offers_are_validated() {
        use crate::insights::activity::SessionOffer;

        let key = source(HarnessId::ClaudeCode, "projects");
        let batch = |session_key: &str| UsageObservationBatch {
            source: key.clone(),
            observations: Vec::new(),
            sessions: Vec::new(),
            offers: vec![SessionOffer {
                session_key: session_key.to_owned(),
                resource_id: crate::test_support::test_id("skill"),
            }],
            models: Vec::new(),
            file_states: Vec::new(),
            checkpoint: UsageCheckpoint {
                source: key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: None,
                coverage: UsageSourceCoverage::Unsupported,
            },
            resume_recommended: false,
        };
        assert!(batch(&"b".repeat(64)).validate().is_ok());
        assert_eq!(
            batch("project/session.jsonl").validate(),
            Err(UsageContractError::Observation(
                ActivityContractError::InvalidSessionKey
            ))
        );
    }

    /// A session model is a short plain-text id keyed by its session's digest, and a batch
    /// carries at most its bound of them.
    #[test]
    fn session_models_are_validated_and_bounded() {
        use crate::insights::activity::{
            MAX_MODEL_ID_BYTES, MAX_SESSION_MODELS_PER_SCAN, SessionModel,
        };

        let key = source(HarnessId::Codex, "sessions");
        let digest = "c".repeat(64);
        let batch = |models: Vec<SessionModel>| UsageObservationBatch {
            source: key.clone(),
            observations: Vec::new(),
            sessions: Vec::new(),
            offers: Vec::new(),
            models,
            file_states: Vec::new(),
            checkpoint: UsageCheckpoint {
                source: key.clone(),
                observer_version: 1,
                cursor: "{}".to_owned(),
                observing_since_ms: 0,
                last_scan_at_ms: None,
                coverage: UsageSourceCoverage::Unsupported,
            },
            resume_recommended: false,
        };
        let model = |session_key: &str, model: &str| SessionModel {
            session_key: session_key.to_owned(),
            model: model.to_owned(),
        };
        let invalid_model = Err(UsageContractError::Observation(
            ActivityContractError::InvalidModel,
        ));
        for (case, models, expected) in [
            ("a model id", vec![model(&digest, "gpt-5.5")], Ok(())),
            (
                "the longest model id",
                vec![model(&digest, &"m".repeat(MAX_MODEL_ID_BYTES))],
                Ok(()),
            ),
            (
                "a path for a key",
                vec![model("rollout.jsonl", "gpt-5.5")],
                Err(UsageContractError::Observation(
                    ActivityContractError::InvalidSessionKey,
                )),
            ),
            (
                "an empty model",
                vec![model(&digest, "")],
                invalid_model.clone(),
            ),
            (
                "an untrimmed model",
                vec![model(&digest, " gpt-5.5")],
                invalid_model.clone(),
            ),
            (
                "a control character",
                vec![model(&digest, "gpt\n5")],
                invalid_model.clone(),
            ),
            (
                "a model past its bound",
                vec![model(&digest, &"m".repeat(MAX_MODEL_ID_BYTES + 1))],
                invalid_model,
            ),
            (
                "more models than a scan may report",
                vec![model(&digest, "gpt-5.5"); MAX_SESSION_MODELS_PER_SCAN + 1],
                Err(UsageContractError::InvalidBatch),
            ),
        ] {
            assert_eq!(batch(models).validate(), expected, "{case}");
        }
    }

    #[test]
    fn file_scan_state_rejects_duplicate_paths_and_foreign_sources() {
        let first = file_state(HarnessId::Codex, "sessions", "session.jsonl");
        let duplicate = first.clone();
        let snapshot = UsageRepositorySnapshot {
            file_states: vec![first.clone(), duplicate],
            ..UsageRepositorySnapshot::default()
        };
        assert_eq!(
            snapshot.validate(),
            Err(UsageContractError::InvalidSnapshot)
        );

        let scan = UsageSourceScan {
            source: descriptor(HarnessId::Cursor, "sessions"),
            resources: Vec::new(),
            checkpoint: None,
            file_states: vec![first],
            history_start_ms: None,
            observed_at_ms: 2_000,
            full_scan: true,
            changed_paths: Vec::new(),
        };
        assert_eq!(scan.validate(), Err(UsageContractError::InvalidBatch));
    }

    #[test]
    fn file_scan_state_rejects_unbounded_state_count_and_negative_timestamp() {
        let state = file_state(HarnessId::Codex, "sessions", "session.jsonl");
        let mut states = Vec::with_capacity(MAX_USAGE_FILE_SCAN_STATES + 1);
        for index in 0..=MAX_USAGE_FILE_SCAN_STATES {
            let mut state = state.clone();
            state.relative_path = UsageChangedPath::try_new(format!("{index}.jsonl"))
                .unwrap_or_else(|error| panic!("{error}"));
            states.push(state);
        }
        let snapshot = UsageRepositorySnapshot {
            file_states: states,
            ..UsageRepositorySnapshot::default()
        };
        assert_eq!(
            snapshot.validate(),
            Err(UsageContractError::InvalidSnapshot)
        );

        let mut state = file_state(HarnessId::Codex, "sessions", "session.jsonl");
        state.last_scanned_at_ms = -1;
        let snapshot = UsageRepositorySnapshot {
            file_states: vec![state],
            ..UsageRepositorySnapshot::default()
        };
        assert_eq!(
            snapshot.validate(),
            Err(UsageContractError::InvalidSnapshot)
        );
    }
}
