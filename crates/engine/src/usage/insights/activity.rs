//! Resource activity contracts, read models, and aggregation.

use std::collections::HashSet;

use domain::{harness::HarnessId, identifiers::ResourceId, resource::Scope};

use crate::usage::UsageSourceId;

/// Maximum detailed daily buckets admitted from a backend result.
pub const MAX_ACTIVITY_DAY_BUCKETS: usize = 366;
/// Maximum activity events accepted from one bounded harness scan.
pub const MAX_ACTIVITY_OBSERVATIONS_PER_SCAN: usize = 100_000;
/// Maximum bytes in one adapter event key.
pub const MAX_ACTIVITY_EVENT_KEY_BYTES: usize = 512;
/// Maximum bytes in one adapter detection-method label.
pub const MAX_ACTIVITY_DETECTION_METHOD_BYTES: usize = 128;
/// Maximum bytes in one optional activity bundle digest.
pub const MAX_ACTIVITY_BUNDLE_DIGEST_BYTES: usize = 512;

/// Bytes in a session key: the lowercase hex SHA-256 digest adapters derive from the source
/// identity and the transcript's relative path.
pub const SESSION_KEY_BYTES: usize = 64;
/// Maximum session observations accepted from one bounded harness scan. An adapter reports at
/// most one per transcript file, and a scan keeps at most this many file states.
pub const MAX_SESSION_OBSERVATIONS_PER_SCAN: usize = crate::usage::MAX_USAGE_FILE_SCAN_STATES;

const MILLIS_PER_DAY: i64 = 24 * 60 * 60 * 1_000;
/// Most distinct Harnesses one activity summary may report (built-in and custom).
const MAX_OBSERVED_HARNESSES: usize = 64;

/// The time range used when calculating an activity summary.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityWindow {
    /// The previous seven 24-hour periods.
    Days7,
    /// The previous thirty 24-hour periods.
    Days30,
    /// The previous ninety 24-hour periods.
    Days90,
    /// All observations retained by the local library.
    #[default]
    Lifetime,
}

impl ActivityWindow {
    /// Returns the inclusive lower timestamp bound for `now_ms`.
    #[must_use]
    pub const fn cutoff_ms(self, now_ms: i64) -> Option<i64> {
        let days = match self {
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::Days90 => 90,
            Self::Lifetime => return None,
        };
        Some(now_ms.saturating_sub(days * 24 * 60 * 60 * 1_000))
    }

    /// Returns whether an observation timestamp belongs to this window.
    #[must_use]
    pub fn contains(self, observed_at_ms: i64, now_ms: i64) -> bool {
        observed_at_ms <= now_ms
            && self
                .cutoff_ms(now_ms)
                .is_none_or(|cutoff| observed_at_ms >= cutoff)
    }
}

/// Whether a load was explicitly or indirectly identified by an adapter.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityConfidence {
    /// The adapter found direct evidence that this resource was loaded.
    Confirmed,
    /// The adapter found stable local evidence that strongly maps to this resource.
    Inferred,
}

/// Bounded coverage metadata for an activity summary.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityCoverageStatus {
    /// The observer covered the requested period without hitting a configured bound.
    Complete,
    /// The observer found usable evidence but a bound or retention boundary left gaps.
    Partial,
    /// No authoritative observer result is currently available.
    #[default]
    Unavailable,
}

/// Bounded coverage metadata for an activity summary.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActivityCoverage {
    /// Whether a zero or count represents complete, partial, or unavailable evidence.
    pub status: ActivityCoverageStatus,
    /// Harnesses that contributed at least one observation in the selected window.
    pub observed_harnesses: Vec<HarnessId>,
    /// Number of observations with direct evidence.
    pub confirmed_loads: u64,
    /// Number of observations with inferred evidence.
    pub inferred_loads: u64,
}

/// One metadata-only observation of a Resource activation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityObservation {
    /// Idempotency key supplied by the adapter.
    pub event_key: String,
    /// Resource identified by the observation.
    pub resource_id: ResourceId,
    /// Harness that supplied the evidence.
    pub harness: HarnessId,
    /// Exact adapter source that supplied the evidence.
    pub source_id: UsageSourceId,
    /// Optional scope in which the resource was loaded.
    pub scope: Option<Scope>,
    /// UTC epoch timestamp in milliseconds.
    pub observed_at_ms: i64,
    /// Resource revision observed at load time, when available.
    pub bundle_digest: Option<String>,
    /// Evidence quality.
    pub confidence: ActivityConfidence,
    /// Bounded adapter-owned method label, such as `session-record`.
    pub detection_method: String,
    /// Estimated rendered instruction tokens, when a matching footprint was available.
    pub instruction_tokens: Option<u64>,
}

