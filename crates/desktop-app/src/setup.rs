use domain::{
    discovery::{
        DiscoveryCandidate, DiscoveryDiagnosticKind, DiscoveryReport, DiscoveryScan,
        DiscoveryStatus, ReconciliationSummary,
    },
    harness::HarnessId,
};
use std::collections::{HashMap, HashSet};

// Normal Libraries fit in one transaction. Split only very large inventories so
// queued work and copied bundle bytes remain bounded.
const AUTO_ADOPTION_BATCH_SIZE: usize = 512;
const AUTO_ADOPTION_BATCH_BYTES: u64 = 32 * 1024 * 1024;

/// What Setup shows: a view of [`SetupPhase`] without its data.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupState {
    Scanning,
    Ready,
    Adopting,
    Complete,
    Skipped,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupAction {
    Retry,
    ReturnToLibrary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupHarnessSummary {
    pub(crate) harness: HarnessId,
    pub(crate) found_count: u64,
    pub(crate) safe_to_add_count: u64,
    pub(crate) needs_review_count: u64,
    pub(crate) already_in_library_count: u64,
}

impl SetupHarnessSummary {
    pub(crate) fn name(&self) -> &'static str {
        runtime::harness_catalog::display_name(self.harness)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SetupScanSummary {
    pub harnesses: Vec<SetupHarnessSummary>,
    pub found_count: u64,
    pub safe_to_add_count: u64,
    pub needs_review_count: u64,
    pub already_in_library_count: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DiscoveryDisposition {
    SafeToAdd,
    AlreadyInLibrary,
    NeedsReview,
}

impl DiscoveryDisposition {
    const fn for_status(status: DiscoveryStatus) -> Self {
        match status {
            DiscoveryStatus::New | DiscoveryStatus::Updated | DiscoveryStatus::Conflict => {
                Self::SafeToAdd
            }
            DiscoveryStatus::Adopted | DiscoveryStatus::Superseded => Self::AlreadyInLibrary,
            DiscoveryStatus::Invalid | DiscoveryStatus::Blocked => Self::NeedsReview,
        }
    }
}

impl SetupScanSummary {
    /// Builds the setup summary used by the onboarding route from the engine discovery report.
    pub fn from_discovery_report(report: &DiscoveryReport) -> Self {
        let mut by_harness = HashMap::<HarnessId, SetupHarnessSummary>::new();
        for item in &report.items {
            let disposition = DiscoveryDisposition::for_status(item.status);
            let harnesses = item
                .locations
                .iter()
                .map(|location| location.harness)
                .collect::<HashSet<_>>();
            for harness in harnesses {
                let summary = by_harness.entry(harness).or_insert(SetupHarnessSummary {
                    harness,
                    found_count: 0,
                    safe_to_add_count: 0,
                    needs_review_count: 0,
                    already_in_library_count: 0,
                });
                summary.found_count = summary.found_count.saturating_add(1);
                match disposition {
                    DiscoveryDisposition::SafeToAdd => {
                        summary.safe_to_add_count = summary.safe_to_add_count.saturating_add(1);
                    }
                    DiscoveryDisposition::AlreadyInLibrary => {
                        summary.already_in_library_count =
                            summary.already_in_library_count.saturating_add(1);
                    }
                    DiscoveryDisposition::NeedsReview => {
                        summary.needs_review_count = summary.needs_review_count.saturating_add(1);
                    }
                }
            }
        }
        let mut harnesses = by_harness.into_values().collect::<Vec<_>>();
        harnesses.sort_by_key(SetupHarnessSummary::name);
        Self {
            harnesses,
            found_count: u64::try_from(report.items.len()).unwrap_or(u64::MAX),
            safe_to_add_count: count_disposition(report, DiscoveryDisposition::SafeToAdd),
            needs_review_count: count_disposition(report, DiscoveryDisposition::NeedsReview),
            already_in_library_count: count_disposition(
                report,
                DiscoveryDisposition::AlreadyInLibrary,
            ),
        }
    }

    pub(crate) const fn has_resources(&self) -> bool {
        self.found_count > 0
    }
}

fn count_disposition(report: &DiscoveryReport, expected: DiscoveryDisposition) -> u64 {
    report
        .items
        .iter()
        .filter(|item| DiscoveryDisposition::for_status(item.status) == expected)
        .count()
        .try_into()
        .unwrap_or(u64::MAX)
}

/// Why automatic adoption set a discovered copy aside. The detail is logged where the failure
/// is observed; setup only needs to know the copy was not added.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupAdoptionFailureReason {
    /// The Library refused this copy while adopting its batch.
    Rejected,
    /// The adoption batch as a whole did not complete, so none of its copies were added.
    BatchFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupAdoptionFailure {
    pub candidate_id: String,
    pub reason: SetupAdoptionFailureReason,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupAdoptionOutcome {
    pub remaining_review_count: u64,
    pub failed_candidates: Vec<SetupAdoptionFailure>,
}

impl From<&ReconciliationSummary> for SetupAdoptionOutcome {
    fn from(summary: &ReconciliationSummary) -> Self {
        Self {
            remaining_review_count: summary.attention_count,
            failed_candidates: Vec::new(),
        }
    }
}

/// Why a setup scan or adoption did not complete. Presentation decides the copy.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum SetupError {
    /// The Library could not be opened for the scan.
    #[error("library could not be opened: {0}")]
    LibraryUnavailable(String),
    /// The Library did not admit the source check.
    #[error("source reconciliation could not be queued")]
    ScanNotQueued,
    /// The source check itself failed.
    #[error("source reconciliation failed: {0}")]
    ScanFailed(String),
    /// A Harness could not be scanned at all, so the check did not observe everything: one
    /// entry per folder it could not read.
    #[error("{}", unreadable_message(.0))]
    HarnessUnavailable(Vec<UnreadableHarnessFolder>),
}

/// A Harness folder a source check could not read. What was tracked there is left as it was.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnreadableHarnessFolder {
    pub harness_name: String,
    /// The folder, when the check knows it.
    pub path: Option<std::path::PathBuf>,
}

fn unreadable_message(folders: &[UnreadableHarnessFolder]) -> String {
    folders
        .iter()
        .map(|folder| {
            folder.path.as_ref().map_or_else(
                || format!("{} could not be read", folder.harness_name),
                |path| format!("{} could not read {}", folder.harness_name, path.display()),
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SetupAdoptionProgress {
    pub completed: u64,
    pub total: u64,
}

/// Setup's phase. Only [`SetupSession`]'s transitions move it.
///
/// - `Scanning` waits for the Library's first scan; `Error` is a scan or adoption that failed.
/// - `Ready` has a scan; with anything safe to add, its next scan starts `Adopting`.
/// - `Adopting` owns the adoption's progress and the batch in flight, so leaving it forgets both
///   and a batch answering afterwards moves nothing.
/// - `Skipped` is the person's answer: a scan keeps it, and only a retry the person asks for
///   leaves it. `Complete` is not held: a scan with anything safe to add returns to `Ready`, and
///   adoption starts again.
#[derive(Clone, Debug, Eq, PartialEq)]
enum SetupPhase {
    Scanning,
    Ready,
    Adopting(Adoption),
    Complete,
    Skipped,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Adoption {
    progress: SetupAdoptionProgress,
    /// The batch in flight; its answer carries this identity.
    batch_id: AdoptionBatch,
    /// Candidate id to the source fingerprint of the batch in flight; empty between batches.
    batch: HashMap<String, String>,
}

/// One automatic adoption batch's identity. Only the answer carrying the current batch's
/// identity applies, so a batch left behind by Skip or a retry never settles a newer batch over
/// the same copies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AdoptionBatch(u64);

pub struct SetupSession {
    phase: SetupPhase,
    summary: SetupScanSummary,
    scan: Option<DiscoveryScan>,
    source_scan_requested: bool,
    source_scan_last_checked: Option<String>,
    source_scan_error: Option<SetupError>,
    /// Candidate id to the source fingerprint whose automatic adoption failed, and why.
    auto_adoption_failures: HashMap<String, (String, SetupAdoptionFailureReason)>,
    /// The last batch identity handed out.
    last_batch: u64,
    /// A first run waits for the person to choose the harnesses and the plugin name: adding a
    /// copy to the Library delivers it to every enabled harness, so nothing is added before.
    awaiting_choices: bool,
    /// Setup has completed once: the person no longer waits on adoption, so what later scans
    /// find is added in the background.
    settled: bool,
}

impl SetupSession {
    #[must_use]
    pub fn restored(completed: bool, skipped: bool) -> Self {
        let phase = if completed {
            SetupPhase::Complete
        } else if skipped {
            SetupPhase::Skipped
        } else {
            SetupPhase::Scanning
        };
        Self {
            phase,
            summary: SetupScanSummary::default(),
            scan: None,
            source_scan_requested: false,
            source_scan_last_checked: None,
            source_scan_error: None,
            auto_adoption_failures: HashMap::new(),
            last_batch: 0,
            awaiting_choices: false,
            settled: completed,
        }
    }

    /// A first run: it scans at once but adds nothing until [`Self::confirm_choices`].
    #[must_use]
    pub fn first_run() -> Self {
        Self {
            awaiting_choices: true,
            ..Self::restored(false, false)
        }
    }

    /// Whether adding waits for the person's choices.
    #[must_use]
    pub const fn awaiting_choices(&self) -> bool {
        self.awaiting_choices
    }

    /// Whether Setup has completed once, so adoption runs in the background and may wait for
    /// scans to pause; before that, the person is waiting on it.
    #[must_use]
    pub const fn is_settled(&self) -> bool {
        self.settled
    }

    /// The person chose the harnesses and the plugin name, so found copies may be added.
    pub const fn confirm_choices(&mut self) {
        self.awaiting_choices = false;
    }

    /// Setup resumes after a skip, so adding waits for the choices again.
    pub const fn await_choices(&mut self) {
        self.awaiting_choices = true;
    }

    #[must_use]
    pub const fn state(&self) -> SetupState {
        match self.phase {
            SetupPhase::Scanning => SetupState::Scanning,
            SetupPhase::Ready => SetupState::Ready,
            SetupPhase::Adopting(_) => SetupState::Adopting,
            SetupPhase::Complete => SetupState::Complete,
            SetupPhase::Skipped => SetupState::Skipped,
            SetupPhase::Error => SetupState::Error,
        }
    }

    #[must_use]
    pub const fn summary(&self) -> &SetupScanSummary {
        &self.summary
    }

    #[must_use]
    pub const fn primary_action(&self) -> Option<SetupAction> {
        match self.state() {
            SetupState::Scanning | SetupState::Adopting => None,
            SetupState::Ready | SetupState::Complete | SetupState::Skipped => {
                Some(SetupAction::ReturnToLibrary)
            }
            SetupState::Error => Some(SetupAction::Retry),
        }
    }

    #[must_use]
    pub const fn source_scan_requested(&self) -> bool {
        self.source_scan_requested
    }

    #[must_use]
    pub const fn source_scan_last_checked(&self) -> Option<&String> {
        self.source_scan_last_checked.as_ref()
    }

    #[must_use]
    pub const fn source_scan_error(&self) -> Option<&SetupError> {
        self.source_scan_error.as_ref()
    }

    /// The latest source scan, which holds every observed native copy.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub const fn scan(&self) -> Option<&DiscoveryScan> {
        self.scan.as_ref()
    }

    /// The folders where the last scan skipped broken links, each with how many, by folder. A
    /// broken link at a tracked source's place is not here: that source is Missing.
    #[must_use]
    pub fn broken_link_folders(&self) -> Vec<(std::path::PathBuf, usize)> {
        let mut folders = std::collections::BTreeMap::<std::path::PathBuf, usize>::new();
        let links = self.scan.iter().flat_map(|scan| {
            scan.report
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.kind == DiscoveryDiagnosticKind::BrokenSymlink)
        });
        for folder in links
            .filter_map(|diagnostic| diagnostic.path.as_deref())
            .filter_map(std::path::Path::parent)
        {
            *folders.entry(folder.to_path_buf()).or_default() += 1;
        }
        folders.into_iter().collect()
    }

    /// A skill the last scan found that is in the Library or being added, for Setup's
    /// "Try it" line: the first by slug, so it stays the same between renders.
    #[must_use]
    pub fn sample_skill(&self) -> Option<&str> {
        self.scan
            .as_ref()?
            .report
            .items
            .iter()
            .filter(|item| {
                item.kind == domain::resource::ResourceKind::Skill
                    && DiscoveryDisposition::for_status(item.status)
                        != DiscoveryDisposition::NeedsReview
            })
            .map(|item| item.slug.as_str())
            .min()
    }

    #[must_use]
    pub const fn adoption_progress(&self) -> Option<SetupAdoptionProgress> {
        match &self.phase {
            SetupPhase::Adopting(adoption) => Some(adoption.progress),
            _ => None,
        }
    }

    fn begin_scan(&mut self) {
        self.phase = SetupPhase::Scanning;
        self.source_scan_error = None;
        self.auto_adoption_failures.clear();
    }

    /// The Library is being left. Its scan, counts, check time, errors and adoption go with it,
    /// so nothing of them reaches the next Library. `Complete` and `Skipped` hold; any other
    /// phase waits for the next Library's scan.
    pub fn switch_library(&mut self) {
        if !matches!(self.phase, SetupPhase::Complete | SetupPhase::Skipped) {
            self.phase = SetupPhase::Scanning;
        }
        self.summary = SetupScanSummary::default();
        self.scan = None;
        self.source_scan_requested = false;
        self.source_scan_last_checked = None;
        self.source_scan_error = None;
        self.auto_adoption_failures.clear();
    }

    pub fn begin_source_scan(&mut self, requested: bool) {
        self.source_scan_requested = requested;
        self.source_scan_error = None;
    }

    pub fn receive_scan(
        &mut self,
        scan: Option<DiscoveryScan>,
        result: Result<SetupScanSummary, SetupError>,
    ) {
        self.source_scan_requested = false;
        match result {
            Ok(summary) => {
                let incomplete = scan.as_ref().is_some_and(|scan| {
                    scan.report
                        .diagnostics
                        .iter()
                        .any(domain::discovery::DiscoveryDiagnostic::is_incomplete_observation)
                });
                let mut unobserved_error = None;
                let suppressed_failure = if let Some(mut scan) = scan {
                    // A scan that could not read part of a harness folder may not have seen every
                    // candidate, so it keeps earlier adoption failures rather than forgetting
                    // them. A skipped broken link leaves the observation complete.
                    if !incomplete {
                        self.auto_adoption_failures
                            .retain(|candidate_id, (fingerprint, _)| {
                                scan.candidates.iter().any(|candidate| {
                                    candidate.item.id == *candidate_id
                                        && candidate.item.fingerprint == *fingerprint
                                })
                            });
                    }
                    let suppressed_failure = self.suppress_auto_adoption_failures(&mut scan);
                    // Skipped items (an untracked broken link, a special file) are not a failed
                    // check and are not shown: the scan still ran, and the log names them.
                    let mut unobserved = Vec::<UnreadableHarnessFolder>::new();
                    for diagnostic in &scan.report.diagnostics {
                        if let DiscoveryDiagnosticKind::DiscoveryUnavailable {
                            harness_name, ..
                        } = &diagnostic.kind
                        {
                            let folder = UnreadableHarnessFolder {
                                harness_name: harness_name.clone(),
                                path: diagnostic.path.clone(),
                            };
                            if !unobserved.contains(&folder) {
                                unobserved.push(folder);
                            }
                        }
                    }
                    // A Harness that could not be scanned at all is a failed refresh: the check
                    // did not observe everything, so it is not recorded as the last check.
                    unobserved_error = (!unobserved.is_empty())
                        .then_some(SetupError::HarnessUnavailable(unobserved));
                    if unobserved_error.is_none() {
                        self.source_scan_last_checked = Some(scan.report.scanned_at.clone());
                    }
                    release_unaddable_bytes(&mut scan);
                    self.scan = Some(scan);
                    suppressed_failure
                } else {
                    false
                };
                let summary = if suppressed_failure {
                    self.scan.as_ref().map_or(summary, |scan| {
                        SetupScanSummary::from_discovery_report(&scan.report)
                    })
                } else {
                    summary
                };
                // An adoption in progress keeps its phase until its batches finish, and Skip holds.
                if !matches!(self.phase, SetupPhase::Adopting(_) | SetupPhase::Skipped) {
                    self.phase = if summary.safe_to_add_count == 0 && summary.has_resources() {
                        SetupPhase::Complete
                    } else {
                        SetupPhase::Ready
                    };
                }
                self.settled |= self.phase == SetupPhase::Complete;
                self.summary = summary;
                self.source_scan_error = unobserved_error;
            }
            Err(error) => {
                self.source_scan_error = Some(error);
                if self.phase == SetupPhase::Scanning {
                    self.phase = SetupPhase::Error;
                }
            }
        }
    }

    /// Whether an automatic adoption batch is in flight.
    #[must_use]
    pub fn is_auto_adopting(&self) -> bool {
        matches!(&self.phase, SetupPhase::Adopting(adoption) if !adoption.batch.is_empty())
    }

    /// Starts the next batch: from `Ready` with anything safe to add, or from `Adopting` between
    /// batches. Any other phase, `Skipped` included, starts nothing, and so does a first run
    /// still waiting for the person's choices.
    pub fn begin_auto_adoption(&mut self) -> Option<Vec<DiscoveryCandidate>> {
        if self.awaiting_choices {
            return None;
        }
        match &self.phase {
            SetupPhase::Ready if self.summary.safe_to_add_count > 0 => {}
            SetupPhase::Adopting(adoption) if adoption.batch.is_empty() => {}
            _ => return None,
        }
        let candidates = self.scan.as_ref()?.candidates.iter().filter(|candidate| {
            DiscoveryDisposition::for_status(candidate.item.status)
                == DiscoveryDisposition::SafeToAdd
                && self
                    .auto_adoption_failures
                    .get(&candidate.item.id)
                    .is_none_or(|(fingerprint, _)| fingerprint != &candidate.item.fingerprint)
        });
        let mut batch_bytes = 0_u64;
        let mut batch_started = false;
        let candidates = candidates
            .take(AUTO_ADOPTION_BATCH_SIZE)
            .take_while(|candidate| {
                // Discovery records the verified byte length of every bundle file.
                let candidate_bytes = candidate
                    .item
                    .files
                    .iter()
                    .fold(0_u64, |total, file| total.saturating_add(file.size));
                let next_bytes = batch_bytes.saturating_add(candidate_bytes);
                // One large bundle must still make progress on its own.
                if batch_started && next_bytes > AUTO_ADOPTION_BATCH_BYTES {
                    return false;
                }
                batch_started = true;
                batch_bytes = next_bytes;
                true
            })
            .cloned()
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return None;
        }
        let batch = candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.item.id.clone(),
                    candidate.item.fingerprint.clone(),
                )
            })
            .collect();
        self.last_batch = self.last_batch.wrapping_add(1);
        let batch_id = AdoptionBatch(self.last_batch);
        match &mut self.phase {
            SetupPhase::Adopting(adoption) => {
                adoption.batch_id = batch_id;
                adoption.batch = batch;
            }
            phase => {
                *phase = SetupPhase::Adopting(Adoption {
                    progress: SetupAdoptionProgress {
                        completed: 0,
                        total: self.summary.safe_to_add_count,
                    },
                    batch_id,
                    batch,
                });
            }
        }
        Some(candidates)
    }

    /// The batch in flight, which its answer to [`Self::finish_auto_adoption_batch`] names.
    #[must_use]
    pub fn adoption_batch(&self) -> Option<AdoptionBatch> {
        match &self.phase {
            SetupPhase::Adopting(adoption) if !adoption.batch.is_empty() => Some(adoption.batch_id),
            _ => None,
        }
    }

    /// The batch in flight, or an identity no batch has, for tests that answer directly.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn current_adoption_batch(&self) -> AdoptionBatch {
        self.adoption_batch().unwrap_or(AdoptionBatch(0))
    }

    /// `batch` was never submitted: adoption stops, with what is left to add still `Ready`.
    /// Returns whether `batch` was the batch in flight; an older one changes nothing.
    pub fn cancel_auto_adoption(&mut self, batch: AdoptionBatch) -> bool {
        if self.adoption_batch() != Some(batch) {
            return false;
        }
        self.phase = if self.summary.safe_to_add_count > 0 {
            SetupPhase::Ready
        } else {
            self.settled = true;
            SetupPhase::Complete
        };
        true
    }

    pub fn fail_scan(&mut self) {
        self.source_scan_requested = false;
        self.phase = SetupPhase::Error;
    }

    pub fn finish_auto_adoption_batch(
        &mut self,
        batch_id: AdoptionBatch,
        candidate_ids: &[String],
        result: Result<SetupAdoptionOutcome, SetupError>,
    ) {
        // Only the batch in flight answers, by its identity; one left behind by Skip, a retry
        // or a switch moves nothing, even when a newer batch holds the same copies.
        let SetupPhase::Adopting(adoption) = &mut self.phase else {
            return;
        };
        if adoption.batch_id != batch_id {
            return;
        }
        let batch_fingerprints = candidate_ids
            .iter()
            .filter_map(|candidate_id| adoption.batch.remove_entry(candidate_id))
            .collect::<HashMap<_, _>>();
        if batch_fingerprints.is_empty() {
            return;
        }
        adoption.progress.completed = adoption
            .progress
            .completed
            .saturating_add(batch_fingerprints.len() as u64)
            .min(adoption.progress.total);
        let batch_pending = !adoption.batch.is_empty();
        let mut auto_adoption_failures = Vec::new();
        if let Ok(outcome) = &result
            && let Some(scan) = self.scan.as_mut()
        {
            for candidate in &mut scan.candidates {
                if DiscoveryDisposition::for_status(candidate.item.status)
                    != DiscoveryDisposition::SafeToAdd
                    || batch_fingerprints.get(&candidate.item.id)
                        != Some(&candidate.item.fingerprint)
                {
                    continue;
                }
                if let Some(failure) = outcome
                    .failed_candidates
                    .iter()
                    .find(|failure| failure.candidate_id == candidate.item.id)
                {
                    tracing::debug!(
                        candidate = %candidate.item.id,
                        reason = ?failure.reason,
                        "set aside a discovered copy that could not be added"
                    );
                    auto_adoption_failures.push((
                        candidate.item.id.clone(),
                        candidate.item.fingerprint.clone(),
                        failure.reason,
                    ));
                    candidate.item.status = DiscoveryStatus::Blocked;
                } else {
                    self.auto_adoption_failures.remove(&candidate.item.id);
                    candidate.item.status = DiscoveryStatus::Adopted;
                    candidate.item.diagnostics.clear();
                }
            }
        }
        for (candidate_id, fingerprint, reason) in auto_adoption_failures {
            self.auto_adoption_failures
                .insert(candidate_id, (fingerprint, reason));
        }
        if let Some(scan) = self.scan.as_mut() {
            release_unaddable_bytes(scan);
        }

        let remaining_safe_count = self.scan.as_ref().map_or(0, |scan| {
            scan.candidates
                .iter()
                .filter(|candidate| {
                    DiscoveryDisposition::for_status(candidate.item.status)
                        == DiscoveryDisposition::SafeToAdd
                })
                .count() as u64
        });
        if result.is_ok() && (remaining_safe_count > 0 || batch_pending) {
            self.summary.safe_to_add_count = remaining_safe_count;
            self.summary.needs_review_count = self.current_review_count();
            return;
        }

        match result {
            Ok(outcome) => {
                self.summary.safe_to_add_count = 0;
                self.summary.needs_review_count = outcome
                    .remaining_review_count
                    .max(self.current_review_count());
                self.phase = SetupPhase::Complete;
                self.settled = true;
            }
            Err(_) => self.phase = SetupPhase::Error,
        }
    }

    fn current_review_count(&self) -> u64 {
        self.scan.as_ref().map_or(0, |scan| {
            scan.candidates
                .iter()
                .filter(|candidate| {
                    DiscoveryDisposition::for_status(candidate.item.status)
                        == DiscoveryDisposition::NeedsReview
                })
                .count() as u64
        })
    }

    fn suppress_auto_adoption_failures(&self, scan: &mut DiscoveryScan) -> bool {
        let mut suppressed = false;
        for candidate in &mut scan.candidates {
            let Some((fingerprint, reason)) = self.auto_adoption_failures.get(&candidate.item.id)
            else {
                continue;
            };
            if fingerprint != &candidate.item.fingerprint
                || DiscoveryDisposition::for_status(candidate.item.status)
                    != DiscoveryDisposition::SafeToAdd
            {
                continue;
            }
            tracing::debug!(
                candidate = %candidate.item.id,
                reason = ?reason,
                "kept an unchanged copy aside after its automatic addition failed"
            );
            candidate.item.status = DiscoveryStatus::Blocked;
            suppressed = true;
        }
        if suppressed {
            scan.report.items = scan
                .candidates
                .iter()
                .map(|candidate| candidate.item.clone())
                .collect();
        }
        suppressed
    }

    /// Why the automatic addition of this candidate's current source revision failed.
    #[cfg(test)]
    pub(crate) fn adoption_failure(
        &self,
        candidate_id: &str,
    ) -> Option<SetupAdoptionFailureReason> {
        self.auto_adoption_failures
            .get(candidate_id)
            .map(|(_, reason)| *reason)
    }

    /// Skip holds: a batch in flight is forgotten, and later scans keep `Skipped`.
    pub fn skip(&mut self) {
        self.phase = SetupPhase::Skipped;
    }

    pub fn retry(&mut self) {
        self.begin_scan();
    }

    pub fn complete_without_resources(&mut self) -> bool {
        let complete = self.phase == SetupPhase::Ready && !self.summary.has_resources();
        if complete {
            self.phase = SetupPhase::Complete;
            self.settled = true;
        }
        complete
    }
}

