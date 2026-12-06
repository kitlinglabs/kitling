//! Debounce shared by input-driven queries and delayed writes.

use std::time::{Duration, Instant};

use gpui::{Context, Task};

pub(crate) const INPUT_DEBOUNCE: Duration = Duration::from_millis(40);

#[derive(Default)]
pub(crate) struct Debounced {
    task: Option<Task<()>>,
    last_input: Option<Instant>,
}

impl Debounced {
    pub(crate) fn schedule<T: 'static>(
        &mut self,
        delay: Duration,
        cx: &Context<T>,
        callback: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) {
        self.task = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(delay).await;
            let _ = view.update(cx, callback);
        }));
    }

    pub(crate) fn schedule_input<T: 'static>(
        &mut self,
        cx: &Context<T>,
        callback: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) {
        let now = cx.background_executor().now();
        let in_burst = self
            .last_input
            .is_some_and(|last| now.saturating_duration_since(last) < INPUT_DEBOUNCE);
        self.last_input = Some(now);
        let delay = if in_burst {
            INPUT_DEBOUNCE
        } else {
            Duration::ZERO
        };
        self.schedule(delay, cx, callback);
    }

    pub(crate) fn cancel(&mut self) {
        self.task = None;
    }
}

/// Runs a callback once requests have been quiet for `quiet`, but never later than `max_wait`
/// after the first request it holds, so a steady stream of requests still runs it.
pub(crate) struct QuietWindow {
    quiet: Duration,
    max_wait: Duration,
    debounce: Debounced,
    first_request: Option<Instant>,
}

impl QuietWindow {
    pub(crate) fn new(quiet: Duration, max_wait: Duration) -> Self {
        Self {
            quiet,
            max_wait,
            debounce: Debounced::default(),
            first_request: None,
        }
    }

    pub(crate) fn request<T: 'static>(
        &mut self,
        cx: &Context<T>,
        window: fn(&mut T) -> &mut Self,
        callback: impl FnOnce(&mut T, &mut Context<T>) + 'static,
    ) {
        let now = cx.background_executor().now();
        let first = *self.first_request.get_or_insert(now);
        let waited = now.saturating_duration_since(first);
        let delay = self.quiet.min(self.max_wait.saturating_sub(waited));
        self.debounce.schedule(delay, cx, move |entity, cx| {
            window(entity).first_request = None;
            callback(entity, cx);
        });
    }

    pub(crate) fn cancel(&mut self) {
        self.debounce.cancel();
        self.first_request = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, Entity, TestAppContext};

    #[derive(Default)]
    struct Field {
        debounce: Debounced,
        answered: Vec<&'static str>,
    }

    fn type_key(field: &Entity<Field>, key: &'static str, cx: &mut TestAppContext) {
        field.update(cx, |field, cx| {
            field
                .debounce
                .schedule_input(cx, move |field, _| field.answered.push(key));
        });
    }

    fn answered(field: &Entity<Field>, cx: &TestAppContext) -> Vec<&'static str> {
        cx.run_until_parked();
        field.read_with(cx, |field, _| field.answered.clone())
    }

    #[gpui::test]
    fn a_burst_answers_its_first_and_last_keystrokes(cx: &mut TestAppContext) {
        let field = cx.new(|_| Field::default());

        type_key(&field, "a", cx);
        assert_eq!(answered(&field, cx), ["a"], "the first key does not wait");

        type_key(&field, "b", cx);
        type_key(&field, "c", cx);
        assert_eq!(answered(&field, cx), ["a"], "the burst waits for a pause");

        cx.executor().advance_clock(INPUT_DEBOUNCE);
        assert_eq!(answered(&field, cx), ["a", "c"], "only the last key runs");

        cx.executor().advance_clock(INPUT_DEBOUNCE);
        type_key(&field, "d", cx);
        assert_eq!(
            answered(&field, cx),
            ["a", "c", "d"],
            "a key after a pause does not wait"
        );
    }

    #[gpui::test]
    fn a_cancelled_callback_never_runs(cx: &mut TestAppContext) {
        let field = cx.new(|_| Field::default());
        let later = Duration::from_secs(1);
        field.update(cx, |field, cx| {
            field
                .debounce
                .schedule(later, cx, |field, _| field.answered.push("cancelled"));
            field.debounce.cancel();
        });
        cx.executor().advance_clock(later);
        assert!(answered(&field, cx).is_empty());

        // Cancelling ends only what was waiting.
        field.update(cx, |field, cx| {
            field
                .debounce
                .schedule(later, cx, |field, _| field.answered.push("next"));
        });
        cx.executor().advance_clock(later);
        assert_eq!(answered(&field, cx), ["next"]);
    }

    struct Batcher {
        window: QuietWindow,
        runs: usize,
    }

    fn nudge(batcher: &Entity<Batcher>, cx: &mut TestAppContext) {
        batcher.update(cx, |batcher, cx| {
            batcher.window.request(
                cx,
                |batcher| &mut batcher.window,
                |batcher, _| batcher.runs += 1,
            );
        });
    }

    fn runs(batcher: &Entity<Batcher>, cx: &TestAppContext) -> usize {
        cx.run_until_parked();
        batcher.read_with(cx, |batcher, _| batcher.runs)
    }

    #[gpui::test]
    fn a_quiet_window_runs_once_after_a_pause_and_never_past_its_max_wait(cx: &mut TestAppContext) {
        let quiet = Duration::from_millis(1500);
        let batcher = cx.new(|_| Batcher {
            window: QuietWindow::new(quiet, Duration::from_secs(30)),
            runs: 0,
        });

        nudge(&batcher, cx);
        cx.executor().advance_clock(Duration::from_millis(1000));
        nudge(&batcher, cx);
        cx.executor().advance_clock(Duration::from_millis(1000));
        assert_eq!(
            runs(&batcher, cx),
            0,
            "a request inside the window waits again"
        );
        cx.executor().advance_clock(Duration::from_millis(500));
        assert_eq!(
            runs(&batcher, cx),
            1,
            "the burst runs once after a quiet 1.5 s"
        );

        // Requests every second never leave 1.5 s quiet; the run still comes at 30 s.
        for _ in 0..29 {
            nudge(&batcher, cx);
            cx.executor().advance_clock(Duration::from_secs(1));
        }
        assert_eq!(
            runs(&batcher, cx),
            1,
            "29 s into a steady stream it still waits"
        );
        nudge(&batcher, cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(
            runs(&batcher, cx),
            2,
            "the stream runs it at the 30 s max wait"
        );
    }
    #[gpui::test]
    fn cancelling_a_quiet_window_forgets_its_first_request(cx: &mut TestAppContext) {
        let quiet = Duration::from_secs(2);
        let batcher = cx.new(|_| Batcher {
            window: QuietWindow::new(quiet, Duration::from_secs(3)),
            runs: 0,
        });
        nudge(&batcher, cx);
        batcher.update(cx, |batcher, _| batcher.window.cancel());
        cx.executor().advance_clock(quiet);
        assert_eq!(runs(&batcher, cx), 0, "the cancelled request never runs");

        // Measured from the cancelled request, the max wait would end in one second.
        nudge(&batcher, cx);
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(
            runs(&batcher, cx),
            0,
            "the next request waits its own quiet"
        );
        cx.executor().advance_clock(Duration::from_secs(1));
        assert_eq!(runs(&batcher, cx), 1);
    }
}