/// One metadata-only observation that a top-level harness session started.
///
/// It carries no transcript content, prompt, or path: the key is a digest of the source identity
/// and the transcript's relative path, so rescanning the same transcript yields the same key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionObservation {
    /// Idempotency key: lowercase hex SHA-256 of `source_id \0 relative_path`.
    pub session_key: String,
    /// Harness that ran the session.
    pub harness: HarnessId,
    /// Exact adapter source whose transcript recorded the session.
    pub source_id: UsageSourceId,
    /// UTC epoch timestamp in milliseconds of the session's first record.
    pub started_at_ms: i64,
}

impl SessionObservation {
    /// Validates one session observation before it crosses the engine/adapter seam.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError`] when the key is not a hex digest or the timestamp is
    /// negative.
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if !is_session_key(&self.session_key) {
            return Err(ActivityContractError::InvalidSessionKey);
        }
        if self.started_at_ms < 0 {
            return Err(ActivityContractError::InvalidTimestamp);
        }
        Ok(())
    }
}

/// Most Resources one session may be recorded as offering. A harness lists every Skill it has,
/// so this bounds a pathological transcript, not a real one.
pub const MAX_OFFERED_PER_SESSION: usize = 4_096;
/// Most session offers one bounded harness scan may report.
pub const MAX_SESSION_OFFERS_PER_SCAN: usize =
    MAX_SESSION_OBSERVATIONS_PER_SCAN * MAX_OFFERED_PER_SESSION;

/// One Resource a top-level session offered, from the list the harness recorded for it.
///
/// Metadata only: the session key is the same digest [`SessionObservation`] carries, so storage
/// keeps each pair once and counts it against that session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionOffer {
    /// The offering session's key ([`SessionObservation::session_key`]).
    pub session_key: String,
    /// The Resource the session offered.
    pub resource_id: ResourceId,
}

impl SessionOffer {
    /// Validates one offer before it crosses the engine/adapter seam.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError::InvalidSessionKey`] when the key is not a hex digest.
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if is_session_key(&self.session_key) {
            Ok(())
        } else {
            Err(ActivityContractError::InvalidSessionKey)
        }
    }
}

/// Most distinct models one session may be recorded as running on. A session switches model a
/// few times at most, so this bounds a pathological transcript, not a real one.
pub const MAX_MODELS_PER_SESSION: usize = 8;
/// Most session models one bounded harness scan may report.
pub const MAX_SESSION_MODELS_PER_SCAN: usize =
    MAX_SESSION_OBSERVATIONS_PER_SCAN * MAX_MODELS_PER_SESSION;
/// Most bytes in one model id.
pub const MAX_MODEL_ID_BYTES: usize = 256;

/// One model a top-level session ran on, as its harness recorded it (`claude-opus-4-1`,
/// `gpt-5.5`).
///
/// Metadata only: the model id, never what the model was sent or said. The session key is the
/// same digest [`SessionObservation`] carries, so storage keeps each pair once.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionModel {
    /// The session's key ([`SessionObservation::session_key`]).
    pub session_key: String,
    /// The model id ([`model_id`]).
    pub model: String,
}

impl SessionModel {
    /// Validates one session model before it crosses the engine/adapter seam.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError::InvalidSessionKey`] when the key is not a hex digest, and
    /// [`ActivityContractError::InvalidModel`] when the model is not a [`model_id`].
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if !is_session_key(&self.session_key) {
            return Err(ActivityContractError::InvalidSessionKey);
        }
        if model_id(&self.model) != Some(self.model.as_str()) {
            return Err(ActivityContractError::InvalidModel);
        }
        Ok(())
    }
}

/// The model id a harness recorded, trimmed, or `None` when it is empty, longer than
/// [`MAX_MODEL_ID_BYTES`], or holds a control character: a model id is a short plain name.
#[must_use]
pub fn model_id(recorded: &str) -> Option<&str> {
    let model = recorded.trim();
    (!model.is_empty() && model.len() <= MAX_MODEL_ID_BYTES && !model.chars().any(char::is_control))
        .then_some(model)
}

/// Whether `key` is a lowercase hex SHA-256 digest.
fn is_session_key(key: &str) -> bool {
    key.len() == SESSION_KEY_BYTES
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// How many top-level sessions one harness started in an activity window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessSessionCount {
    /// Harness that ran the sessions.
    pub harness: HarnessId,
    /// Sessions whose first record falls in the window.
    pub sessions: u64,
}