/// Drops the file bytes of every candidate that is not safe to add. Setup counts and shows
/// candidates from their metadata; only a safe-to-add candidate is ever submitted for adoption,
/// and a candidate leaves that state only for good within a scan.
fn release_unaddable_bytes(scan: &mut DiscoveryScan) {
    for candidate in &mut scan.candidates {
        if !candidate.files.is_empty()
            && DiscoveryDisposition::for_status(candidate.item.status)
                != DiscoveryDisposition::SafeToAdd
        {
            candidate.files = std::sync::Arc::from([]);
        }
    }
}

/// Discovery scans for tests here and in other crates.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::{DiscoveryCandidate, DiscoveryScan};
    use domain::discovery::{DiscoveredResource, DiscoveryReport, DiscoveryStatus};
    use domain::resource::ResourceKind;

    /// A scan holding one agent `id`.
    #[must_use]
    pub fn agent_scan(id: &str) -> DiscoveryScan {
        let item = DiscoveredResource {
            id: id.into(),
            name: id.into(),
            slug: id.into(),
            description: "An invalid agent".into(),
            kind: ResourceKind::Agent,
            entrypoint_path: format!("{id}.md"),
            fingerprint: "fingerprint-a".into(),
            status: DiscoveryStatus::New,
            files: Vec::new(),
            locations: Vec::new(),
            diagnostics: Vec::new(),
            linked_resource_id: None,
        };
        DiscoveryScan {
            report: DiscoveryReport {
                scanned_at: "2026-08-20T00:00:00Z".into(),
                items: vec![item.clone()],
                diagnostics: Vec::new(),
                excluded_surfaces: Vec::new(),
            },
            candidates: vec![DiscoveryCandidate {
                item,
                files: Vec::new().into(),
                metadata_repair: None,
                invocation_policy: domain::resource::InvocationPolicy::default(),
            }],
        }
    }
}

#[cfg(test)]
#[path = "setup_tests.rs"]
mod tests;
