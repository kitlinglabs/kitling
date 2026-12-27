//! Resource activity contracts and read models.

use domain::{harness::HarnessId, identifiers::ResourceId, resource::Scope};

use crate::usage::UsageSourceId;

pub const MAX_ACTIVITY_OBSERVATIONS_PER_SCAN: usize = 100_000;
pub const MAX_ACTIVITY_EVENT_KEY_BYTES: usize = 512;
pub const MAX_ACTIVITY_DETECTION_METHOD_BYTES: usize = 128;
pub const MAX_ACTIVITY_BUNDLE_DIGEST_BYTES: usize = 512;

pub const SESSION_KEY_BYTES: usize = 64;
pub const MAX_SESSION_OBSERVATIONS_PER_SCAN: usize = crate::usage::MAX_USAGE_FILE_SCAN_STATES;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityWindow {
    Days7,
    Days30,
    Days90,
    #[default]
    Lifetime,
}

impl ActivityWindow {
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
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityConfidence {
    Confirmed,
    Inferred,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ActivityCoverageStatus {
    Complete,
    Partial,
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ActivityCoverage {
    pub status: ActivityCoverageStatus,
    pub observed_harnesses: Vec<HarnessId>,
    pub confirmed_loads: u64,
    pub inferred_loads: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivityObservation {
    pub event_key: String,
    pub resource_id: ResourceId,
    pub harness: HarnessId,
    pub source_id: UsageSourceId,
    pub scope: Option<Scope>,
    pub observed_at_ms: i64,
    pub bundle_digest: Option<String>,
    pub confidence: ActivityConfidence,
    pub detection_method: String,
    pub instruction_tokens: Option<u64>,
}

/// One metadata-only observation that a top-level harness session started.
///
/// It carries no transcript content, prompt, or path: the key is a digest of the source identity
/// and the transcript's relative path, so rescanning the same transcript yields the same key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionObservation {
    pub session_key: String,
    pub harness: HarnessId,
    pub source_id: UsageSourceId,
    pub started_at_ms: i64,
}

impl SessionObservation {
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

pub const MAX_OFFERED_PER_SESSION: usize = 4_096;
pub const MAX_SESSION_OFFERS_PER_SCAN: usize =
    MAX_SESSION_OBSERVATIONS_PER_SCAN * MAX_OFFERED_PER_SESSION;

/// One Resource a top-level session offered, from the list the harness recorded for it.
///
/// Metadata only: the session key is the same digest [`SessionObservation`] carries, so storage
/// keeps each pair once and counts it against that session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionOffer {
    pub session_key: String,
    pub resource_id: ResourceId,
}

impl SessionOffer {
    pub fn validate(&self) -> Result<(), ActivityContractError> {
        if is_session_key(&self.session_key) {
            Ok(())
        } else {
            Err(ActivityContractError::InvalidSessionKey)
        }
    }
}

fn is_session_key(key: &str) -> bool {
    key.len() == SESSION_KEY_BYTES
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HarnessSessionCount {
    pub harness: HarnessId,
    pub sessions: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ActivityContractError {
    #[error("activity Resource identity is empty")]
    EmptyResourceId,
    #[error("activity event key is invalid")]
    InvalidEventKey,
    #[error("activity detection method is invalid")]
    InvalidDetectionMethod,
    #[error("activity bundle digest is invalid")]
    InvalidBundleDigest,
    #[error("session key is invalid")]
    InvalidSessionKey,
    #[error("activity timestamp is invalid")]
    InvalidTimestamp,
}

impl ActivityObservation {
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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResourceInsightSummary {
    pub window: ActivityWindow,
    pub last_observed_at_ms: Option<i64>,
    pub first_observed_at_ms: Option<i64>,
    pub load_count: u64,
    pub token_sample_count: u64,
    pub total_context_tokens: u64,
    pub average_tokens_per_load: Option<u64>,
    pub current_instruction_tokens: Option<u64>,
    pub coverage: ActivityCoverage,
}

impl ResourceInsightSummary {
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
        assert_eq!(ActivityWindow::Lifetime.cutoff_ms(now), None);
        assert!(ActivityWindow::Days7.cutoff_ms(i64::MIN).is_some());
    }

    #[test]
    fn observations_reject_an_unbounded_event_key() {
        let mut event = observation(
            "event",
            HarnessId::Codex,
            1_000,
            ActivityConfidence::Confirmed,
            Some(10),
        );
        assert_eq!(event.validate(), Ok(()));
        event.event_key = "x".repeat(MAX_ACTIVITY_EVENT_KEY_BYTES + 1);
        assert_eq!(
            event.validate(),
            Err(ActivityContractError::InvalidEventKey)
        );
    }
}
