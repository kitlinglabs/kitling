//! Access to upstream sources, from the sources plan's Access table, and the rate limits on
//! update checks.
//!
//! | Operation | Access |
//! |---|---|
//! | Update plan, source list and status | Read |
//! | Update check of a configured source, discover (rate-limited) | Propose |
//! | `source_propose` (stores URL, reference, path, actor; fetches nothing) | Propose |
//! | Add source: fetch and preview (rate-limited; anonymous for anyone but the app) | Write |
//! | Install, resolve an upstream update, approve a file, accept a `source` proposal | Trust |
//!
//! An update check of a configured source reaches the network but changes nothing, so it is
//! `Propose`: refused under `off`, allowed under `propose_only` and `allow`. A preview fetches a
//! URL the caller chose, so it is `Write` (agents only under `allow`), and from anything but the
//! app it runs anonymously (`crate::git::sources::Caller::previewing`). Admission is
//! [`crate::host::admit`], the one rule every request shares. The
//! operations that become engine mutations (install, resolve, approve) are trust grants by
//! `LibraryMutation::is_trust_grant`, which the engine enforces against every actor but the app.
//!
//! The limiter reserves budget when it admits a request and refunds it when the request fails,
//! so concurrent requests can never pass one check together, and a failure (an unknown id, or a
//! fetch that did not run) costs nothing.

use crate::host::Access;
use engine::operation::{Actor, ActorKind};
use protocol::request::Request;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// One operation on upstream sources.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SourceOperation {
    /// An update plan, the source list, or one source's status.
    Status,
    /// An update check of a configured source, or discovery.
    UpdateCheck,
    /// `source_propose`: stores URL, reference, path, and actor; fetches nothing.
    Propose,
    /// Adding a source, fetching it, and previewing what it would install.
    AddFetchPreview,
    /// Installing a source.
    Install,
    /// Resolving an upstream update.
    ResolveUpdate,
    /// Approving a file.
    ApproveFile,
    /// Accepting a `source` proposal (it opens the preview; it never installs).
    AcceptProposal,
}

impl SourceOperation {
    /// Every operation, for tables and tests.
    pub const ALL: [Self; 8] = [
        Self::Status,
        Self::UpdateCheck,
        Self::Propose,
        Self::AddFetchPreview,
        Self::Install,
        Self::ResolveUpdate,
        Self::ApproveFile,
        Self::AcceptProposal,
    ];

    /// The operation's access level.
    #[must_use]
    pub const fn access(self) -> Access {
        match self {
            Self::Status => Access::Read,
            Self::UpdateCheck | Self::Propose => Access::Propose,
            // A preview fetches a URL the caller chose (sources plan, Access table).
            Self::AddFetchPreview => Access::Write,
            Self::Install | Self::ResolveUpdate | Self::ApproveFile | Self::AcceptProposal => {
                Access::Trust
            }
        }
    }

    /// The operation a protocol request performs, with the source it names, if it is a source
    /// request. [`Access::of`] and the host's rate limit both read this one mapping.
    #[must_use]
    pub const fn of(request: &Request) -> Option<(Self, Option<&str>)> {
        match request {
            Request::SourceList { .. } => Some((Self::Status, None)),
            Request::SourceStatus { source } => Some((Self::Status, Some(source.as_str()))),
            Request::SourcePropose { .. } => Some((Self::Propose, None)),
            Request::SourcePreview { .. } => Some((Self::AddFetchPreview, None)),
            Request::SourceCheck { source } => Some((Self::UpdateCheck, Some(source.as_str()))),
            _ => None,
        }
    }

    /// Whether `agent:*` and `cli:*` callers are rate-limited: update checks, and the status
    /// reads they can repeat. The app is never limited.
    #[must_use]
    pub const fn is_rate_limited(self) -> bool {
        matches!(
            self,
            Self::UpdateCheck | Self::Status | Self::AddFetchPreview
        )
    }
}

/// Shortest time between two on-demand checks of one source by agents or the command line.
/// Automatic update checks are a separate, at most daily schedule per source.
pub const MIN_CHECK_INTERVAL_PER_SOURCE: Duration = Duration::from_mins(1);
/// Most rate-limited requests one session may make per [`SESSION_CHECK_WINDOW`].
pub const MAX_CHECKS_PER_SESSION: usize = 30;
/// The window [`MAX_CHECKS_PER_SESSION`] counts over.
pub const SESSION_CHECK_WINDOW: Duration = Duration::from_hours(1);

/// The session a caller's rate-limited requests count against.
///
/// The app is never limited (`None`). Actor names are self-declared, so every `agent:*` caller
/// shares one budget and every `cli:*` caller another: a new name never buys a fresh one.
#[must_use]
pub fn session_of(actor: &Actor) -> Option<&'static str> {
    match actor.kind() {
        ActorKind::Agent => Some("agent"),
        ActorKind::Cli => Some("cli"),
        ActorKind::App => None,
    }
}