/// Why activity evidence or a detailed activity read model violates engine bounds.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ActivityContractError {
    /// An event did not identify a Resource.
    #[error("activity Resource identity is empty")]
    EmptyResourceId,
    /// An event key was empty or exceeded its byte bound.
    #[error("activity event key is invalid")]
    InvalidEventKey,
    /// An adapter method label was empty or exceeded its byte bound.
    #[error("activity detection method is invalid")]
    InvalidDetectionMethod,
    /// An optional bundle digest was empty or exceeded its byte bound.
    #[error("activity bundle digest is invalid")]
    InvalidBundleDigest,
    /// A session key was not a lowercase hex SHA-256 digest.
    #[error("session key is invalid")]
    InvalidSessionKey,
    /// A session model was empty, too long, or not plain text ([`model_id`]).
    #[error("session model is invalid")]
    InvalidModel,
    /// An event or request used an invalid epoch timestamp.
    #[error("activity timestamp is invalid")]
    InvalidTimestamp,
    /// A detailed result represented another Resource.
    #[error("activity result represents another Resource")]
    ResourceMismatch,
    /// A result or summary represented another activity window.
    #[error("activity result represents another window")]
    WindowMismatch,
    /// A detailed result exceeded the day-bucket bound.
    #[error("activity result has {actual} days; limit is {limit}")]
    TooManyDays { actual: usize, limit: usize },
    /// A daily bucket was duplicated, outside the request range, or not a UTC-day boundary.
    #[error("activity day bucket {index} is invalid")]
    InvalidDayBucket { index: usize },
    /// Summary timestamps or counters contradicted each other.
    #[error("activity summary is inconsistent")]
    InvalidSummary,
}

impl ActivityObservation {
    /// Validates one metadata-only event before it crosses the engine/adapter seam.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError`] when an identity or bounded string is invalid.
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if self.resource_id.as_str().is_empty() {
            return Err(ActivityContractError::EmptyResourceId);
        }
        if self.observed_at_ms < 0 {
            return Err(ActivityContractError::InvalidTimestamp);
        }
        if !bounded_nonempty(&self.event_key, MAX_ACTIVITY_EVENT_KEY_BYTES) {
            return Err(ActivityContractError::InvalidEventKey);
        }
        if !bounded_nonempty(&self.detection_method, MAX_ACTIVITY_DETECTION_METHOD_BYTES) {
            return Err(ActivityContractError::InvalidDetectionMethod);
        }
        if self
            .bundle_digest
            .as_deref()
            .is_some_and(|digest| !bounded_nonempty(digest, MAX_ACTIVITY_BUNDLE_DIGEST_BYTES))
        {
            return Err(ActivityContractError::InvalidBundleDigest);
        }
        Ok(())
    }
}

/// A detailed activity query for one Resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceActivityRequest {
    /// Resource identity under inspection.
    pub resource_id: ResourceId,
    /// Time range represented by the query.
    pub window: ActivityWindow,
    /// Optional harness lens.
    pub harness: Option<HarnessId>,
    /// Epoch timestamp used for deterministic window cutoffs.
    pub now_ms: i64,
}

impl ResourceActivityRequest {
    /// Creates a cross-harness activity request.
    #[must_use]
    pub const fn new(resource_id: ResourceId, window: ActivityWindow, now_ms: i64) -> Self {
        Self {
            resource_id,
            window,
            harness: None,
            now_ms,
        }
    }

    /// Restricts the query to one harness.
    #[must_use]
    pub const fn for_harness(mut self, harness: HarnessId) -> Self {
        self.harness = Some(harness);
        self
    }

    /// Validates the query before a backend receives it.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError`] when the Resource or epoch timestamp is invalid.
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if self.resource_id.as_str().is_empty() {
            return Err(ActivityContractError::EmptyResourceId);
        }
        if self.now_ms < 0 {
            return Err(ActivityContractError::InvalidTimestamp);
        }
        Ok(())
    }
}

/// Aggregated activity and context metrics for one Resource and one time window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceInsightSummary {
    /// Window represented by the summary.
    pub window: ActivityWindow,
    /// Most recent observed activation in the window.
    pub last_observed_at_ms: Option<i64>,
    /// First observed activation in the window.
    pub first_observed_at_ms: Option<i64>,
    /// Number of observed loads, including loads without a token sample.
    pub load_count: u64,
    /// Number of loads with an instruction-token sample.
    pub token_sample_count: u64,
    /// Sum of sampled instruction tokens across observed loads.
    pub total_context_tokens: u64,
    /// Average sampled instruction tokens per load with a valid sample.
    pub average_tokens_per_load: Option<u64>,
    /// Current rendered instruction footprint, if computed by the caller.
    pub current_instruction_tokens: Option<u64>,
    /// Harness and confidence coverage for the selected window.
    pub coverage: ActivityCoverage,
}

