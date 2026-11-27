//! The one act-settle-check loop both executors share, over a [`Driver`].
//!
//! The semantic executor drives a `VisualTestContext` (under `cargo test`), the runner a window
//! of a `VisualTestAppContext` on the real platform.
//!
//! Settling: after mounting and after each act's input, the driver runs every ready task and
//! then draws, up to [`MAX_SETTLE_ROUNDS`] times. A frame is settled when, after a draw, no
//! foreground or background task is queued. Timers do not count: the test clock advances only
//! by [`QUIET_PERIOD`] after each act (so input debounces fire) and through a
//! [`Act::WaitMs`] act, never on its own, so a longer timer (a tooltip delay) never fires
//! unless a scenario waits for it.
//!
//! Expectations and frame rules are checked on the last frame, except
//! [`Expectation::Never`], which is checked on every frame drawn ([`NeverWatch`]).

use crate::ax;
use crate::execute::{self, ActError, Moment, NeverWatch};
use crate::frame::{FrameNode, contradiction_failures, rule_failures};
use crate::report::Failure;
use crate::scenario::{Act, Expectation};
use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, Pixels,
    VisualTestAppContext, VisualTestContext, Window, point, px,
};
use std::time::Duration;

/// How long the test clock advances after each act, as a person pausing before looking: long
/// enough for input debounces (tens of milliseconds) to fire, shorter than tooltip delays.
pub const QUIET_PERIOD: Duration = Duration::from_millis(100);

/// The most run-and-draw rounds a frame gets to settle.
pub const MAX_SETTLE_ROUNDS: usize = 50;

/// The scenario's window could not be entered: it was closed, or its root was released.
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
#[error("the window is gone: {0}")]
pub struct WindowGone(String);

impl WindowGone {
    /// A window error from GPUI, kept as text so the error stays `Clone` and comparable.
    #[must_use]
    pub fn new(error: &anyhow::Error) -> Self {
        Self(error.to_string())
    }
}

/// One scenario window and the clock and executor behind it.
pub trait Driver {
    /// Runs `update` inside the window.
    ///
    /// # Errors
    ///
    /// Returns [`WindowGone`] when the window cannot be entered.
    fn update_window<T>(
        &mut self,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone>;

    /// Runs every ready foreground and background task.
    fn run_until_parked(&mut self);

    /// Advances the test clock, firing timers that come due.
    fn advance_clock(&mut self, by: Duration);

    /// The executor whose queue decides whether a frame is settled.
    fn executor(&self) -> BackgroundExecutor;
}

/// The semantic executor's window (`cargo test`, no GPU).
impl Driver for VisualTestContext {
    fn update_window<T>(
        &mut self,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
        let window = gpui::VisualContext::window_handle(self);
        self.cx
            .update_window(window, |_, window, cx| update(window, cx))
            .map_err(|error| WindowGone::new(&error))
    }

    fn run_until_parked(&mut self) {
        self.cx.run_until_parked();
    }

    fn advance_clock(&mut self, by: Duration) {
        self.cx.executor().advance_clock(by);
    }

    fn executor(&self) -> BackgroundExecutor {
        self.cx.executor()
    }
}

/// One window of the runner's app on the real platform.
pub struct PlatformWindow<'cx> {
    cx: &'cx mut VisualTestAppContext,
    window: AnyWindowHandle,
}

impl<'cx> PlatformWindow<'cx> {
    /// Drives `window` of `cx`.
    pub const fn new(cx: &'cx mut VisualTestAppContext, window: AnyWindowHandle) -> Self {
        Self { cx, window }
    }
}

impl Driver for PlatformWindow<'_> {
    fn update_window<T>(
        &mut self,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
        self.cx
            .update_window(self.window, |_, window, cx| update(window, cx))
            .map_err(|error| WindowGone::new(&error))
    }

    fn run_until_parked(&mut self) {
        self.cx.run_until_parked();
    }

    fn advance_clock(&mut self, by: Duration) {
        self.cx.advance_clock(by);
    }

    fn executor(&self) -> BackgroundExecutor {
        self.cx.executor()
    }
}

