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

/// One read a view waits on, with what every such read does alike: one the Library can't take, or
/// answers busy, is asked again after each pause while the view still wants it, and one busy past
/// the last pause has failed.
pub(crate) struct RetriedRead<T, I: ?Sized> {
    /// Names the read in the log: "the chosen prompt".
    pub(crate) what: &'static str,
    pub(crate) retries: fn(&mut T) -> &mut BusyRetry,
    /// Asks for the read, and says whether the Library took it. `None` when the view no longer
    /// wants it, or has no Library to ask: attaching one asks again.
    pub(crate) ask: fn(&T, &I) -> Option<bool>,
    pub(crate) fail: fn(&mut T, &I),
}

impl<T: 'static, I: ?Sized + ToOwned<Owned: 'static> + 'static> RetriedRead<T, I> {
    /// Asks for a read just chosen, with every pause ahead of it.
    pub(crate) fn start(&'static self, view: &mut T, id: &I, cx: &mut Context<T>) {
        (self.retries)(view).reset();
        self.request(view, id, cx);
    }

    pub(crate) fn request(&'static self, view: &mut T, id: &I, cx: &mut Context<T>) {
        if (self.ask)(view, id) == Some(false) {
            self.busy(view, id, cx);
        }
    }

    /// The Library was busy: asks again after the next pause, or fails the read past the last.
    pub(crate) fn busy(&'static self, view: &mut T, id: &I, cx: &mut Context<T>) {
        let again = id.to_owned();
        let scheduled = (self.retries)(view).schedule(cx, move |view, cx| {
            self.request(view, std::borrow::Borrow::borrow(&again), cx);
            cx.notify();
        });
        if !scheduled {
            tracing::warn!("{} stayed busy past every retry", self.what);
            (self.fail)(view, id);
        }
        cx.notify();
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

    fn asks_again_after_busy(reader: &Entity<Reader>, cx: &mut TestAppContext) -> bool {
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
            assert!(asks_again_after_busy(&reader, cx), "retry {asked}");
            assert_eq!(asked_after(pause / 2, &reader, cx), asked, "{pause:?}");
            assert_eq!(asked_after(pause / 2, &reader, cx), asked + 1, "{pause:?}");
        }
        assert!(!asks_again_after_busy(&reader, cx), "every pause was used");
    }

    #[gpui::test]
    fn a_reset_drops_the_waiting_retry_and_starts_over(cx: &mut TestAppContext) {
        let reader = cx.new(|_| Reader::default());
        asks_again_after_busy(&reader, cx);
        asks_again_after_busy(&reader, cx);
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
