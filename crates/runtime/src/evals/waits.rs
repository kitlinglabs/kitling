//! How a run waits out a pause.
//!
//! Until a usage limit resets, until a signed-out harness is signed in again (checked at a slow
//! interval), or until the run's token budget is raised past what it used. The clock, the sleep
//! and the sign-in check are seams, so tests wait out hours at once.

use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use domain::harness::HarnessId;
use engine::eval_run::{LIMIT_WAIT, RunPause};
use eval_runner::probe::{HarnessSetup, SignIn};
use eval_runner::runner::RunWaits;
use harnesses::trial::Env;

pub const WAIT_POLL: Duration = Duration::from_secs(1);
pub const SIGN_IN_CHECK_EVERY: Duration = Duration::from_mins(2);

#[derive(Clone, Debug, Default)]
pub struct RunBudget(Arc<AtomicU64>);

impl RunBudget {
    #[must_use]
    pub fn new(tokens: Option<NonZeroU64>) -> Self {
        let budget = Self::default();
        budget.set(tokens);
        budget
    }

    #[must_use]
    pub fn get(&self) -> Option<NonZeroU64> {
        NonZeroU64::new(self.0.load(Ordering::Relaxed))
    }

    pub fn set(&self, tokens: Option<NonZeroU64>) {
        self.0
            .store(tokens.map_or(0, NonZeroU64::get), Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SignedOutRuns {
    Pause,
    KeepTrial,
}

type Now = dyn Fn() -> i64 + Send + Sync;
type Sleep = dyn Fn(Duration) + Send + Sync;
type SignedIn = dyn Fn(&HarnessSetup, Env<'_>) -> SignIn + Send + Sync;

#[derive(Clone)]
pub struct WaitSeams {
    now: Arc<Now>,
    sleep: Arc<Sleep>,
    signed_in: Arc<SignedIn>,
}

impl WaitSeams {
    #[must_use]
    pub fn of_process() -> Self {
        Self {
            now: Arc::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |since| {
                        i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
                    })
            }),
            sleep: Arc::new(std::thread::sleep),
            signed_in: Arc::new(eval_runner::probe::signed_in),
        }
    }

    #[must_use]
    pub fn new(
        now: impl Fn() -> i64 + Send + Sync + 'static,
        sleep: impl Fn(Duration) + Send + Sync + 'static,
        signed_in: impl Fn(HarnessId) -> SignIn + Send + Sync + 'static,
    ) -> Self {
        Self {
            now: Arc::new(now),
            sleep: Arc::new(sleep),
            signed_in: Arc::new(move |setup, _| signed_in(setup.harness)),
        }
    }

    #[must_use]
    pub(crate) fn now_ms(&self) -> i64 {
        (self.now)()
    }
}

pub struct RunWaiter<'a> {
    pub(crate) seams: &'a WaitSeams,
    pub(crate) env: Env<'a>,
    pub(crate) harnesses: &'a [HarnessSetup],
    pub(crate) budget: &'a RunBudget,
    pub(crate) signed_out: SignedOutRuns,
}

impl RunWaiter<'_> {
    fn sleep_until(&self, cancel: &AtomicBool, mut ready: impl FnMut() -> Option<Duration>) {
        while !cancel.load(Ordering::Relaxed) {
            match ready() {
                Some(left) if !left.is_zero() => (self.seams.sleep)(left.min(WAIT_POLL)),
                _ => return,
            }
        }
    }

    fn wait_for_sign_in(&self, harness: HarnessId, cancel: &AtomicBool) {
        let Some(setup) = self.harnesses.iter().find(|setup| setup.harness == harness) else {
            return;
        };
        loop {
            let checked_at = (self.seams.now)();
            // A harness with no check: run the trial again after a while, which is the check.
            let wait = match (self.seams.signed_in)(setup, self.env) {
                SignIn::SignedIn => return,
                SignIn::SignedOut => SIGN_IN_CHECK_EVERY,
                SignIn::Unknown => LIMIT_WAIT,
            };
            let until = checked_at.saturating_add(millis(wait));
            self.sleep_until(cancel, || left_until(until, (self.seams.now)()));
            if cancel.load(Ordering::Relaxed) || wait == LIMIT_WAIT {
                return;
            }
        }
    }
}

