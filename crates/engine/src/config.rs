//! Coordinator admission settings.

use std::num::NonZeroUsize;
use std::time::Duration;

/// Direct jobs admitted at once unless [`CoordinatorConfig::with_direct_admission`] says
/// otherwise.
const DEFAULT_MAX_DIRECT_JOBS: NonZeroUsize = NonZeroUsize::MIN.saturating_add(3);

/// How long a direct job waits for a slot unless
/// [`CoordinatorConfig::with_direct_admission`] says otherwise.
const DEFAULT_DIRECT_ADMISSION_WAIT: Duration = Duration::from_secs(2);

/// Coordinator admission settings.
///
/// Lane jobs and direct jobs have separate budgets, so callers outside the lanes can never take
/// the slots the lanes rely on, and lanes never crowd out a direct read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CoordinatorConfig {
    max_admitted_jobs: usize,
    max_direct_jobs: NonZeroUsize,
    direct_admission_wait: Duration,
}

impl CoordinatorConfig {
    /// Creates settings with a bounded lane-job count and the default direct budget.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] when the limit is zero.
    pub const fn new(max_admitted_jobs: usize) -> Result<Self, ConfigError> {
        if max_admitted_jobs == 0 {
            return Err(ConfigError::ZeroMaxAdmittedJobs);
        }
        Ok(Self {
            max_admitted_jobs,
            max_direct_jobs: DEFAULT_MAX_DIRECT_JOBS,
            direct_admission_wait: DEFAULT_DIRECT_ADMISSION_WAIT,
        })
    }

    /// Admits at most `max_jobs` direct jobs at once; a direct job that finds them all taken
    /// waits up to `wait` for one to finish before it is refused as at capacity.
    #[must_use]
    pub const fn with_direct_admission(self, max_jobs: NonZeroUsize, wait: Duration) -> Self {
        Self {
            max_direct_jobs: max_jobs,
            direct_admission_wait: wait,
            ..self
        }
    }

    /// Returns the maximum number of admitted lane jobs, including jobs waiting for mutation
    /// order.
    #[must_use]
    pub const fn max_admitted_jobs(self) -> usize {
        self.max_admitted_jobs
    }

    /// Returns the maximum number of admitted direct jobs.
    #[must_use]
    pub const fn max_direct_jobs(self) -> usize {
        self.max_direct_jobs.get()
    }

    /// Returns how long a direct job waits for a slot before it is refused.
    #[must_use]
    pub const fn direct_admission_wait(self) -> Duration {
        self.direct_admission_wait
    }
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            max_admitted_jobs: 1,
            max_direct_jobs: DEFAULT_MAX_DIRECT_JOBS,
            direct_admission_wait: DEFAULT_DIRECT_ADMISSION_WAIT,
        }
    }
}

/// Invalid coordinator settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ConfigError {
    /// At least one job must be admitted.
    #[error("max admitted jobs must be non-zero")]
    ZeroMaxAdmittedJobs,
}