/// Foreground and background tasks ready to run on a test dispatcher (timers excluded): zero
/// means a frame drawn now is settled.
#[must_use]
pub fn queued_tasks(executor: &BackgroundExecutor) -> usize {
    executor.dispatcher().as_test().map_or(0, |dispatcher| {
        let (foreground, background) = dispatcher.scheduler().pending_task_counts();
        foreground + background
    })
}

/// Runs ready tasks and draws until a draw leaves nothing queued, up to [`MAX_SETTLE_ROUNDS`]
/// times. Returns how many tasks were still queued after the last draw: zero when settled.
///
/// # Errors
///
/// Returns [`WindowGone`] when the window cannot be drawn.
pub fn settle(driver: &mut impl Driver) -> Result<usize, WindowGone> {
    settle_watching(driver, &mut NeverWatch::new(&[]), Moment::BeforeActs)
}

/// [`settle`], showing `watch` every frame drawn as `moment`.
///
/// GPUI's test mode redraws a dirty window whenever an update's effects flush, so with
/// something to watch, each round reads the frame it starts from (drawn by the act's input),
/// runs ready tasks one at a time reading the frame after each, and reads its own draw. With
/// nothing to watch, no frame is read.
fn settle_watching(
    driver: &mut impl Driver,
    watch: &mut NeverWatch<'_>,
    moment: Moment,
) -> Result<usize, WindowGone> {
    let mut queued = 0;
    for round in 1..=MAX_SETTLE_ROUNDS {
        if watch.is_empty() {
            driver.run_until_parked();
            driver.update_window(|window, cx| window.draw(cx).clear(cx))?;
        } else {
            observe(driver, watch, moment, round)?;
            let executor = driver.executor();
            while executor.tick() {
                observe(driver, watch, moment, round)?;
            }
            driver.update_window(|window, cx| window.draw(cx).clear(cx))?;
            observe(driver, watch, moment, round)?;
        }
        queued = queued_tasks(&driver.executor());
        if queued == 0 {
            break;
        }
    }
    Ok(queued)
}

/// Lets `duration` of test time pass for wait act `index`, [`QUIET_PERIOD`] at a time, settling
/// after each step so a timer that a fired timer starts (the next retry's backoff) counts from
/// when it was started, as it would for a person waiting.
fn wait(
    driver: &mut impl Driver,
    watch: &mut NeverWatch<'_>,
    index: usize,
    duration: Duration,
) -> Result<(), WindowGone> {
    let mut left = duration;
    while !left.is_zero() {
        let step = left.min(QUIET_PERIOD);
        driver.advance_clock(step);
        settle_watching(driver, watch, Moment::During(index))?;
        left -= step;
    }
    Ok(())
}

/// Shows `watch` the window's last drawn frame.
fn observe(
    driver: &mut impl Driver,
    watch: &mut NeverWatch<'_>,
    moment: Moment,
    round: usize,
) -> Result<(), WindowGone> {
    let nodes = driver.update_window(|window, _| execute::frame_nodes(window))?;
    watch.observe(&nodes, moment, round);
    Ok(())
}

/// What a scenario's settled frame showed.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    /// Every failed act, expectation, rule, and settle.
    pub failures: Vec<Failure>,
    /// Whether the last settle left nothing queued.
    pub settled: bool,
    /// The settled frame's accessibility nodes.
    pub nodes: Vec<FrameNode>,
    /// The window's scale factor (physical pixels per logical pixel).
    pub scale_factor: f32,
}