impl RunWaits for RunWaiter<'_> {
    fn now_ms(&self) -> i64 {
        (self.seams.now)()
    }

    fn budget(&self) -> Option<NonZeroU64> {
        self.budget.get()
    }

    fn pauses_on(&self, pause: &RunPause) -> bool {
        match pause {
            RunPause::SignedOut { .. } => self.signed_out == SignedOutRuns::Pause,
            RunPause::UsageLimit { .. } | RunPause::Budget { .. } => true,
        }
    }

    fn wait(&self, pause: &RunPause, cancel: &AtomicBool) {
        match pause {
            RunPause::UsageLimit { resumes_at_ms, .. } => {
                self.sleep_until(cancel, || left_until(*resumes_at_ms, (self.seams.now)()));
            }
            RunPause::SignedOut { harness } => self.wait_for_sign_in(*harness, cancel),
            RunPause::Budget { used } => self.sleep_until(cancel, || {
                self.budget
                    .get()
                    .is_some_and(|budget| budget.get() <= *used)
                    .then_some(WAIT_POLL)
            }),
        }
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn left_until(at_ms: i64, now_ms: i64) -> Option<Duration> {
    u64::try_from(at_ms.saturating_sub(now_ms))
        .ok()
        .filter(|left| *left > 0)
        .map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicI64;

    const START_MS: i64 = 1_800_000_000_000;

    /// A clock that moves only when the run sleeps, and every sleep asked for.
    struct Clock {
        now: Arc<AtomicI64>,
        slept: Arc<Mutex<Vec<Duration>>>,
    }

    impl Clock {
        fn slept(&self) -> Duration {
            self.slept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .sum()
        }

        fn now(&self) -> i64 {
            self.now.load(Ordering::Relaxed)
        }
    }

    fn seams(
        signed_in: impl Fn(i64) -> SignIn + Send + Sync + 'static,
        on_sleep: impl Fn(i64) + Send + Sync + 'static,
    ) -> (WaitSeams, Clock) {
        let now = Arc::new(AtomicI64::new(START_MS));
        let slept = Arc::new(Mutex::new(Vec::new()));
        let (read, moved, asleep, checked) = (
            Arc::clone(&now),
            Arc::clone(&now),
            Arc::clone(&slept),
            Arc::clone(&now),
        );
        let seams = WaitSeams::new(
            move || read.load(Ordering::Relaxed),
            move |duration| {
                asleep
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(duration);
                let at = moved.fetch_add(millis(duration), Ordering::Relaxed) + millis(duration);
                on_sleep(at);
            },
            move |_| signed_in(checked.load(Ordering::Relaxed)),
        );
        (seams, Clock { now, slept })
    }

    fn lookup(_: &str) -> Option<OsString> {
        None
    }

    fn claude() -> HarnessSetup {
        HarnessSetup {
            harness: HarnessId::ClaudeCode,
            spec: harnesses::spec::spec(HarnessId::ClaudeCode)
                .headless
                .as_ref()
                .unwrap_or_else(|| panic!("Claude Code has a headless spec")),
            command: "/usr/bin/true".into(),
            version: "2.1.330".to_owned(),
            user_configuration: None,
        }
    }

    fn waiter<'a>(
        seams: &'a WaitSeams,
        harnesses: &'a [HarnessSetup],
        budget: &'a RunBudget,
    ) -> RunWaiter<'a> {
        RunWaiter {
            seams,
            env: &lookup,
            harnesses,
            budget,
            signed_out: SignedOutRuns::Pause,
        }
    }

    #[test]
    fn a_usage_limit_waits_until_its_reset_and_no_longer() {
        let (seams, clock) = seams(|_| SignIn::SignedIn, |_| {});
        let (harnesses, budget) = ([claude()], RunBudget::default());
        let resumes_at_ms = START_MS + 10 * 60 * 1000 + 500;
        waiter(&seams, &harnesses, &budget).wait(
            &RunPause::UsageLimit {
                harness: HarnessId::ClaudeCode,
                resumes_at_ms,
            },
            &AtomicBool::new(false),
        );
        assert_eq!(clock.now(), resumes_at_ms);
        assert_eq!(clock.slept(), Duration::from_millis(10 * 60 * 1000 + 500));
    }

    #[test]
    fn a_sign_out_checks_at_a_slow_interval_until_signed_in() {
        let signed_in_again_at = START_MS + 5 * 60 * 1000;
        let (seams, clock) = seams(
            move |now| {
                if now >= signed_in_again_at {
                    SignIn::SignedIn
                } else {
                    SignIn::SignedOut
                }
            },
            |_| {},
        );
        let (harnesses, budget) = ([claude()], RunBudget::default());
        waiter(&seams, &harnesses, &budget).wait(
            &RunPause::SignedOut {
                harness: HarnessId::ClaudeCode,
            },
            &AtomicBool::new(false),
        );
        assert_eq!(
            clock.now(),
            START_MS + 3 * millis(SIGN_IN_CHECK_EVERY),
            "checked at 0, 2 and 4 minutes (signed out), then at 6 (signed in)"
        );
    }

    #[test]
    fn the_budget_waits_until_it_is_raised_past_what_the_run_used() {
        let budget = RunBudget::new(NonZeroU64::new(100));
        let raised = budget.clone();
        let settings_raises_it_at = START_MS + 3_000;
        let (seams, clock) = seams(
            |_| SignIn::SignedIn,
            move |now| {
                if now >= settings_raises_it_at {
                    raised.set(NonZeroU64::new(500));
                }
            },
        );
        let harnesses = [claude()];
        let waiter = waiter(&seams, &harnesses, &budget);
        assert_eq!(waiter.budget(), NonZeroU64::new(100));
        waiter.wait(&RunPause::Budget { used: 100 }, &AtomicBool::new(false));
        assert_eq!(clock.slept(), Duration::from_secs(3));
        assert_eq!(waiter.budget(), NonZeroU64::new(500));
    }

    #[test]
    fn a_cancel_ends_every_wait_and_unwatched_runs_keep_a_sign_out() {
        let (seams, clock) = seams(|_| SignIn::SignedOut, |_| {});
        let (harnesses, budget) = ([claude()], RunBudget::new(NonZeroU64::new(1)));
        let cancelled = AtomicBool::new(true);
        let waiter = waiter(&seams, &harnesses, &budget);
        for pause in [
            RunPause::UsageLimit {
                harness: HarnessId::ClaudeCode,
                resumes_at_ms: START_MS + 60_000,
            },
            RunPause::Budget { used: 5 },
        ] {
            waiter.wait(&pause, &cancelled);
        }
        assert_eq!(clock.slept(), Duration::ZERO);
        let signed_out = RunPause::SignedOut {
            harness: HarnessId::ClaudeCode,
        };
        assert!(waiter.pauses_on(&signed_out));
        let unwatched = RunWaiter {
            signed_out: SignedOutRuns::KeepTrial,
            ..waiter
        };
        assert!(!unwatched.pauses_on(&signed_out));
    }
}
