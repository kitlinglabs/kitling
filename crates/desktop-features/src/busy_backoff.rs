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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, Entity, TestAppContext};

    #[derive(Default)]
    struct Reader {
        retry: BusyRetry,
        asked: usize,
    }

    /// Answers the reader's read busy; whether it will ask again.
    fn answer_busy(reader: &Entity<Reader>, cx: &mut TestAppContext) -> bool {
        reader.update(cx, |reader, cx| {
            reader.retry.schedule(cx, |reader, _| reader.asked += 1)
        })
    }

    fn asked_after(pause: Duration, reader: &Entity<Reader>, cx: &TestAppContext) -> usize {
        cx.executor().advance_clock(pause);
        cx.run_until_parked();
        reader.read_with(cx, |reader, _| reader.asked)
    }

    #[gpui::test]
    fn a_busy_read_is_asked_again_after_each_pause_then_gives_up(cx: &mut TestAppContext) {
        let reader = cx.new(|_| Reader::default());
        for (asked, pause) in BUSY_BACKOFF.into_iter().enumerate() {
            assert!(answer_busy(&reader, cx), "retry {asked}");
            assert_eq!(asked_after(pause / 2, &reader, cx), asked, "{pause:?}");
            assert_eq!(asked_after(pause / 2, &reader, cx), asked + 1, "{pause:?}");
        }
        assert!(!answer_busy(&reader, cx), "every pause was used");
    }

    #[gpui::test]
    fn a_reset_drops_the_waiting_retry_and_starts_over(cx: &mut TestAppContext) {
        let reader = cx.new(|_| Reader::default());
        answer_busy(&reader, cx);
        answer_busy(&reader, cx);
        reader.update(cx, |reader, _| reader.retry.reset());
        assert_eq!(asked_after(Duration::from_secs(5), &reader, cx), 0);
        assert_eq!(
            reader.update(cx, |reader, _| reader.retry.next_pause()),
            Some(BUSY_BACKOFF[0])
        );
    }

    #[test]
    fn only_a_busy_library_or_a_full_queue_is_asked_again() {
        for (error, busy) in [
            (
                SupervisorError::Request(RequestError::Busy {
                    reason: String::new(),
                }),
                true,
            ),
            (
                SupervisorError::QueueFull(runtime::errors::RequestQueue::Resource),
                true,
            ),
            (
                SupervisorError::Request(RequestError::Storage {
                    detail: String::new(),
                }),
                false,
            ),
        ] {
            assert_eq!(is_busy(&error), busy, "{error:?}");
        }
    }
}