/// Runs a scenario's `acts` in the mounted window and checks `expect` on the settled frame.
///
/// The window settles first; each act is settled (a wait act lets its time pass, see
/// [`Act::WaitMs`]), then the clock advances by [`QUIET_PERIOD`] and the window settles again. [`Expectation::Never`] is checked on every
/// frame those settles draw; the other expectations and the frame rules on the last one.
/// `is_empty_state` marks the nodes the contradiction rule treats as an empty state
/// ([`contradiction_failures`]). A failed act is reported as a failure named after the act; the
/// remaining acts and the expectations are skipped, but the frame rules still run.
///
/// Accessibility is on for the whole run ([`ax::activate`]), as with a screen reader attached, so
/// the last frame's AccessKit tree is checked too ([`ax::tree_rule_failures`]), and then drawn
/// once more with no input between to check that its node ids hold
/// ([`ax::stability_failures`]).
///
/// # Errors
///
/// Returns [`WindowGone`] when the window cannot be entered.
pub fn check(
    driver: &mut impl Driver,
    acts: &[Act],
    expect: &[Expectation],
    is_empty_state: fn(&FrameNode) -> bool,
) -> Result<Checked, WindowGone> {
    let mut failures = Vec::new();
    let mut watch = NeverWatch::new(expect);
    driver.update_window(|window, _| ax::activate(window))?;
    let mut queued = settle_watching(driver, &mut watch, Moment::BeforeActs)?;
    let mut acted = true;
    for (index, act) in acts.iter().enumerate() {
        let applied = execute::apply(act, |input| {
            driver
                .update_window(|window, cx| input(window, cx))
                .map_err(ActError::from)??;
            settle_watching(driver, &mut watch, Moment::During(index))?;
            Ok(())
        });
        if let Act::WaitMs(ms) = act {
            wait(driver, &mut watch, index, Duration::from_millis(*ms))?;
        }
        driver.advance_clock(QUIET_PERIOD);
        queued = settle_watching(driver, &mut watch, Moment::After(index))?;
        if let Err(error) = applied {
            failures.push(Failure {
                expectation: act.to_string(),
                actual: error.to_string(),
            });
            acted = false;
            break;
        }
    }
    let settled = queued == 0;
    if !settled {
        failures.push(Failure {
            expectation: format!("settles within {MAX_SETTLE_ROUNDS} rounds"),
            actual: format!("not settled: {queued} tasks still queued"),
        });
    }
    let (nodes, viewport, scale_factor) = driver.update_window(|window, _| {
        let viewport: Bounds<Pixels> = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        (
            execute::frame_nodes(window),
            viewport,
            window.scale_factor(),
        )
    })?;
    if acted {
        failures.extend(execute::evaluate(expect, &nodes));
        failures.extend(watch.failures());
    }
    failures.extend(rule_failures(&nodes, viewport));
    failures.extend(contradiction_failures(&nodes, is_empty_state));
    let (tree, observed, origins, unroled, window_focused) =
        driver.update_window(|window, cx| {
            (
                ax::last_tree(window),
                ax::observed(window),
                ax::origins(window),
                ax::labelled_without_role(window),
                window.focused(cx).is_some(),
            )
        })?;
    failures.extend(ax::unroled_label_failures(&unroled));
    if let Some(tree) = tree {
        failures.extend(ax::tree_rule_failures(
            &tree,
            &observed,
            &origins,
            window_focused,
        ));
        let again = driver.update_window(|window, cx| {
            window.draw(cx).clear(cx);
            ax::last_tree(window)
        })?;
        if let Some(again) = again {
            failures.extend(ax::stability_failures(&tree, &again));
        }
    }
    Ok(Checked {
        failures,
        settled,
        nodes,
        scale_factor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Query, RoleName};
    use gpui::{Context, IntoElement, Render, TestAppContext, div, prelude::*};
    use gpui_base::TestSupportExt as _;

    /// A "Load" button whose click shows an "Error" alert and spawns the task that removes it,
    /// so the alert is drawn once (as the click's effects flush) and gone after the next task.
    struct Flash {
        shown: bool,
    }

    impl Render for Flash {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    gpui_base::Button::new("load")
                        .accessibility_label("Load")
                        .child("Load")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.shown = true;
                            cx.notify();
                            cx.spawn(async move |this, cx| {
                                this.update(cx, |this, cx| {
                                    this.shown = false;
                                    cx.notify();
                                })
                            })
                            .detach();
                        })),
                )
                .when(self.shown, |this| {
                    this.child(
                        div()
                            .id("error")
                            .test_support()
                            .role(gpui::Role::Alert)
                            .aria_label("Error")
                            .child("Error"),
                    )
                })
        }
    }

    /// A view whose read never answers: a background task and a foreground task each wait on
    /// a channel whose sender the view keeps alive and never uses.
    struct Held {
        _senders: [futures::channel::mpsc::Sender<()>; 2],
        _waiting: [gpui::Task<()>; 2],
    }

    impl Render for Held {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().child("Loading")
        }
    }

    /// A task parked forever (polled once, then waiting on a wake that never comes) is not
    /// queued, so the frame settles: a read held by a fault leaves nothing runnable.
    #[gpui::test]
    fn a_task_parked_forever_counts_as_settled(cx: &mut TestAppContext) {
        use futures::StreamExt as _;
        let (_, cx) = cx.add_window_view(|_, cx| {
            let (sender, mut background) = futures::channel::mpsc::channel::<()>(1);
            let (foreground_sender, mut foreground) = futures::channel::mpsc::channel::<()>(1);
            Held {
                _senders: [sender, foreground_sender],
                _waiting: [
                    cx.background_spawn(async move {
                        background.next().await;
                    }),
                    cx.spawn(async move |_, _| {
                        foreground.next().await;
                    }),
                ],
            }
        });
        let checked = check(cx, &[], &[], |_| false).unwrap_or_else(|error| panic!("{error}"));
        assert!(checked.settled, "{:?}", checked.failures);
        assert_eq!(checked.failures, []);
    }

    /// A view that shows "Done" once two timers in a row have fired (250 ms, then 500 ms
    /// started when the first fires), as a read retried after two busy answers.
    struct Retrying {
        done: bool,
        _retries: gpui::Task<()>,
    }

    impl Render for Retrying {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().when(self.done, |this| {
                this.child(
                    div()
                        .id("done")
                        .test_support()
                        .role(gpui::Role::Status)
                        .aria_label("Done")
                        .child("Done"),
                )
            })
        }
    }

    /// Without a wait the timers never fire; a wait act lets a chain of them fire in order.
    #[gpui::test]
    fn a_wait_lets_chained_timers_fire(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, cx| Retrying {
            done: false,
            _retries: cx.spawn(async move |this, cx| {
                for backoff in [250, 500] {
                    cx.background_executor()
                        .timer(Duration::from_millis(backoff))
                        .await;
                }
                let _ = this.update(cx, |this: &mut Retrying, cx| {
                    this.done = true;
                    cx.notify();
                });
            }),
        });
        let present = [Expectation::Present(Query::name("Done"))];
        let unwaited = check(cx, &[], &present, |_| false);
        let unwaited = unwaited.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(unwaited.failures.len(), 1, "{:?}", unwaited.failures);
        let waited = check(cx, &[Act::WaitMs(800)], &present, |_| false);
        let waited = waited.unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(waited.failures, []);
    }

    /// A node drawn for one settle round and gone by the last frame passes `Absent` but fails
    /// `Never`, which names the act and round it was seen in.
    #[gpui::test]
    fn never_catches_a_node_shown_for_a_single_frame(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Flash { shown: false });
        let error = Query::name("Error");
        let checked = check(
            cx,
            &[Act::Click(Query::role(RoleName::Button).named("Load"))],
            &[
                Expectation::Absent(error.clone()),
                Expectation::Never(error),
            ],
            |_| false,
        );
        let checked = checked.unwrap_or_else(|error| panic!("{error}"));
        assert!(checked.settled);
        assert_eq!(
            checked.failures,
            [Failure {
                expectation: "never(\"Error\")".to_owned(),
                actual: "present during act 0, round 1: alert \"Error\"".to_owned(),
            }]
        );
    }
}