/// One bounded UTC-day bucket in a detailed activity view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityDaySummary {
    /// Start of the UTC day in epoch milliseconds.
    pub day_start_ms: i64,
    /// Observed loads in this day.
    pub load_count: u64,
    /// Sampled instruction tokens in this day.
    pub context_tokens: u64,
}

/// Detailed activity read model for the selected Resource.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceActivityReadModel {
    /// Resource identity represented by the model.
    pub resource_id: ResourceId,
    /// Window represented by the summary and timeline.
    pub window: ActivityWindow,
    /// Aggregated cross-harness or harness-lensed metrics.
    pub summary: ResourceInsightSummary,
    /// Bounded daily trend, newest day first or repository-defined stable order.
    pub days: Vec<ActivityDaySummary>,
    /// Whether older daily buckets were omitted while the all-time summary remained complete.
    pub days_truncated: bool,
}

impl ResourceActivityReadModel {
    /// Validates a backend result against the exact activity request that produced it.
    ///
    /// # Errors
    ///
    /// Returns [`ActivityContractError`] when identity/window correlation, bounded day buckets,
    /// or summary invariants are invalid.
    pub fn validate_for(
        &self,
        request: &ResourceActivityRequest,
    ) -> Result<(), ActivityContractError> {
        if self.resource_id != request.resource_id {
            return Err(ActivityContractError::ResourceMismatch);
        }
        if self.window != request.window || self.summary.window != request.window {
            return Err(ActivityContractError::WindowMismatch);
        }
        request.validate()?;
        self.summary.validate_for(request)?;
        if self.days.len() > MAX_ACTIVITY_DAY_BUCKETS {
            return Err(ActivityContractError::TooManyDays {
                actual: self.days.len(),
                limit: MAX_ACTIVITY_DAY_BUCKETS,
            });
        }
        let mut day_starts = HashSet::with_capacity(self.days.len());
        for (index, day) in self.days.iter().enumerate() {
            if day.day_start_ms < 0
                || day.day_start_ms % MILLIS_PER_DAY != 0
                || day.day_start_ms > request.now_ms
                || request
                    .window
                    .cutoff_ms(request.now_ms)
                    .is_some_and(|cutoff| day.day_start_ms.saturating_add(MILLIS_PER_DAY) <= cutoff)
                || !day_starts.insert(day.day_start_ms)
            {
                return Err(ActivityContractError::InvalidDayBucket { index });
            }
        }
        let day_loads = self
            .days
            .iter()
            .try_fold(0_u64, |total, day| total.checked_add(day.load_count));
        let day_tokens = self
            .days
            .iter()
            .try_fold(0_u64, |total, day| total.checked_add(day.context_tokens));
        let days_match = if self.days_truncated {
            day_loads.is_some_and(|loads| loads <= self.summary.load_count)
                && day_tokens.is_some_and(|tokens| tokens <= self.summary.total_context_tokens)
        } else {
            day_loads == Some(self.summary.load_count)
                && day_tokens == Some(self.summary.total_context_tokens)
        };
        if !days_match {
            return Err(ActivityContractError::InvalidSummary);
        }
        Ok(())
    }
}

impl ResourceInsightSummary {
    /// Creates an empty summary for a selected window.
    #[must_use]
    pub fn empty(window: ActivityWindow) -> Self {
        Self {
            window,
            last_observed_at_ms: None,
            first_observed_at_ms: None,
            load_count: 0,
            token_sample_count: 0,
            total_context_tokens: 0,
            average_tokens_per_load: None,
            current_instruction_tokens: None,
            coverage: ActivityCoverage::default(),
        }
    }

