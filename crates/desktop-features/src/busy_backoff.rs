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

/// The pauses before each quiet retry of a busy read, about 3.75 s in all; a read still busy
/// after the last is a failure.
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

/// The quiet retries of one read: how many busy answers it has had, and the retry waiting out
/// the next pause. A newer read of the same thing starts again with [`Self::reset`].
#[derive(Default)]
pub(crate) struct BusyRetry {
    answers: u8,
    wait: Debounced,
}

impl BusyRetry {
    /// A new read starts: a retry still waiting is dropped, and busy answers count from zero.
    pub(crate) fn reset(&mut self) {
        self.answers = 0;
        self.wait.cancel();
    }

    /// The read was answered busy: runs `retry` on the owner after the next pause of
    /// [`BUSY_BACKOFF`] and returns `true`, or returns `false` once every pause is spent, when
    /// busy is a failure like any other.
    pub(crate) fn schedule<T: 'static>(
        &mut self,
        cx: &Context<T>,
        retry: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) -> bool {
        let Some(pause) = BUSY_BACKOFF.get(usize::from(self.answers)) else {
            return false;
        };
        self.answers = self.answers.saturating_add(1);
        self.wait.schedule(*pause, cx, retry);
        true
    }
}
