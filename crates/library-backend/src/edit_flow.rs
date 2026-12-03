//! When an edit made to Kitling's copy in a harness folder is taken in, and whether Kitling may
//! take it in on its own (docs/library-control-plan.md, Phase 5).
//!
//! An edited copy settles first: it becomes a version only once it has held the same bytes for
//! the quiet period, so a burst of saves makes one version. The clock is injected, so tests
//! advance it instead of waiting. Agent writes (Settings › Agent access) are read on each
//! review: Kitling can't tell a person's edit from an agent's, so with them off it asks.

use domain::identifiers::InstallationId;
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long an edited copy must stay unchanged before it is taken in.
pub const EDIT_QUIET_PERIOD: Duration = Duration::from_secs(30);

type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;
type AgentWrites = Arc<dyn Fn() -> bool + Send + Sync>;

/// The edits to Kitling's copies that are settling, and the rules for taking them in. Clones
/// share what is settling, so every execution lane sees one quiet period per copy.
#[derive(Clone)]
pub struct EditFlow {
    quiet: Duration,
    clock: Clock,
    agent_writes: AgentWrites,
    settling: Arc<Mutex<HashMap<InstallationId, Settling>>>,
}

/// One edited copy's bytes and when it was first seen holding them.
#[derive(Clone, Debug)]
struct Settling {
    digest: String,
    since: Duration,
}

impl Default for EditFlow {
    fn default() -> Self {
        let start = Instant::now();
        Self {
            quiet: EDIT_QUIET_PERIOD,
            clock: Arc::new(move || start.elapsed()),
            agent_writes: Arc::new(|| true),
            settling: Arc::default(),
        }
    }
}

impl fmt::Debug for EditFlow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EditFlow")
            .field("quiet", &self.quiet)
            .finish_non_exhaustive()
    }
}

impl EditFlow {
    /// Reads the time from `clock`: any steadily increasing duration, such as the time since
    /// the process started.
    #[must_use]
    pub fn with_clock(mut self, clock: impl Fn() -> Duration + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Takes an edit in once it has been quiet for `quiet` instead of [`EDIT_QUIET_PERIOD`].
    #[must_use]
    pub const fn with_quiet_period(mut self, quiet: Duration) -> Self {
        self.quiet = quiet;
        self
    }

    /// Asks `allowed` whether agents may change the Library before taking an edit in.
    #[must_use]
    pub fn with_agent_writes(mut self, allowed: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.agent_writes = Arc::new(allowed);
        self
    }

    pub(crate) fn agent_writes(&self) -> bool {
        (self.agent_writes)()
    }

    /// Current clock reading, shared with [`crate::sync_guard::SyncGuard`] so injected test
    /// clocks drive both settling and the fight guard's sliding window.
    pub(crate) fn now(&self) -> Duration {
        (self.clock)()
    }

    /// Notes that the copy `receipt` names holds `digest` now, and returns how long until it
    /// has held it for the quiet period: zero once it has. Bytes other than those last noted
    /// start the period again.
    pub(crate) fn settle(&self, receipt: &InstallationId, digest: &str) -> Duration {
        let now = (self.clock)();
        let since = {
            let mut settling = self.settling.lock().unwrap_or_else(PoisonError::into_inner);
            settling
                .entry(receipt.clone())
                .and_modify(|entry| {
                    if entry.digest != digest {
                        *entry = Settling {
                            digest: digest.to_owned(),
                            since: now,
                        };
                    }
                })
                .or_insert_with(|| Settling {
                    digest: digest.to_owned(),
                    since: now,
                })
                .since
        };
        self.quiet.saturating_sub(now.saturating_sub(since))
    }

    /// Forgets `receipts`: a copy no longer edited, or taken in, settles anew when it changes.
    pub(crate) fn forget<'a>(&self, receipts: impl IntoIterator<Item = &'a InstallationId>) {
        let mut settling = self.settling.lock().unwrap_or_else(PoisonError::into_inner);
        for receipt in receipts {
            settling.remove(receipt);
        }
    }
}