    fn validate_for(&self, request: &ResourceActivityRequest) -> Result<(), ActivityContractError> {
        let confidence_total = self
            .coverage
            .confirmed_loads
            .checked_add(self.coverage.inferred_loads)
            .ok_or(ActivityContractError::InvalidSummary)?;
        if confidence_total != self.load_count
            || self.token_sample_count > self.load_count
            || self.coverage.observed_harnesses.len() > MAX_OBSERVED_HARNESSES
        {
            return Err(ActivityContractError::InvalidSummary);
        }
        let mut harnesses = HashSet::with_capacity(self.coverage.observed_harnesses.len());
        if self
            .coverage
            .observed_harnesses
            .iter()
            .any(|harness| !harnesses.insert(*harness))
        {
            return Err(ActivityContractError::InvalidSummary);
        }
        if request.harness.is_some_and(|requested| {
            self.coverage
                .observed_harnesses
                .iter()
                .any(|observed| *observed != requested)
        }) {
            return Err(ActivityContractError::InvalidSummary);
        }
        match self.token_sample_count {
            0 if self.total_context_tokens != 0 || self.average_tokens_per_load.is_some() => {
                return Err(ActivityContractError::InvalidSummary);
            }
            0 => {}
            samples
                if self.average_tokens_per_load != Some(self.total_context_tokens / samples) =>
            {
                return Err(ActivityContractError::InvalidSummary);
            }
            _ => {}
        }
        match (self.first_observed_at_ms, self.last_observed_at_ms) {
            (None, None) if self.load_count == 0 => {}
            (Some(first), Some(last))
                if self.load_count > 0
                    && first <= last
                    && request.window.contains(first, request.now_ms)
                    && request.window.contains(last, request.now_ms) => {}
            _ => return Err(ActivityContractError::InvalidSummary),
        }
        Ok(())
    }
}

fn bounded_nonempty(value: &str, max_bytes: usize) -> bool {
    !value.is_empty() && value.len() <= max_bytes && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observation(
        key: &str,
        harness: HarnessId,
        at: i64,
        confidence: ActivityConfidence,
        tokens: Option<u64>,
    ) -> ActivityObservation {
        ActivityObservation {
            event_key: key.to_owned(),
            resource_id: crate::test_support::test_id::<ResourceId>("resource"),
            harness,
            source_id: UsageSourceId::try_new("test-source")
                .unwrap_or_else(|error| panic!("{error}")),
            scope: None,
            observed_at_ms: at,
            bundle_digest: None,
            confidence,
            detection_method: "test".to_owned(),
            instruction_tokens: tokens,
        }
    }

    #[test]
    fn activity_windows_use_saturating_epoch_cutoffs() {
        let now = 10_000_i64;
        assert_eq!(
            ActivityWindow::Days7.cutoff_ms(now),
            Some(now - 604_800_000)
        );
        assert!(ActivityWindow::Days7.contains(now - 604_800_000, now));
        assert!(!ActivityWindow::Days7.contains(now - 604_800_001, now));
        assert_eq!(ActivityWindow::Lifetime.cutoff_ms(now), None);
        assert!(ActivityWindow::Days7.cutoff_ms(i64::MIN).is_some());
    }

    #[test]
    fn activity_contracts_reject_unbounded_or_inconsistent_results() {
        let mut event = observation(
            "event",
            HarnessId::Codex,
            MILLIS_PER_DAY,
            ActivityConfidence::Confirmed,
            Some(10),
        );
        assert_eq!(event.validate(), Ok(()));
        event.event_key = "x".repeat(MAX_ACTIVITY_EVENT_KEY_BYTES + 1);
        assert_eq!(
            event.validate(),
            Err(ActivityContractError::InvalidEventKey)
        );

        let request = ResourceActivityRequest::new(
            crate::test_support::test_id::<ResourceId>("resource"),
            ActivityWindow::Days7,
            8 * MILLIS_PER_DAY + 100,
        );
        let summary = ResourceInsightSummary {
            window: ActivityWindow::Days7,
            first_observed_at_ms: Some(MILLIS_PER_DAY + 100),
            last_observed_at_ms: Some(MILLIS_PER_DAY + 100),
            load_count: 1,
            token_sample_count: 1,
            total_context_tokens: 10,
            average_tokens_per_load: Some(10),
            current_instruction_tokens: None,
            coverage: ActivityCoverage {
                status: ActivityCoverageStatus::Complete,
                observed_harnesses: vec![HarnessId::Codex],
                confirmed_loads: 1,
                inferred_loads: 0,
            },
        };
        let mut read_model = ResourceActivityReadModel {
            resource_id: crate::test_support::test_id::<ResourceId>("resource"),
            window: ActivityWindow::Days7,
            summary,
            days: vec![ActivityDaySummary {
                day_start_ms: MILLIS_PER_DAY,
                load_count: 1,
                context_tokens: 10,
            }],
            days_truncated: false,
        };
        assert_eq!(read_model.validate_for(&request), Ok(()));
        read_model.days.push(read_model.days[0].clone());
        assert_eq!(
            read_model.validate_for(&request),
            Err(ActivityContractError::InvalidDayBucket { index: 1 })
        );
    }
}
