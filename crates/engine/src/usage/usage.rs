//! Cross-harness usage observation contracts and orchestration.

use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt,
    path::PathBuf,
};

use domain::{
    harness::HarnessId,
    identifiers::ResourceId,
    installation::InstallationReceipt,
    resource::{NativeSourceRef, ResourceKind},
};

use crate::applications::OperationResult;
use crate::insights::activity::{
    ActivityContractError, ActivityObservation, MAX_ACTIVITY_OBSERVATIONS_PER_SCAN,
    MAX_SESSION_OBSERVATIONS_PER_SCAN, MAX_SESSION_OFFERS_PER_SCAN, SessionObservation,
    SessionOffer,
};
use crate::operation::OperationContext;

pub const MAX_USAGE_SOURCE_ID_BYTES: usize = 128;
pub const MAX_USAGE_CHANGED_PATHS: usize = 4_096;
pub const MAX_USAGE_CHANGED_PATH_BYTES: usize = 4_096;
pub const MAX_USAGE_CURSOR_BYTES: usize = 256 * 1_024;
/// How many files one source's scans remember their place in.
pub const MAX_USAGE_FILE_SCAN_STATES: usize = 4_096;

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UsageSourceId(String);

impl UsageSourceId {
    pub fn try_new(value: impl Into<String>) -> Result<Self, UsageContractError> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_USAGE_SOURCE_ID_BYTES || value.contains('\0') {
            return Err(UsageContractError::InvalidSourceId);
        }
        Ok(Self(value))
    }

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

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct UsageSourceKey {
    pub harness: HarnessId,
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
    #[must_use]
    pub const fn new(harness: HarnessId, source_id: UsageSourceId) -> Self {
        Self { harness, source_id }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageSupport {
    Supported,
    Unsupported,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceDescriptor {
    pub key: UsageSourceKey,
    pub watch_roots: Vec<PathBuf>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessUsageCatalog {
    pub harness: HarnessId,
    pub support: UsageSupport,
    pub sources: Vec<UsageSourceDescriptor>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageSourceCatalog {
    pub harnesses: Vec<HarnessUsageCatalog>,
}

impl UsageSourceCatalog {
    pub fn sources(&self) -> impl Iterator<Item = &UsageSourceDescriptor> {
        self.harnesses.iter().flat_map(|entry| entry.sources.iter())
    }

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

    #[must_use]
    pub fn as_path(&self) -> &std::path::Path {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceChange {
    pub source: UsageSourceKey,
    pub relative_paths: Vec<UsageChangedPath>,
}

impl UsageSourceChange {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageScanSelection {
    All,
    Harnesses(Vec<HarnessId>),
    Sources(Vec<UsageSourceChange>),
}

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
    #[must_use]
    pub const fn full_scan() -> Self {
        Self {
            selection: UsageScanSelection::All,
        }
    }

    #[must_use]
    pub fn dirty_harnesses(harnesses: impl IntoIterator<Item = HarnessId>) -> Self {
        let mut harnesses = harnesses.into_iter().collect::<Vec<_>>();
        harnesses.sort();
        harnesses.dedup();
        Self {
            selection: UsageScanSelection::Harnesses(harnesses),
        }
    }

    #[must_use]
    pub fn dirty_sources(changes: Vec<UsageSourceChange>) -> Self {
        Self {
            selection: UsageScanSelection::Sources(normalize_source_changes(changes)),
        }
    }

    #[must_use]
    pub const fn selection(&self) -> &UsageScanSelection {
        &self.selection
    }

    #[must_use]
    pub const fn is_full_scan(&self) -> bool {
        matches!(self.selection, UsageScanSelection::All)
    }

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageResourceBinding {
    pub resource_id: ResourceId,
    pub name: String,
    pub slug: String,
    pub entrypoint_path: String,
    pub kind: ResourceKind,
    pub native_sources: Vec<NativeSourceRef>,
    pub installations: Vec<InstallationReceipt>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UsageCoverageReason {
    Bounded,
    SourceMissing,
    SourceUnreadable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UsageSourceCoverage {
    Complete {
        available_since_ms: Option<i64>,
        covered_through_ms: i64,
    },
    Partial {
        available_since_ms: Option<i64>,
        covered_through_ms: Option<i64>,
        reason: UsageCoverageReason,
    },
    Unavailable {
        reason: UsageCoverageReason,
    },
    Unsupported,
}

impl UsageSourceCoverage {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageCheckpoint {
    pub source: UsageSourceKey,
    pub observer_version: u32,
    pub cursor: String,
    pub observing_since_ms: i64,
    pub last_scan_at_ms: Option<i64>,
    pub coverage: UsageSourceCoverage,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct UsageFileScanState {
    pub source: UsageSourceKey,
    pub relative_path: UsageChangedPath,
    pub offset: u64,
    pub device: u64,
    pub inode: u64,
    pub last_scanned_at_ms: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageRepositorySnapshot {
    pub resources: Vec<UsageResourceBinding>,
    pub checkpoints: Vec<UsageCheckpoint>,
    pub file_states: Vec<UsageFileScanState>,
    pub history_start_ms: Option<i64>,
}

impl UsageRepositorySnapshot {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceScan {
    pub source: UsageSourceDescriptor,
    pub resources: Vec<UsageResourceBinding>,
    pub checkpoint: Option<UsageCheckpoint>,
    pub file_states: Vec<UsageFileScanState>,
    pub history_start_ms: Option<i64>,
    pub observed_at_ms: i64,
    pub full_scan: bool,
    pub changed_paths: Vec<UsageChangedPath>,
}

impl UsageSourceScan {
    pub fn validate(&self) -> Result<(), UsageContractError> {
        validate_file_scan_states(&self.file_states, Some(&self.source.key))
            .map_err(|_| UsageContractError::InvalidBatch)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageObservationBatch {
    pub source: UsageSourceKey,
    pub observations: Vec<ActivityObservation>,
    pub sessions: Vec<SessionObservation>,
    pub offers: Vec<SessionOffer>,
    pub checkpoint: UsageCheckpoint,
    pub file_states: Vec<UsageFileScanState>,
    pub resume_recommended: bool,
}

impl UsageObservationBatch {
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
        Ok(())
    }
}

fn validate_file_scan_states(
    states: &[UsageFileScanState],
    expected_source: Option<&UsageSourceKey>,
) -> Result<(), UsageContractError> {
    let mut per_source = HashMap::<_, usize>::new();
    if states.iter().any(|state| {
        let count = per_source.entry(&state.source).or_default();
        *count += 1;
        *count > MAX_USAGE_FILE_SCAN_STATES
            || expected_source.is_some_and(|source| source != &state.source)
            || state.last_scanned_at_ms < 0
            || i64::try_from(state.offset).is_err()
            || i64::try_from(state.device).is_err()
            || i64::try_from(state.inode).is_err()
    }) {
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

pub trait UsageRepository: Send {
    type Error: Error + Send + Sync + 'static;

    fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error>;

    fn commit_usage_batch(&mut self, batch: &UsageObservationBatch) -> Result<usize, Self::Error>;
}

pub trait UsageEvidenceGateway: Send + Sync {
    type Error: Error + Send + Sync + 'static;

    fn source_catalog(&self) -> UsageSourceCatalog;

    fn observe(&self, scan: &UsageSourceScan) -> Result<UsageObservationBatch, Self::Error>;
}

/// One source failure that did not prevent other sources from completing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageSourceFailure {
    pub source: UsageSourceKey,
    pub message: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct UsageObservationRun {
    pub observations_recorded: usize,
    pub sources_attempted: usize,
    pub failures: Vec<UsageSourceFailure>,
    pub pending_sources: Vec<UsageSourceChange>,
    pub state_changed: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum UsageObservationApplicationError<R> {
    #[error("usage contract failed: {0}")]
    Contract(#[source] UsageContractError),
    #[error("usage repository failed: {0}")]
    Repository(#[source] R),
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum UsageContractError {
    #[error("usage source identity is invalid")]
    InvalidSourceId,
    #[error("usage changed path is invalid")]
    InvalidChangedPath,
    #[error("too many usage changed paths")]
    TooManyChangedPaths,
    #[error("usage source catalog is inconsistent")]
    InvalidCatalog,
    #[error("usage observation batch is inconsistent")]
    InvalidBatch,
    #[error("usage repository snapshot is invalid")]
    InvalidSnapshot,
    #[error("{0}")]
    Observation(#[from] ActivityContractError),
}

pub struct UsageObservationApplication<R, G> {
    repository: R,
    gateway: G,
}

impl<R, G> UsageObservationApplication<R, G>
where
    R: UsageRepository,
    G: UsageEvidenceGateway,
{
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
            // A batch that breaks the contract fails its source as an unreadable one does, so
            // the sources after it are still scanned.
            let observed = match self.gateway.observe(&scan) {
                Ok(batch) => batch
                    .validate()
                    .map(|()| batch)
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let batch = match observed {
                Ok(batch) => batch,
                Err(message) => {
                    run.failures.push(UsageSourceFailure {
                        source: source.key.clone(),
                        message: bounded_error_message(&message),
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

const MAX_CATALOG_HARNESSES: usize = 64;

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::sync::{Arc, Mutex, PoisonError};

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
        commits: Arc<Mutex<Vec<UsageSourceCoverage>>>,
    }

    impl UsageRepository for TestRepository {
        type Error = std::io::Error;

        fn load_usage_snapshot(&mut self) -> Result<UsageRepositorySnapshot, Self::Error> {
            Ok(UsageRepositorySnapshot::default())
        }

        fn commit_usage_batch(
            &mut self,
            batch: &UsageObservationBatch,
        ) -> Result<usize, Self::Error> {
            self.commits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(batch.checkpoint.coverage.clone());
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

    /// Its first source fails: it can't be read, or its batch breaks the contract.
    enum TestGateway {
        Unreadable,
        InvalidBatch,
    }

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
            let mut file_states = scan.file_states.clone();
            if scan.source.key.source_id.as_str() == "bad" {
                match self {
                    Self::Unreadable => {
                        return Err(std::io::Error::other("fixture source failed"));
                    }
                    Self::InvalidBatch => file_states.push(UsageFileScanState {
                        inode: u64::MAX,
                        ..file_state(HarnessId::Codex, "bad", "rollout.jsonl")
                    }),
                }
            }
            Ok(UsageObservationBatch {
                source: scan.source.key.clone(),
                observations: Vec::new(),
                sessions: Vec::new(),
                offers: Vec::new(),
                file_states,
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

    const MERGED_SOURCES: [(HarnessId, &str); 4] = [
        (HarnessId::Codex, "a"),
        (HarnessId::Codex, "b"),
        (HarnessId::ClaudeCode, "a"),
        (HarnessId::ClaudeCode, "b"),
    ];

    fn scan_requests() -> impl Strategy<Value = ActivityScanRequest> {
        let change = (
            proptest::sample::select(&MERGED_SOURCES[..]),
            proptest::collection::btree_set(0..4_u8, 0..3),
        )
            .prop_map(|((harness, id), paths)| {
                let paths = paths.into_iter().map(|path| {
                    UsageChangedPath::try_new(format!("{path}.jsonl"))
                        .unwrap_or_else(|error| panic!("{error}"))
                });
                UsageSourceChange::new(source(harness, id), paths)
                    .unwrap_or_else(|error| panic!("{error}"))
            });
        prop_oneof![
            1 => Just(ActivityScanRequest::full_scan()),
            2 => proptest::sample::subsequence(vec![HarnessId::Codex, HarnessId::ClaudeCode], 0..=2)
                .prop_map(ActivityScanRequest::dirty_harnesses),
            4 => proptest::collection::vec(change, 0..4)
                .prop_map(ActivityScanRequest::dirty_sources),
        ]
    }

    fn merged(left: &ActivityScanRequest, right: &ActivityScanRequest) -> ActivityScanRequest {
        let mut merged = left.clone();
        merged.merge(right.clone());
        merged
    }

    proptest! {
        /// No changed paths for a selected source means all of it is scanned.
        #[test]
        fn a_merged_scan_covers_both_requests_in_any_order(
            first in scan_requests(),
            second in scan_requests(),
            third in scan_requests(),
        ) {
            let both = merged(&first, &second);
            prop_assert_eq!(&both, &merged(&second, &first));
            prop_assert_eq!(merged(&both, &third), merged(&first, &merged(&second, &third)));
            prop_assert_eq!(both.is_full_scan(), first.is_full_scan() || second.is_full_scan());

            for (harness, id) in MERGED_SOURCES {
                let key = source(harness, id);
                for request in [&first, &second] {
                    if !request.selects(&key) {
                        continue;
                    }
                    prop_assert!(both.selects(&key));
                    let scanned = both.changed_paths(&key);
                    let asked = request.changed_paths(&key);
                    prop_assert!(
                        scanned.is_empty()
                            || (!asked.is_empty()
                                && asked.iter().all(|path| scanned.contains(path)))
                    );
                }
            }
        }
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
        request.merge(ActivityScanRequest::dirty_sources(vec![change(0..1)]));
        assert_eq!(
            request.changed_paths(&key).len(),
            MAX_USAGE_CHANGED_PATHS,
            "paths already selected keep the request exact"
        );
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
        assert_eq!(
            UsageChangedPath::try_new("../session.jsonl"),
            Err(UsageContractError::InvalidChangedPath)
        );
        assert_eq!(
            UsageChangedPath::try_new("/tmp/session.jsonl"),
            Err(UsageContractError::InvalidChangedPath)
        );
    }

    #[test]
    fn catalog_distinguishes_unsupported_from_empty_supported_sources()
    -> Result<(), UsageContractError> {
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
        catalog.validate()?;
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
        Ok(())
    }

    #[test]
    fn source_failure_does_not_block_another_harness() {
        for (gateway, message) in [
            (TestGateway::Unreadable, "fixture source failed".to_owned()),
            (
                TestGateway::InvalidBatch,
                UsageContractError::InvalidBatch.to_string(),
            ),
        ] {
            let commits = Arc::<Mutex<Vec<_>>>::default();
            let mut application = UsageObservationApplication::new(
                TestRepository {
                    commits: Arc::clone(&commits),
                },
                gateway,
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
            assert_eq!(run.failures[0].message, message);
            let commits = commits
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            assert_eq!(commits.len(), 2);
            assert_eq!(
                commits
                    .iter()
                    .filter(|coverage| **coverage
                        == UsageSourceCoverage::Unavailable {
                            reason: UsageCoverageReason::SourceUnreadable
                        })
                    .count(),
                1,
                "what the failed source keeps says why it has no coverage: {commits:?}"
            );
        }
    }

    #[test]
    fn cancelled_observation_stops_before_committing_any_source() {
        let commits = Arc::<Mutex<Vec<_>>>::default();
        let mut application = UsageObservationApplication::new(
            TestRepository {
                commits: Arc::clone(&commits),
            },
            TestGateway::Unreadable,
        );
        let operation = crate::test_support::test_operation();
        operation.cancellation.cancel();

        let run = application
            .observe(&ActivityScanRequest::full_scan(), 1_000, &operation)
            .unwrap_or_else(|error| panic!("{error}"));

        assert!(matches!(run, OperationResult::Cancelled));
        assert_eq!(
            *commits.lock().unwrap_or_else(PoisonError::into_inner),
            Vec::new()
        );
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
    fn file_scan_state_is_source_local_and_carried_through_scan_and_batch()
    -> Result<(), UsageContractError> {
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
        scan.validate()?;
        let batch = UsageObservationBatch {
            source: key,
            observations: Vec::new(),
            sessions: Vec::new(),
            offers: Vec::new(),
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
        batch.validate()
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

    #[test]
    fn a_session_offer_names_its_session_by_digest_never_by_path() -> Result<(), UsageContractError>
    {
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
        batch(&"b".repeat(64)).validate()?;
        assert_eq!(
            batch("project/session.jsonl").validate(),
            Err(UsageContractError::Observation(
                ActivityContractError::InvalidSessionKey
            ))
        );
        Ok(())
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
        let mut snapshot = UsageRepositorySnapshot {
            file_states: states,
            ..UsageRepositorySnapshot::default()
        };
        assert_eq!(
            snapshot.validate(),
            Err(UsageContractError::InvalidSnapshot)
        );

        // The limit is each source's own.
        if let Some(last) = snapshot.file_states.last_mut() {
            last.source = source(HarnessId::ClaudeCode, "sessions");
        }
        assert_eq!(snapshot.validate(), Ok(()));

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
