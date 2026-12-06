//! The quiet retries of a read the Library answered busy, shared by every route that reads.
//!
//! A busy Library is Kitling's own scheduling, not the person's problem, so a busy read is asked
//! again after each pause here without showing anything; one still busy after the last pause is
//! a failure like any other.

use crate::debounce::Debounced;
use engine::errors::RequestError;
use gpui::Context;
use runtime::errors::SupervisorError;
use std::time::Duration;

pub(crate) const BUSY_BACKOFF: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

/// Whether `error` is the Library being busy, or a request queue refusing a read: a read that
/// is asked again quietly ([`BusyRetry`]) rather than shown.
pub(crate) const fn is_busy(error: &SupervisorError) -> bool {
    matches!(
        error,
        SupervisorError::Request(RequestError::Busy { .. }) | SupervisorError::QueueFull(_)
    )
}

#[derive(Default)]
pub(crate) struct BusyRetry {
    answers: u8,
    wait: Debounced,
}

impl BusyRetry {
    pub(crate) fn reset(&mut self) {
        self.answers = 0;
        self.wait.cancel();
    }

    pub(crate) fn next_pause(&mut self) -> Option<Duration> {
        let pause = *BUSY_BACKOFF.get(usize::from(self.answers))?;
        self.answers = self.answers.saturating_add(1);
        Some(pause)
    }

    pub(crate) fn schedule_after<T: 'static>(
        &mut self,
        pause: Duration,
        cx: &Context<T>,
        retry: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) {
        self.wait.schedule(pause, cx, retry);
    }

    pub(crate) fn schedule<T: 'static>(
        &mut self,
        cx: &Context<T>,
        retry: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) -> bool {
        let Some(pause) = self.next_pause() else {
            return false;
        };
        self.schedule_after(pause, cx, retry);
        true
    }
}