/// Why a check was not admitted, and when it may run.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RateLimited {
    /// This source was checked too recently.
    #[error("this source was checked moments ago; try again in {retry_after:?}")]
    Source { retry_after: Duration },
    /// This session made too many checks.
    #[error("too many source checks; try again in {retry_after:?}")]
    Session { retry_after: Duration },
}

/// Budget one admitted request holds until it finishes; refund it if the request fails.
#[derive(Debug, Eq, PartialEq)]
#[must_use = "a failed request must refund its reservation"]
pub struct Reservation {
    session: &'static str,
    source_id: Option<String>,
    at: Instant,
}

/// Per-source and per-session limits on rate-limited requests.
///
/// The limiter keeps only times, never URLs or results, and forgets every time once its interval
/// or window has passed, so it holds at most one entry per source checked within the interval
/// (itself bounded by the session budgets) and one per session.
#[derive(Debug)]
pub struct UpdateCheckLimiter {
    per_source: Duration,
    per_session: usize,
    window: Duration,
    sources: HashMap<(&'static str, String), Instant>,
    sessions: HashMap<&'static str, VecDeque<Instant>>,
}

impl Default for UpdateCheckLimiter {
    fn default() -> Self {
        Self::new(
            MIN_CHECK_INTERVAL_PER_SOURCE,
            MAX_CHECKS_PER_SESSION,
            SESSION_CHECK_WINDOW,
        )
    }
}

impl UpdateCheckLimiter {
    /// A limiter with explicit bounds.
    #[must_use]
    pub fn new(per_source: Duration, per_session: usize, window: Duration) -> Self {
        Self {
            per_source,
            per_session,
            window,
            sources: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    /// Admits one request by `session` at `now` and charges it at once, so a second request
    /// checked before the first finishes sees the charge. A request about one source
    /// (`source_id`) also waits the per-source interval of its session, so one caller class
    /// never blocks another. Pass the returned [`Reservation`] to [`Self::refund`] when the
    /// request fails.
    ///
    /// # Errors
    ///
    /// Returns [`RateLimited`] when the session checked the source within the per-source interval
    /// or has used its budget for the window; nothing is charged then.
    pub fn reserve(
        &mut self,
        source_id: Option<&str>,
        session: &'static str,
        now: Instant,
    ) -> Result<Reservation, RateLimited> {
        self.check(source_id, session, now)?;
        self.sessions.entry(session).or_default().push_back(now);
        if let Some(source_id) = source_id {
            self.sources.insert((session, source_id.to_owned()), now);
        }
        Ok(Reservation {
            session,
            source_id: source_id.map(str::to_owned),
            at: now,
        })
    }

    /// Returns the budget a failed request reserved. A reservation that has already expired, or
    /// whose per-source interval a later request restarted, refunds only what is still its own.
    pub fn refund(&mut self, reservation: Reservation) {
        if let Some(times) = self.sessions.get_mut(reservation.session) {
            if let Some(index) = times.iter().rposition(|at| *at == reservation.at) {
                times.remove(index);
            }
            if times.is_empty() {
                self.sessions.remove(reservation.session);
            }
        }
        if let Some(source_id) = reservation.source_id {
            let key = (reservation.session, source_id);
            if self.sources.get(&key) == Some(&reservation.at) {
                self.sources.remove(&key);
            }
        }
    }

    fn check(
        &mut self,
        source_id: Option<&str>,
        session: &'static str,
        now: Instant,
    ) -> Result<(), RateLimited> {
        let (per_source, window) = (self.per_source, self.window);
        self.sources
            .retain(|_, last| now.saturating_duration_since(*last) < per_source);
        self.sessions.retain(|_, checks| {
            while checks
                .front()
                .is_some_and(|first| now.saturating_duration_since(*first) >= window)
            {
                checks.pop_front();
            }
            !checks.is_empty()
        });
        if let Some(last) =
            source_id.and_then(|source_id| self.sources.get(&(session, source_id.to_owned())))
        {
            return Err(RateLimited::Source {
                retry_after: per_source.saturating_sub(now.saturating_duration_since(*last)),
            });
        }
        let checks = self.sessions.get(session).map_or(0, VecDeque::len);
        if checks >= self.per_session {
            let retry_after = self
                .sessions
                .get(session)
                .and_then(VecDeque::front)
                .map_or(window, |first| {
                    window.saturating_sub(now.saturating_duration_since(*first))
                });
            return Err(RateLimited::Session { retry_after });
        }
        Ok(())
    }

    /// Reserves and keeps one request, as a request that succeeded does.
    ///
    /// # Errors
    ///
    /// Returns [`RateLimited`] as [`Self::reserve`] does.
    #[cfg(test)]
    fn admit(
        &mut self,
        source_id: Option<&str>,
        session: &'static str,
        now: Instant,
    ) -> Result<(), RateLimited> {
        self.reserve(source_id, session, now).map(drop)
    }

    /// How many sources and sessions the limiter holds times for.
    #[cfg(test)]
    pub(crate) fn tracked(&self) -> (usize, usize) {
        (self.sources.len(), self.sessions.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::admit;
    use crate::preferences::AgentWritePolicy;
    use protocol::response::ErrorCode;

    /// What happens to one operation for one actor under one setting.
    #[derive(Clone, Debug, Eq, PartialEq)]
    enum Outcome {
        Runs,
        /// A command-line trust grant waits for the user in the app.
        WaitsForTheUser,
        Refused(ErrorCode),
    }

    fn outcome(operation: SourceOperation, actor: &Actor, policy: AgentWritePolicy) -> Outcome {
        match admit(operation.access(), actor, policy) {
            Err(error) => Outcome::Refused(error.code),
            Ok(()) if operation.access() == Access::Trust && actor.kind() == ActorKind::Cli => {
                Outcome::WaitsForTheUser
            }
            Ok(()) => Outcome::Runs,
        }
    }

    /// Every row of the Access table under every setting and actor.
    #[test]
    fn every_access_row_under_every_setting_and_actor() -> Result<(), Box<dyn std::error::Error>> {
        use AgentWritePolicy::{Off, On};
        use Outcome::{Refused, Runs, WaitsForTheUser};
        let agent = Actor::agent("claude-code")?;
        let cli = Actor::cli("terminal")?;
        let denied = Refused(ErrorCode::ApprovalDenied);
        let required = Refused(ErrorCode::ApprovalRequired);
        for operation in SourceOperation::ALL {
            let (off, on) = match operation.access() {
                Access::Read => (Runs, Runs),
                Access::Propose | Access::Write => (denied.clone(), Runs),
                Access::Trust => (required.clone(), required.clone()),
                // No source operation spends; under a write policy alone evals are off.
                Access::Spend | Access::ReadTranscript => (denied.clone(), denied.clone()),
            };
            for (policy, expected) in [(Off, off), (On, on)] {
                assert_eq!(
                    outcome(operation, &agent, policy),
                    expected,
                    "agent {operation:?} under {policy:?}"
                );
                let user = if operation.access() == Access::Trust {
                    WaitsForTheUser
                } else {
                    Runs
                };
                assert_eq!(outcome(operation, &cli, policy), user, "cli {operation:?}");
                assert_eq!(
                    outcome(operation, &Actor::app(), policy),
                    Runs,
                    "app {operation:?}"
                );
            }
        }
        // The rows themselves.
        assert_eq!(SourceOperation::Status.access(), Access::Read);
        assert_eq!(SourceOperation::UpdateCheck.access(), Access::Propose);
        assert_eq!(SourceOperation::Propose.access(), Access::Propose);
        assert_eq!(SourceOperation::AddFetchPreview.access(), Access::Write);
        assert!(SourceOperation::AddFetchPreview.is_rate_limited());
        for trust in [
            SourceOperation::Install,
            SourceOperation::ResolveUpdate,
            SourceOperation::ApproveFile,
            SourceOperation::AcceptProposal,
        ] {
            assert_eq!(trust.access(), Access::Trust);
        }
        Ok(())
    }

    #[test]
    fn update_checks_are_limited_per_source_and_per_session() {
        let start = Instant::now();
        let mut limiter =
            UpdateCheckLimiter::new(Duration::from_secs(60), 3, Duration::from_secs(3600));
        assert_eq!(limiter.admit(Some("a"), "agent", start), Ok(()));
        assert!(matches!(
            limiter.admit(Some("a"), "agent", start + Duration::from_secs(10)),
            Err(RateLimited::Source { retry_after }) if retry_after == Duration::from_secs(50)
        ));
        assert!(
            limiter
                .check(Some("a"), "cli", start + Duration::from_secs(10))
                .is_ok(),
            "one caller class never blocks another"
        );
        assert_eq!(limiter.admit(Some("b"), "agent", start), Ok(()));
        assert_eq!(limiter.admit(None, "agent", start), Ok(()));
        assert!(matches!(
            limiter.admit(Some("d"), "agent", start + Duration::from_secs(1)),
            Err(RateLimited::Session { .. })
        ));
        // The other session has its own budget; the window slides.
        assert_eq!(limiter.admit(Some("d"), "cli", start), Ok(()));
        assert_eq!(
            limiter.admit(Some("e"), "agent", start + Duration::from_secs(3600)),
            Ok(())
        );
        assert!(SourceOperation::UpdateCheck.is_rate_limited());
        assert!(SourceOperation::Status.is_rate_limited());
        assert!(!SourceOperation::Propose.is_rate_limited());
    }

    /// A reservation is charged when admitted and returned in full by a refund; a refund never
    /// returns budget a later request took.
    #[test]
    fn a_failed_request_refunds_its_reservation() -> Result<(), RateLimited> {
        let start = Instant::now();
        let mut limiter =
            UpdateCheckLimiter::new(Duration::from_secs(60), 2, Duration::from_secs(3600));
        let failed = limiter.reserve(Some("a"), "agent", start)?;
        assert!(
            matches!(
                limiter.reserve(Some("a"), "agent", start),
                Err(RateLimited::Source { .. })
            ),
            "the reservation is charged before the request finishes"
        );
        limiter.refund(failed);
        assert_eq!(limiter.tracked(), (0, 0), "a refund returns everything");
        let kept = limiter.reserve(Some("a"), "agent", start)?;
        drop(kept);
        assert!(limiter.reserve(Some("b"), "agent", start).is_ok());
        assert!(matches!(
            limiter.reserve(Some("c"), "agent", start),
            Err(RateLimited::Session { .. })
        ));
        Ok(())
    }

    /// Concurrent requests cannot pass one check together: exactly the budget is admitted.
    #[test]
    fn concurrent_reservations_never_exceed_the_budget() {
        use std::sync::{Arc, Barrier, Mutex, PoisonError};
        const BUDGET: usize = 5;
        const CALLERS: usize = 16;
        let limiter = Arc::new(Mutex::new(UpdateCheckLimiter::new(
            Duration::from_secs(60),
            BUDGET,
            Duration::from_secs(3600),
        )));
        let barrier = Arc::new(Barrier::new(CALLERS));
        let start = Instant::now();
        // Collected so every thread is spawned before any is joined (the barrier needs all).
        #[allow(clippy::needless_collect)]
        let handles = (0..CALLERS)
            .map(|index| {
                let limiter = Arc::clone(&limiter);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    let source = format!("source-{index}");
                    limiter
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .reserve(Some(&source), "agent", start)
                        .is_ok()
                })
            })
            .collect::<Vec<_>>();
        let admitted = handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or(false))
            .filter(|admitted| *admitted)
            .count();
        assert_eq!(admitted, BUDGET);
    }

    /// The host's limited set is driven by the operation, never its own list of requests.
    #[test]
    fn requests_map_to_their_source_operation() {
        let status = Request::SourceStatus { source: "s".into() };
        assert_eq!(
            SourceOperation::of(&status),
            Some((SourceOperation::Status, Some("s")))
        );
        assert_eq!(
            SourceOperation::of(&Request::SourceList { limit: 1 }),
            Some((SourceOperation::Status, None))
        );
        assert_eq!(
            SourceOperation::of(&Request::SourcePreview {
                url: "https://github.com/acme/skills".into(),
                reference: None,
                path: None,
            }),
            Some((SourceOperation::AddFetchPreview, None))
        );
        assert_eq!(SourceOperation::of(&Request::Status), None);
    }

    /// Actor names are self-declared, so a new name shares its class's budget; the app is never
    /// limited.
    #[test]
    fn rotating_actor_names_share_one_budget() -> Result<(), Box<dyn std::error::Error>> {
        let start = Instant::now();
        let mut limiter =
            UpdateCheckLimiter::new(Duration::from_secs(60), 2, Duration::from_secs(3600));
        for (index, admitted) in [true, true, false, false].into_iter().enumerate() {
            let actor = Actor::agent(&format!("agent-{index}"))?;
            let session = session_of(&actor).ok_or("agents are limited")?;
            assert_eq!(
                limiter.admit(None, session, start).is_ok(),
                admitted,
                "{index}"
            );
        }
        assert_eq!(session_of(&Actor::cli("other")?), Some("cli"));
        assert_eq!(session_of(&Actor::app()), None);
        Ok(())
    }

    /// Times are forgotten once their interval or window has passed, so the maps stay bounded.
    #[test]
    fn the_limiter_forgets_expired_entries() {
        let start = Instant::now();
        let mut limiter =
            UpdateCheckLimiter::new(Duration::from_secs(60), 1_000, Duration::from_secs(3600));
        for index in 0..500 {
            let source = format!("source-{index}");
            assert_eq!(limiter.admit(Some(&source), "agent", start), Ok(()));
        }
        assert_eq!(limiter.tracked(), (500, 1));
        assert_eq!(
            limiter.admit(Some("late"), "cli", start + Duration::from_secs(60)),
            Ok(())
        );
        assert_eq!(limiter.tracked(), (1, 2), "expired sources are forgotten");
        assert_eq!(
            limiter.admit(None, "cli", start + Duration::from_secs(3600)),
            Ok(())
        );
        assert_eq!(limiter.tracked(), (0, 1), "an idle session is forgotten");
    }
}
