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

use crate::execute::{self, ActError, Moment, NeverWatch};
use crate::frame::{FrameNode, contradiction_failures, naming_failures, rule_failures};
use crate::report::Failure;
use crate::scenario::{Act, Expectation};
use gpui::{
    AnyWindowHandle, App, AppContext as _, BackgroundExecutor, Bounds, Pixels,
    VisualTestAppContext, VisualTestContext, Window, point, px,
};
use std::time::Duration;

pub const QUIET_PERIOD: Duration = Duration::from_millis(100);

pub const MAX_SETTLE_ROUNDS: usize = 50;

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

/// What the act-settle-check loop drives: a mounted root window and the sheets attached above
/// it.
pub trait Driver {
    /// The window the scenario mounted.
    fn root(&self) -> AnyWindowHandle;

    /// Runs `update` in `window`.
    fn update_in<T>(
        &mut self,
        window: AnyWindowHandle,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone>;

    /// Runs `update` in the window that has the keyboard: the topmost sheet attached above the
    /// root, or the root without one.
    fn update_window<T>(
        &mut self,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
        let root = self.root();
        let target = self.update_in(root, |_, cx| cx.topmost_sheet(root))?;
        self.update_in(target, update)
    }

    /// Draws the root window and every sheet attached above it, so all of them are current.
    fn draw_all(&mut self) -> Result<(), WindowGone> {
        let root = self.root();
        let sheets = self.update_in(root, |window, cx| {
            window.draw(cx).clear(cx);
            cx.sheets_above(root).collect::<Vec<_>>()
        })?;
        for sheet in sheets {
            self.update_in(sheet, |window, cx| window.draw(cx).clear(cx))?;
        }
        Ok(())
    }

    fn run_until_parked(&mut self);

    fn advance_clock(&mut self, by: Duration);

    fn executor(&self) -> BackgroundExecutor;
}

impl Driver for VisualTestContext {
    fn root(&self) -> AnyWindowHandle {
        gpui::VisualContext::window_handle(self)
    }

    fn update_in<T>(
        &mut self,
        window: AnyWindowHandle,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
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

pub struct PlatformWindow<'cx> {
    cx: &'cx mut VisualTestAppContext,
    window: AnyWindowHandle,
}

impl<'cx> PlatformWindow<'cx> {
    pub const fn new(cx: &'cx mut VisualTestAppContext, window: AnyWindowHandle) -> Self {
        Self { cx, window }
    }
}

impl Driver for PlatformWindow<'_> {
    fn root(&self) -> AnyWindowHandle {
        self.window
    }

    fn update_in<T>(
        &mut self,
        window: AnyWindowHandle,
        update: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> Result<T, WindowGone> {
        self.cx
            .update_window(window, |_, window, cx| update(window, cx))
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

#[must_use]
pub fn queued_tasks(executor: &BackgroundExecutor) -> usize {
    executor.dispatcher().as_test().map_or(0, |dispatcher| {
        let (foreground, background) = dispatcher.scheduler().pending_task_counts();
        foreground + background
    })
}

pub fn settle(driver: &mut impl Driver) -> Result<usize, WindowGone> {
    settle_watching(driver, &mut NeverWatch::new(&[]), Moment::BeforeActs)
}

/// Runs ready work and draws until nothing is queued, at most `max_rounds` times; with no
/// rounds it only draws. Whether nothing is left queued.
pub fn settle_within(driver: &mut impl Driver, max_rounds: usize) -> Result<bool, WindowGone> {
    if max_rounds == 0 {
        driver.draw_all()?;
        return Ok(queued_tasks(&driver.executor()) == 0);
    }
    for _ in 0..max_rounds {
        driver.run_until_parked();
        driver.draw_all()?;
        if queued_tasks(&driver.executor()) == 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Advances the simulated clock by `duration` in [`QUIET_PERIOD`] slices, settling
/// ([`settle_within`]) after each, so chained timers fire in order. Whether the last settle
/// left nothing queued.
pub fn advance_within(
    driver: &mut impl Driver,
    duration: Duration,
    max_rounds: usize,
) -> Result<bool, WindowGone> {
    if duration.is_zero() {
        return settle_within(driver, max_rounds);
    }
    let mut left = duration;
    let mut settled = true;
    while !left.is_zero() {
        let slice = left.min(QUIET_PERIOD);
        driver.advance_clock(slice);
        settled = settle_within(driver, max_rounds)?;
        left -= slice;
    }
    Ok(settled)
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
    if watch.is_empty() {
        settle_within(driver, MAX_SETTLE_ROUNDS)?;
        return Ok(queued_tasks(&driver.executor()));
    }
    let mut queued = 0;
    for round in 1..=MAX_SETTLE_ROUNDS {
        observe(driver, watch, moment, round)?;
        let executor = driver.executor();
        while executor.tick() {
            observe(driver, watch, moment, round)?;
        }
        driver.draw_all()?;
        observe(driver, watch, moment, round)?;
        queued = queued_tasks(&driver.executor());
        if queued == 0 {
            break;
        }
    }
    Ok(queued)
}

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

#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub failures: Vec<Failure>,
    pub settled: bool,
    pub nodes: Vec<FrameNode>,
    pub scale_factor: f32,
}

/// Runs a scenario's `acts` and checks `expect` on the settled frame.
///
/// Acts and checks go to the window that has the keyboard ([`Driver::update_window`]): the
/// topmost sheet attached above the mounted window, or that window without one. The windows
/// settle first; each act is settled (a wait act lets its time pass, see [`Act::WaitMs`]),
/// then the clock advances by [`QUIET_PERIOD`] and the windows settle again; every settle
/// draws the mounted window and its sheets ([`Driver::draw_all`]). [`Expectation::Never`] is
/// checked on every frame those settles draw; the other expectations and the frame rules on
/// the last one. `is_empty_state` marks the nodes the contradiction rule treats as an empty
/// state ([`contradiction_failures`]). A failed act is reported as a failure named after the
/// act; the remaining acts and the expectations are skipped, but the frame rules still run.
///
/// The frame rules are [`rule_failures`], [`naming_failures`] and [`contradiction_failures`],
/// all over the snapshot. Accessibility is not forced on, so cached views render as they do
/// without a screen reader attached.
pub fn check(
    driver: &mut impl Driver,
    acts: &[Act],
    expect: &[Expectation],
    is_empty_state: fn(&FrameNode) -> bool,
) -> Result<Checked, WindowGone> {
    let mut failures = Vec::new();
    let mut watch = NeverWatch::new(expect);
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
    failures.extend(naming_failures(&nodes));
    failures.extend(contradiction_failures(&nodes, is_empty_state));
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
